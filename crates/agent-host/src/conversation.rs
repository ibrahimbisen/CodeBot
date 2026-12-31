//! The live conversation snapshots of the host: `ConversationRuntime` (`src/backend/agent/conversation-runtime.ts`,
//! ported as `codebot_runtime::conversation_runtime`) over the app database and the agent store.
//!
//! - [`Conversation::with`] runs one call of the runtime on the agent thread. The events that the call published
//!   (`{type: "conversation", snapshot}`, ...) are sent after the call, in order, through [`AgentHost::emit`]: the
//!   TypeScript runtime calls its `emit` hook during the call; here the call ends first, so a stage of `#emit` may use
//!   the runtime again.
//! - Storage ([`HostConversationStore`]): the conversation reads and writes of `crates/db` on the shared connection,
//!   and the thread identity of the agent store ([`ThreadIdentity`], which the agent store gives at the host setup).
//! - The live snapshots of the engine ports ([`HostLiveSnapshots`]): `liveSnapshot` of the TypeScript turn route.
//! - Never call [`Conversation::with`] inside the work of another call: the runtime is locked during the work.
//!
//! Owner: RT-WIRE3.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::ports::LiveSnapshots;
use codebot_bridge::server::Registry;
use codebot_db::store::CodeBotDb;
use codebot_db::{conversation_queries, conversation_writer, thread_messages};
use codebot_runtime::conversation_runtime::{AgentThreadInfo, ConversationRuntime, ConversationStore, Res, Target};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

pub mod ports;

const READ_CONVERSATION: &str = "agent:read-conversation";

pub const METHODS: &[&str] = &[READ_CONVERSATION];

/// `conversation.threadBound`: a provider thread was bound to an agent (the slash commands set it).
pub type ThreadBound = Arc<dyn Fn(&Arc<AgentHost>, &str) + Send + Sync>;

/// `agent:read-conversation` (`scopedHandler(parseAgentId)`, local: `host.readAgentConversation(agentId)`): the
/// conversation of the agent with the read state of the current reader.
pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let host = Arc::clone(host);
    registry.register(READ_CONVERSATION, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let payload = crate::request::scoped_payload(&call.params)?;
            let agent_id = crate::request::agent_id(&payload)?;
            Ok(host
                .run(move |host| async move {
                    let reader = crate::identity::current_reader_id(&host).await?;
                    read_for(&host, &agent_id, &reader)
                })
                .await??)
        }
    });
}

