//! `DeltaBuffer` of the agent service (`src/backend/agent/delta-buffer.ts`): the streamed text of the provider is
//! collected per message and saved in batches, and each save sends a `conversation-delta` event. The state machine is
//! the runtime's [`DeltaBuffer`]; this module gives it the database, the live snapshots and the save timer (a task on
//! the agent thread's runtime, as the TypeScript `setTimeout`).
//!
//! The `deltas.*` ports of the turn engine are [`register_ports`].
//!
//! Owner: RT-WIRE3.
use crate::host::AgentHost;
use codebot_db::endpoints::sqlite_code;
use codebot_db::schema::DbError;
use codebot_db::store::CodeBotDb;
use codebot_runtime::delta_buffer::{DeltaBuffer, DeltaEvent, DeltaHost, Failure, PendingDelta, Unexpected, Write};
use codebot_runtime::service_clock::{Clock, SystemClock};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// `STORAGE_FAILURE_CODES`: busy, locked, I/O error, full.
const STORAGE_FAILURE_CODES: [i32; 4] = [5, 6, 10, 13];
/// The error of a save that is not a storage failure (TS throws it from the port).
const UNEXPECTED: &str = "The streamed text could not be saved.";

#[derive(Default)]
struct State {
    buffer: DeltaBuffer,
    /// The save timer: its due time and its task.
    timer: Option<(f64, tokio::task::AbortHandle)>,
}

/// The delta buffer of one host.
#[derive(Default)]
pub struct Deltas {
    state: Mutex<State>,
}

/// `isStorageFailure(error)`: a SQLite busy, locked, I/O or full error.
fn failure_of(error: &DbError) -> Failure {
    match sqlite_code(error) {
        Some(code) if STORAGE_FAILURE_CODES.contains(&(code & 0xff)) => Failure::Storage,
        _ => Failure::Other,
    }
}

/// [`DeltaHost`] on the host: the live snapshot, the database and `#emit`.
struct Host<'a> {
    host: &'a Arc<AgentHost>,
    /// The events of the saves, sent after the buffer is unlocked.
    events: Vec<DeltaEvent>,
}

impl Host<'_> {
    /// `streamingWrite(conversation.ensureSnapshot(agentId, publicThreadId), pending)`.
    fn streaming_write(&self, write: &Write) -> Result<Value, Failure> {
        let snapshot = self
            .host
            .conversation()
            .with(self.host, |runtime| runtime.ensure_snapshot(&write.agent_id, Some(&write.thread_id)))
            .and_then(|snapshot| snapshot)
            .map_err(|error| {
                tracing::warn!(%error, "The snapshot of streamed text could not be read.");
                Failure::Other
            })?;
        // With the command id and the time of `ConversationWriter.persistStreamingMessage` (a write with no command id
        // would replay the first one).
        Ok(json!({
            "snapshot": snapshot,
            "messageId": write.message_id,
            "eventType": "response.delta-flushed",
            "detail": { "turnId": write.turn_id, "messageId": write.message_id, "bytes": write.bytes },
            "commandId": format!("conversation:response.delta-flushed:{}", uuid::Uuid::new_v4()),
            "now": codebot_db::schema::now_iso(),
        }))
    }

    fn database<T>(&self, work: impl FnOnce(&CodeBotDb) -> T) -> Result<T, Failure> {
        self.host.with_db(work).map_err(|error| {
            tracing::warn!(error = %error.message, "The database could not save streamed text.");
            Failure::Other
        })
    }
}

fn revision_of(revision: i64) -> u64 {
    u64::try_from(revision).unwrap_or(0)
}

impl DeltaHost for Host<'_> {
    fn persist_one(&mut self, write: &Write) -> Result<u64, Failure> {
        let input = self.streaming_write(write)?;
        let saved = self.database(|db| codebot_db::conversation_writer::persist_streaming_message(db, &input))?;
        saved.map(revision_of).map_err(|error| failure_of(&error))
    }

    /// `persistStreamingMessages(writes)`: one transaction; a failed write inside it is that write's result.
    fn persist_many(&mut self, writes: &[Write]) -> Result<Vec<Result<u64, Failure>>, Failure> {
        let mut inputs = Vec::with_capacity(writes.len());
        for write in writes {
            inputs.push(self.streaming_write(write)?);
        }
        let saved = self.database(|db| {
            let connection = db.connection();
            codebot_db::schema::with_transaction(connection, || {
                let mut results = Vec::with_capacity(inputs.len());
                for input in &inputs {
                    match codebot_db::conversation_writer::persist_streaming_message(db, input) {
                        Ok(revision) => results.push(Ok(revision_of(revision))),
                        // The transaction ended (a failed statement rolled it back): the whole batch failed.
                        Err(error) if connection.is_autocommit() => return Err(error),
                        Err(error) => results.push(Err(failure_of(&error))),
                    }
                }
                Ok(results)
            })
        })?;
        saved.map_err(|error| failure_of(&error))
    }

    /// `reserveConversationRevision()`: a revision from the block that the database set aside.
    fn reserve_revision(&mut self) -> Result<u64, Failure> {
        let reserved = self.database(|db| db.reserve_conversation_revision())?;
        reserved.map(revision_of).map_err(|error| failure_of(&error))
    }

    /// `#send`: the live snapshot takes the revision at once; the event goes out when the buffer is unlocked.
    fn emit(&mut self, event: DeltaEvent) {
        keep_revision(self.host, &event);
        self.events.push(event);
    }
}