/// `ConversationReader.read(agentId)`: the stored conversation of the agent's own thread; while a turn runs, merged
/// with the live snapshot (`mergeConversationSnapshots`). The mailbox messages are synced into it, and it becomes the
/// live snapshot (`setSnapshot`). An engine may have changed the live snapshot and not saved it yet: such a snapshot is
/// merged too, and it stays as it is.
pub fn read(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Value> {
    let store = host.store()?;
    let agent = store.existing(agent_id)?;
    host.deltas().save_agent(host, agent_id);
    let thread_id = agent.get("threadId").and_then(Value::as_str).map(str::to_string);
    let persisted = store
        .database()
        .with(|db| conversation_queries::read_conversation(db.connection(), agent_id, thread_id.as_deref()))?;
    let (live, unsaved) = host
        .conversation()
        .with(host, |runtime| {
            let live = runtime.snapshot(agent_id)?;
            let own = live.as_ref().is_some_and(|live| live.get("threadId").and_then(Value::as_str) == thread_id.as_deref());
            Ok::<_, String>((live, runtime.unsaved(agent_id).filter(|_| own)))
        })
        .and_then(|read| read)
        .map_err(AgentError::new)?;
    if std::env::var_os("CODEBOT_PORT_TRACE").is_some() {
        let count = |snapshot: &Value| snapshot.get("messages").and_then(Value::as_array).map_or(0, Vec::len);
        eprintln!(
            "read conversation {agent_id}: stored turn {} messages {}, live {:?}",
            persisted["activeTurnId"],
            count(&persisted),
            live.as_ref().map(|live| (live["activeTurnId"].clone(), count(live), live["threadId"].clone()))
        );
    }
    let mut snapshot = persisted;
    if let Some(live) = live.filter(|live| unsaved.is_some() || codebot_runtime::snapshot_cache::active_turn_id(live).is_some()) {
        if let (Some(removed), Some(messages)) = (&unsaved, snapshot.get_mut("messages").and_then(Value::as_array_mut)) {
            messages.retain(|message| !message.get("id").and_then(Value::as_str).is_some_and(|id| removed.iter().any(|gone| gone == id)));
        }
        snapshot = merge_conversation_snapshots(&snapshot, &live);
    }
    crate::mailbox::sync::sync_mailbox_messages(host, &mut snapshot);
    if unsaved.is_none() {
        host.conversation().with(host, |runtime| runtime.set_snapshot(agent_id, &snapshot)).map_err(AgentError::new)?;
    }
    Ok(snapshot)
}

/// `ConversationReader.readFor(agentId, memberId)`: [`read`] with `readState` of the member.
pub fn read_for(host: &Arc<AgentHost>, agent_id: &str, member_id: &str) -> AgentResult<Value> {
    let mut snapshot = read(host, agent_id)?;
    let read_state = crate::reads::read_state(host, member_id, &snapshot)?;
    if let Value::Object(fields) = &mut snapshot {
        fields.insert("readState".into(), read_state);
    }
    Ok(snapshot)
}

/// `mergeConversationSnapshots(stored, live)` (`src/backend/conversation-snapshots.ts`): the live snapshot's ids, turn
/// and revision, over the stored messages merged with the live ones.
pub fn merge_conversation_snapshots(stored: &Value, live: &Value) -> Value {
    let list = |snapshot: &Value| snapshot.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let messages = merge_conversation_messages(&list(stored), &list(live));
    let present = |value: Option<&Value>| value.filter(|value| !value.is_null()).cloned();
    let mut merged = Map::new();
    if let Some(agent_id) = live.get("agentId") {
        merged.insert("agentId".into(), agent_id.clone());
    }
    // `live.threadId ?? stored.threadId`.
    if let Some(thread_id) = present(live.get("threadId")).or_else(|| stored.get("threadId").cloned()) {
        merged.insert("threadId".into(), thread_id);
    }
    for key in ["activeTurnId", "revision"] {
        if let Some(value) = live.get(key) {
            merged.insert(key.into(), value.clone());
        }
    }
    merged.insert("messages".into(), Value::Array(messages));
    Value::Object(merged)
}

/// `mergeConversationMessages(stored, live)`: by id, in the stored order with new live messages after; a message in
/// both keeps the stored fields that the live one has not, its exchange when the live one has no deliveries, and its
/// media; then `sortConversationMessages`.
fn merge_conversation_messages(stored: &[Value], live: &[Value]) -> Vec<Value> {
    let id = |message: &Value| message.get("id").map(key_of).unwrap_or_default();
    let mut messages: Map<String, Value> = Map::new();
    for message in stored {
        messages.insert(id(message), message.clone());
    }
    for message in live {
        let key = id(message);
        let merged = match messages.get(&key) {
            Some(previous) => merge_message(previous, message),
            None => message.clone(),
        };
        // `Map.set` keeps the place of a known key.
        messages.insert(key, merged);
    }
    let merged: Vec<Value> = messages.into_iter().map(|(_, message)| message).collect();
    codebot_runtime::conversation_order::sort_conversation_messages(&merged)
}

/// The `Map` key of a message id (ids are strings; another value keeps its JSON text).
fn key_of(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `{ ...previous, ...message, ...(exchange ? { exchange } : {}), attachments, imageGeneration, videoGeneration }`.
/// A field whose value is `undefined` is left out, as the JSON of the TypeScript object leaves it out.
fn merge_message(previous: &Value, message: &Value) -> Value {
    let present = |value: Option<&Value>| value.filter(|value| !value.is_null()).cloned();
    let has_deliveries = message
        .get("exchange")
        .and_then(|exchange| exchange.get("deliveries"))
        .and_then(Value::as_array)
        .is_some_and(|deliveries| !deliveries.is_empty());
    // `message.exchange?.deliveries.length ? message.exchange : (previous?.exchange ?? message.exchange)`.
    let exchange = if has_deliveries {
        message.get("exchange").cloned()
    } else {
        present(previous.get("exchange")).or_else(|| message.get("exchange").cloned())
    };
    let mut merged = previous.as_object().cloned().unwrap_or_default();
    if let Some(fields) = message.as_object() {
        for (key, value) in fields {
            merged.insert(key.clone(), value.clone());
        }
    }
    // `...(exchange ? { exchange } : {})`: a truthy exchange (an object).
    if let Some(exchange) = exchange.filter(|exchange| exchange.is_object()) {
        merged.insert("exchange".into(), exchange);
    }
    let mut set = |key: &str, value: Option<Value>| match value {
        Some(value) => {
            merged.insert(key.into(), value);
        }
        None => {
            merged.shift_remove(key);
        }
    };
    set("attachments", present(message.get("attachments")).or_else(|| previous.get("attachments").cloned()));
    set(
        "imageGeneration",
        conversation_writer::merge_image_generation(previous.get("imageGeneration"), message.get("imageGeneration")),
    );
    set("videoGeneration", present(message.get("videoGeneration")).or_else(|| previous.get("videoGeneration").cloned()));
    Value::Object(merged)
}

/// What the conversation runtime needs of the agent store: `store.get(agentId)` (thread id and `updatedAt`),
/// `ownsThread`, `ensureThreadIdNow` and `restoreThreadIdentity` (in memory, no write: it undoes an `ensure` in a
/// failed transaction). The agent store implements it and gives it with [`Conversation::set_identity`].
pub trait ThreadIdentity: Send + Sync {
    fn agent_thread(&self, agent_id: &str) -> Option<AgentThreadInfo>;
    fn owns_thread(&self, thread_id: &str) -> bool;
    fn ensure_thread_id_now(&self, agent_id: &str) -> Result<String, String>;
    fn restore_thread_identity(&self, agent_id: &str, thread_id: Option<&str>, updated_at: &str) -> Result<(), String>;
}

/// The storage of the runtime: the app database of the host and the agent store's thread identity.
pub struct HostConversationStore {
    host: Weak<AgentHost>,
    identity: Arc<dyn ThreadIdentity>,
}

impl HostConversationStore {
    fn db<T>(&self, work: impl FnOnce(&CodeBotDb) -> codebot_db::schema::Result<T>) -> Res<T> {
        let host = self.host.upgrade().ok_or_else(|| STOPPED.to_string())?;
        host.with_db(work).map_err(|error| error.message)?.map_err(|error| error.to_string())
    }

    fn exec(&self, statement: &str) -> Res<()> {
        self.db(|db| db.connection().execute_batch(statement).map_err(Into::into))
    }
}

fn read_page(db: &CodeBotDb, agent_id: &str, thread_id: Option<&str>, anchor: &Value, limit: usize) -> codebot_db::schema::Result<Value> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    conversation_queries::read_conversation_page(db.connection(), agent_id, thread_id, anchor, limit, &json!({}))
}

/// The last `count` messages before the cursor, fewer when the chat has no more.
fn read_before(db: &CodeBotDb, agent_id: &str, thread_id: Option<&str>, cursor: String, count: usize) -> codebot_db::schema::Result<Vec<Value>> {
    let mut found: Vec<Value> = Vec::new();
    let mut next = Some(cursor);
    while let Some(cursor) = next.take().filter(|_| found.len() < count) {
        let mut page = read_page(db, agent_id, thread_id, &json!({ "type": "before", "cursor": cursor }), count - found.len())?;
        found.splice(0..0, page["messages"].as_array_mut().map(std::mem::take).unwrap_or_default());
        next = page["pageInfo"]["olderCursor"].as_str().map(str::to_string);
    }
    found.drain(..found.len().saturating_sub(count));
    Ok(found)
}

impl ConversationStore for HostConversationStore {
    fn agent(&mut self, agent_id: &str) -> Option<AgentThreadInfo> {
        self.identity.agent_thread(agent_id)
    }

    fn owns_thread(&mut self, thread_id: &str) -> bool {
        self.identity.owns_thread(thread_id)
    }

    fn ensure_thread_id_now(&mut self, agent_id: &str) -> Res<String> {
        self.identity.ensure_thread_id_now(agent_id)
    }

    fn restore_thread_identity(&mut self, agent_id: &str, thread_id: Option<&str>, updated_at: &str) -> Res<()> {
        self.identity.restore_thread_identity(agent_id, thread_id, updated_at)
    }

    /// A page has whole turns only, so it can have fewer messages than `limit` in a chat with more. The live chat takes
    /// the rest from the turns before.
    fn read_conversation_page_latest(&mut self, agent_id: &str, thread_id: Option<&str>, limit: usize) -> Res<Value> {
        self.db(|db| {
            let mut page = read_page(db, agent_id, thread_id, &json!({ "type": "latest" }), limit)?;
            let count = page["messages"].as_array().map_or(0, Vec::len);
            if count < limit
                && let Some(cursor) = page["pageInfo"]["olderCursor"].as_str().map(str::to_string)
            {
                let mut messages = read_before(db, agent_id, thread_id, cursor, limit - count)?;
                messages.append(page["messages"].as_array_mut().unwrap_or(&mut Vec::new()));
                page["messages"] = Value::Array(messages);
            }
            Ok(page)
        })
    }

    fn messages_before(&mut self, agent_id: &str, thread_id: &str, message_id: &str, count: usize) -> Res<Option<Vec<Value>>> {
        self.db(|db| {
            let cursor = conversation_queries::conversation_cursor_at(db.connection(), thread_id, message_id)?;
            cursor.map(|cursor| read_before(db, agent_id, Some(thread_id), cursor, count)).transpose()
        })
    }

    fn deleted_conversation_message_ids(&mut self, thread_id: &str) -> Res<Vec<String>> {
        self.db(|db| thread_messages::deleted_thread_message_ids(db.connection(), thread_id))
    }

    fn changed_conversation_messages(&mut self, thread_id: &str, messages: &[Value]) -> Res<Vec<Value>> {
        self.db(|db| conversation_writer::changed_conversation_messages(db, thread_id, messages))
    }

    /// `ConversationWriter.persistConversationChanges`: with the command id (`conversation:<eventType>:<uuid>`), the
    /// activity id and the time that TypeScript adds. Without a command id, every write after the first would replay
    /// the first one (`CodeBotDb::dispatch`), and nothing more would be stored.
    fn persist_conversation_changes(&mut self, input: &Value) -> Res<i64> {
        let empty = Map::new();
        let input = input.as_object().unwrap_or(&empty);
        self.db(|db| crate::ports::database::persist_conversation_changes(db, input))
    }

    /// `ConversationWriter.persistStreamingMessage`: with the command id and the time that TypeScript adds.
    fn persist_streaming_message(&mut self, input: &Value) -> Res<i64> {
        let mut input = input.clone();
        if let Value::Object(fields) = &mut input {
            if fields.get("commandId").is_none_or(Value::is_null) {
                let event_type = fields.get("eventType").and_then(Value::as_str).unwrap_or_default().to_string();
                fields.insert("commandId".into(), json!(format!("conversation:{event_type}:{}", uuid::Uuid::new_v4())));
            }
            fields.insert("now".into(), json!(codebot_db::schema::now_iso()));
        }
        self.db(|db| conversation_writer::persist_streaming_message(db, &input))
    }

    fn in_transaction(&mut self) -> bool {
        self.db(|db| Ok(!db.connection().is_autocommit())).unwrap_or(false)
    }

    /// `withTransaction` (`src/backend/database/sqlite-transaction.ts`). The transaction holds a lease of the shared
    /// connection ([`codebot_db::endpoints::MainDb::begin_lease`]) until its commit or rollback, so no statement of
    /// another thread runs inside it. The runtime opens and ends a transaction in one call on the agent thread.
    fn begin_transaction(&mut self, nested: bool) -> Res<()> {
        let host = self.host.upgrade().ok_or_else(|| STOPPED.to_string())?;
        host.main_db().begin_lease();
        let begun = self.exec(if nested { "SAVEPOINT codebot_savepoint" } else { "BEGIN IMMEDIATE" });
        if begun.is_err() {
            host.main_db().end_lease();
        }
        begun
    }

    /// `COMMIT` or `RELEASE`; when it fails, the transaction is rolled back, as `withTransaction` does.
    fn commit_transaction(&mut self, nested: bool) -> Res<()> {
        let committed = self.exec(if nested { "RELEASE codebot_savepoint" } else { "COMMIT" });
        if committed.is_err() {
            self.roll_back(nested);
        }
        if let Some(host) = self.host.upgrade() {
            host.main_db().end_lease();
        }
        committed
    }

    /// `rollback(db, nested)`: nothing when no transaction is open.
    fn rollback_transaction(&mut self, nested: bool) {
        self.roll_back(nested);
        if let Some(host) = self.host.upgrade() {
            host.main_db().end_lease();
        }
    }
}

impl HostConversationStore {
    /// `rollback(db, nested)` with no change to the lease.
    fn roll_back(&self, nested: bool) {
        let rolled = self.db(|db| {
            let connection = db.connection();
            if connection.is_autocommit() {
                return Ok(());
            }
            connection
                .execute_batch(if nested { "ROLLBACK TO codebot_savepoint; RELEASE codebot_savepoint" } else { "ROLLBACK" })
                .map_err(Into::into)
        });
        if let Err(error) = rolled {
            tracing::error!(%error, "The conversation transaction could not be rolled back.");
        }
    }
}

/// The conversation runtime of a host. Made at its first use, when the agent store has given its thread identity.
#[derive(Default)]
pub struct Conversation {
    identity: OnceLock<Arc<dyn ThreadIdentity>>,
    thread_bound: OnceLock<ThreadBound>,
    runtime: Mutex<Option<ConversationRuntime<HostConversationStore>>>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// The text while the agent store has not given its thread identity (the host setup is not done).
const NOT_READY: &str = "The agent store is not ready.";

impl Conversation {
    /// Sets `threadBound` (once, at the host setup).
    pub fn set_thread_bound(&self, hook: ThreadBound) {
        if self.thread_bound.set(hook).is_err() {
            tracing::warn!("The thread-bound hook of the conversation was already set.");
        }
    }

    /// `this.threadBound?.(externalThreadId)`: call it after `bindThread`, outside [`Conversation::with`].
    pub fn thread_bound(&self, host: &Arc<AgentHost>, external_thread_id: &str) {
        if let Some(hook) = self.thread_bound.get() {
            hook(host, external_thread_id);
        }
    }

    /// The thread identity of the agent store (once, at the host setup).
    pub fn set_identity(&self, identity: Arc<dyn ThreadIdentity>) {
        if self.identity.set(identity).is_err() {
            tracing::warn!("The thread identity of the conversation runtime was already set.");
        }
    }

    /// Runs `work` on the runtime (on the agent thread), at the clock of now, then sends the events it published, in
    /// order.
    pub fn with<R>(
        &self,
        host: &Arc<AgentHost>,
        work: impl FnOnce(&mut ConversationRuntime<HostConversationStore>) -> R,
    ) -> Result<R, String> {
        let (result, events) = {
            let mut slot = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            let runtime = match slot.as_mut() {
                Some(runtime) => runtime,
                None => {
                    let identity = self.identity.get().cloned().ok_or_else(|| NOT_READY.to_string())?;
                    let store = HostConversationStore { host: Arc::downgrade(host), identity };
                    slot.insert(ConversationRuntime::with_default_limits(store))
                }
            };
            runtime.set_now(now_ms());
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(runtime))).unwrap_or_else(|panic| {
                runtime.roll_back_open_transactions();
                std::panic::resume_unwind(panic)
            });
            (result, runtime.take_events())
        };
        for event in events {
            host.emit(event);
        }
        Ok(result)
    }
}

/// `conversation.agentForThread(externalThreadId)`.
pub fn agent_for_thread(host: &Arc<AgentHost>, thread_id: &str) -> Option<String> {
    host.conversation()
        .with(host, |runtime| runtime.registry.agent_for_thread(thread_id).map(str::to_string))
        .ok()
        .flatten()
}

/// `isAnswer(message)` (`src/backend/messaging/messaging-threads.ts`): an assistant message with text that is not
/// commentary, a question, a plan or a subagent list.
pub fn is_answer(message: &Value) -> bool {
    use codebot_runtime::turn_lifecycle::subagents::{CONVERSATION_PLAN_ITEM_TYPE, CONVERSATION_SUBAGENTS_ITEM_TYPE};
    let item_type = message.get("itemType").and_then(Value::as_str);
    message.get("author").and_then(Value::as_str) == Some("assistant")
        && !matches!(
            item_type,
            Some("commentary" | "question_prompt" | CONVERSATION_PLAN_ITEM_TYPE | CONVERSATION_SUBAGENTS_ITEM_TYPE)
        )
        && !codebot_runtime::js_text::js_trim(message.get("text").and_then(Value::as_str).unwrap_or_default()).is_empty()
}

/// `#turnAnswer(agentId, turnId, threadId?)`: the text of the last answer of a turn, from the loaded snapshot (of the
/// execution thread when `thread_id` is given), else from the database.
pub fn turn_answer(
    host: &Arc<AgentHost>,
    agent_id: &str,
    turn_id: &str,
    thread_id: Option<&str>,
) -> AgentResult<Option<String>> {
    let of_turn = |messages: &[Value]| -> Vec<Value> {
        messages.iter().filter(|message| message.get("turnId").and_then(Value::as_str) == Some(turn_id)).cloned().collect()
    };
    let loaded = host
        .conversation()
        .with(host, |runtime| {
            let snapshot = match thread_id {
                Some(thread_id) => runtime.loaded_execution_snapshot(thread_id),
                None => runtime.loaded_snapshot(agent_id),
            };
            snapshot.and_then(|snapshot| snapshot.get("messages")).and_then(Value::as_array).map(|messages| of_turn(messages))
        })
        .map_err(AgentError::new)?
        .unwrap_or_default();
    let messages = if loaded.is_empty() {
        host.with_db(|db| conversation_queries::read_turn_assistant_messages(db.connection(), agent_id, turn_id))?
            .map_err(|error| AgentError::new(error.to_string()))?
    } else {
        loaded
    };
    Ok(messages
        .iter()
        .rev()
        .find(|message| is_answer(message))
        .and_then(|message| message.get("text"))
        .and_then(Value::as_str)
        .map(str::to_string))
}