impl Deltas {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `work` on the buffer at the time now, then sends the events of its saves (`#send`) and arms the timer.
    fn run(
        &self,
        host: &Arc<AgentHost>,
        work: impl FnOnce(&mut DeltaBuffer, &mut dyn DeltaHost) -> Result<(), Unexpected>,
    ) -> Result<(), String> {
        let mut saves = Host { host, events: Vec::new() };
        let result = {
            let mut state = self.state();
            state.buffer.set_now(SystemClock.now_ms());
            let result = work(&mut state.buffer, &mut saves);
            self.arm(host, &mut state);
            result
        };
        for event in saves.events {
            send(host, event);
        }
        result.map_err(|Unexpected| UNEXPECTED.to_string())
    }

    /// `#schedule()`: the timer follows the buffer's next due time.
    fn arm(&self, host: &Arc<AgentHost>, state: &mut State) {
        let due = state.buffer.next_due();
        if state.timer.as_ref().map(|(at, _)| *at) == due {
            return;
        }
        if let Some((_, task)) = state.timer.take() {
            task.abort();
        }
        let (Some(due), Some(runtime)) = (due, host.agent_runtime()) else { return };
        let weak: Weak<AgentHost> = Arc::downgrade(host);
        let delay = (due - SystemClock.now_ms()).max(0.0);
        let task = runtime.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay as u64)).await;
            // `#flushWaiting()`: the agent runtime runs on the agent thread, as the TypeScript timer ran in the event
            // loop.
            let Some(host) = weak.upgrade() else { return };
            if let Err(error) = host.deltas().fire(&host, due) {
                tracing::error!(%error, "The streamed text could not be saved.");
            }
        });
        state.timer = Some((due, task.abort_handle()));
    }

    /// The save timer fired.
    fn fire(&self, host: &Arc<AgentHost>, due: f64) -> Result<(), String> {
        self.run(host, |buffer, saves| {
            let to = buffer.now().max(due);
            buffer.advance_to(to, saves)
        })
    }

    /// `buffer(delta)`.
    pub fn buffer(&self, host: &Arc<AgentHost>, delta: PendingDelta) -> Result<(), String> {
        self.run(host, |buffer, saves| buffer.buffer(delta, saves))
    }

    /// `flush(key)`: `key` is `externalThreadId:turnId:messageId`.
    pub fn flush(&self, host: &Arc<AgentHost>, key: &str) -> Result<(), String> {
        self.run(host, |buffer, saves| buffer.flush(key, saves))
    }

    /// `flushTurn(turnId)`.
    pub fn flush_turn(&self, host: &Arc<AgentHost>, turn_id: &str) -> Result<(), String> {
        self.run(host, |buffer, saves| buffer.flush_turn(turn_id, saves))
    }

    /// `saveAgent(agentId)`: the text of the agent's streaming messages is saved before a read of the conversation.
    pub fn save_agent(&self, host: &Arc<AgentHost>, agent_id: &str) {
        if let Err(error) = self.run(host, |buffer, saves| buffer.save_agent(agent_id, saves)) {
            tracing::warn!(%error, "The streamed text could not be saved before a read.");
        }
    }

    /// `dispose()`: the timers stop and the buffered text is saved (no event).
    pub fn dispose(&self, host: &Arc<AgentHost>) {
        let mut saves = Host { host, events: Vec::new() };
        let mut state = self.state();
        state.buffer.dispose(&mut saves);
        if let Some((_, task)) = state.timer.take() {
            task.abort();
        }
    }
}

/// `snapshot.revision = revision` of `#send`.
fn keep_revision(host: &Arc<AgentHost>, event: &DeltaEvent) {
    let revision = json!(event.revision);
    let updated = host.conversation().with(host, |runtime| -> Result<(), String> {
        let target = match runtime.loaded_target(&event.agent_id, &event.thread_id) {
            Some(target) => target,
            None => {
                runtime.ensure_snapshot(&event.agent_id, Some(&event.thread_id))?;
                crate::conversation::live_target(runtime, &event.agent_id, Some(&event.thread_id))
            }
        };
        runtime.edit_snapshot(&target, |cached| cached["revision"] = revision.clone());
        Ok(())
    });
    if let Err(error) = updated.and_then(|updated| updated) {
        tracing::warn!(%error, "The revision of streamed text could not be kept.");
    }
}

/// The `conversation-delta` event of `#send`.
fn send(host: &Arc<AgentHost>, event: DeltaEvent) {
    host.emit(json!({
        "type": "conversation-delta",
        "agentId": event.agent_id,
        "threadId": event.thread_id,
        "turnId": event.turn_id,
        "messageId": event.message_id,
        "delta": event.delta,
        "createdAt": event.created_at,
        "revision": event.revision,
    }));
}

const STOPPED: &str = "The agent service has stopped.";

/// The `deltas.*` ports of the turn engine (`deps.deltas`).
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let deltas = weak.clone();
    ports.answer(scope, "deltas.buffer", move |request| {
        let host = deltas.upgrade().ok_or(STOPPED)?;
        let input = request.arg(0);
        let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let delta = PendingDelta {
            agent_id: text("agentId"),
            external_thread_id: text("externalThreadId"),
            public_thread_id: text("publicThreadId"),
            turn_id: text("turnId"),
            message_id: text("messageId"),
            text: text("text"),
            created_at: text("createdAt"),
        };
        host.deltas().buffer(&host, delta)?;
        Ok(Value::Null)
    });
    let deltas = weak.clone();
    ports.answer(scope, "deltas.flush", move |request| {
        let host = deltas.upgrade().ok_or(STOPPED)?;
        host.deltas().flush(&host, request.str_arg(0)?)?;
        Ok(Value::Null)
    });
    ports.answer(scope, "deltas.flushTurn", move |request| {
        let host = weak.upgrade().ok_or(STOPPED)?;
        host.deltas().flush_turn(&host, request.str_arg(0)?)?;
        Ok(Value::Null)
    });
}