/// `turnActive(agentId, threadId)` of the tasks and the memory review: the thread has an active turn in the database
/// (`database.readActiveTurnId(agentId, threadId) !== null`).
pub fn turn_active(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>) -> AgentResult<bool> {
    let active = host
        .with_db(|db| conversation_queries::read_active_turn_id(db.connection(), agent_id, thread_id))?
        .map_err(|error| AgentError::new(error.to_string()))?;
    Ok(active.is_some())
}

/// `#runsTurn(agentId)`: a snapshot of the agent has a turn running, or a compaction holds the agent.
pub fn runs_turn(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    let working = host.conversation().with(host, |runtime| runtime.any_working_snapshot(agent_id).is_some()).map_err(AgentError::new)?;
    Ok(working || !host.compaction().may_drain(agent_id))
}

/// The body of an append: the message joins the snapshot in conversation order and the database stores it.
fn append_in(
    host: &Arc<AgentHost>,
    runtime: &mut ConversationRuntime<HostConversationStore>,
    agent_id: &str,
    side_thread: Option<&str>,
    message: Value,
    event_type: &str,
) -> Res<()> {
    let mut transaction = runtime.begin_transaction(agent_id, side_thread)?;
    let mut messages = transaction.snapshot.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    messages.push(message.clone());
    transaction.snapshot["messages"] = Value::Array(codebot_runtime::conversation_order::sort_conversation_messages(&messages));
    let mut input = Map::new();
    input.insert("agentId".into(), json!(agent_id));
    input.insert("threadId".into(), json!(transaction.thread_id));
    if let Some(active) = transaction.snapshot.get("activeTurnId") {
        input.insert("activeTurnId".into(), active.clone());
    }
    let written = match side_thread {
        // `#appendSideThreadSystemMessage`: `persistConversationChanges` with the one changed message.
        // The command id, activity id and time are the ones of `ConversationWriter` (`ports::database`).
        Some(_) => {
            input.insert("changedMessages".into(), json!([message]));
            input.insert("eventType".into(), json!(event_type));
            host.with_db(|db| crate::ports::database::persist_conversation_changes(db, &input))
        }
        // `#appendSystemMessage`: `appendConversationMessage` with the command id `conversation:<eventType>:<uuid>` and a
        // new activity id (`conversation-writer.ts`).
        None => {
            input.insert("message".into(), message);
            input.insert("eventType".into(), json!(event_type));
            input.insert("commandId".into(), json!(format!("conversation:{event_type}:{}", uuid::Uuid::new_v4())));
            input.insert("activityId".into(), json!(uuid::Uuid::new_v4().to_string()));
            let input = Value::Object(input);
            host.with_db(|db| conversation_writer::append_conversation_message(db, &input))
        }
    };
    let revision = written.map_err(|error| error.message).and_then(|written| written.map_err(|error| error.to_string()));
    match revision {
        Ok(revision) => {
            transaction.snapshot["revision"] = json!(revision);
            runtime.end_transaction(transaction, true)
        }
        Err(error) => {
            runtime.end_transaction(transaction, false)?;
            Err(error)
        }
    }
}

/// `#appendSystemMessage(agentId, message, eventType)`: a message of the app at its place in the agent's chat
/// (`withConversationTransaction`).
pub fn append_system_message(host: &Arc<AgentHost>, agent_id: &str, message: Value, event_type: &str) -> AgentResult<()> {
    host.conversation()
        .with(host, |runtime| append_in(host, runtime, agent_id, None, message, event_type))
        .and_then(|appended| appended)
        .map_err(AgentError::new)
}

/// `#appendSideThreadSystemMessage(agentId, threadId, message, eventType)`: the same in a task or channel thread
/// (`withThreadTransaction`).
pub fn append_side_thread_system_message(
    host: &Arc<AgentHost>,
    agent_id: &str,
    thread_id: &str,
    message: Value,
    event_type: &str,
) -> AgentResult<()> {
    host.conversation()
        .with(host, |runtime| append_in(host, runtime, agent_id, Some(thread_id), message, event_type))
        .and_then(|appended| appended)
        .map_err(AgentError::new)
}

/// The engine that starts a turn can write that the turn runs after the turn engine ended it. These turns are over, so no
/// chat shows them as its active turn any more, and the queue that waited for them goes on.
pub(crate) fn leave_ended_turns(host: &Arc<AgentHost>, ended: &[String]) {
    let left = host.conversation().with(host, |runtime| -> Result<Vec<String>, String> {
        let mut agents = Vec::new();
        for target in runtime.targets_with_turn(ended) {
            let agent = runtime.edit_snapshot(&target, |live| {
                live["activeTurnId"] = Value::Null;
                live["agentId"].as_str().map(str::to_string)
            });
            agents.extend(agent.flatten());
            runtime.emit_conversation(&target, None, None)?;
        }
        Ok(agents)
    });
    match left.and_then(|left| left) {
        Ok(agents) => agents.iter().for_each(|agent| host.schedule_drain(agent)),
        Err(error) => tracing::warn!(%error, "A chat still shows a turn that is over."),
    }
}

/// The text when the host has stopped.
const STOPPED: &str = "The agent service has stopped.";

/// The live snapshots of the `turns` engine ports (`liveSnapshot` of `RustTurnRoute`: `conversation.ensureSnapshot`).
pub struct HostLiveSnapshots(Weak<AgentHost>);

impl HostLiveSnapshots {
    pub fn new(host: &Arc<AgentHost>) -> Self {
        Self(Arc::downgrade(host))
    }

    fn runtime<R>(&self, work: impl FnOnce(&mut ConversationRuntime<HostConversationStore>) -> R) -> Result<R, String> {
        let host = self.0.upgrade().ok_or_else(|| STOPPED.to_string())?;
        host.conversation().with(&host, work)
    }
}

/// Where `ensureSnapshot(agentId, threadId)` found its snapshot: the execution snapshot of the public thread, else the
/// agent's own.
pub(crate) fn live_target(
    runtime: &ConversationRuntime<HostConversationStore>,
    agent_id: &str,
    thread_id: Option<&str>,
) -> Target {
    if let Some(thread) = thread_id {
        let public = runtime.registry.public_thread_for(thread).unwrap_or(thread);
        if runtime.cache().has_execution(public) {
            return Target::Execution(public.to_string());
        }
    }
    Target::Agent(agent_id.to_string())
}

fn cached(runtime: &ConversationRuntime<HostConversationStore>, target: &Target) -> Option<Value> {
    match target {
        Target::Agent(agent_id) => runtime.cache().agent_snapshot(agent_id).cloned(),
        Target::Execution(thread_id) => runtime.cache().execution_snapshot(thread_id).cloned(),
    }
}

impl LiveSnapshots for HostLiveSnapshots {
    fn resolve(&self, agent_id: &str, thread_id: Option<&str>) -> Result<(Target, Value), String> {
        self.runtime(|runtime| {
            let snapshot = runtime.ensure_snapshot(agent_id, thread_id)?;
            Ok((live_target(runtime, agent_id, thread_id), snapshot))
        })?
    }

    fn current(&self, target: &Target) -> Option<Value> {
        self.runtime(|runtime| cached(runtime, target)).ok().flatten()
    }

    fn edit(&self, target: &Target, edit: &mut dyn FnMut(&mut Map<String, Value>)) -> Option<Value> {
        self.runtime(|runtime| {
            runtime.edit_snapshot(target, |snapshot| {
                if let Some(fields) = snapshot.as_object_mut() {
                    edit(fields);
                }
                snapshot.clone()
            })
        })
        .ok()
        .flatten()
    }

    fn is_over(&self, turn_id: &str) -> bool {
        self.0.upgrade().is_some_and(|host| host.turns().is_over(turn_id))
    }
}
