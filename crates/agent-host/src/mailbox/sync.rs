//! `MailboxSync` (`src/backend/agent/mailbox-sync.ts`) in the host: the runtime's [`MailboxSync`] with its ports
//! ([`HostSyncPorts`]) on the mailbox, the database, the conversation runtime and the hooks of the other parts.
//!
//! Call these on the agent thread, and never while holding the mailbox ([`super::Mailbox::with`]) or the conversation
//! runtime (`host.conversation().with`): the ports take both.
//!
//! The TypeScript sync edits the live snapshot object in place. Here a port hands out a copy and the edited copy goes
//! back to the live snapshot when the sync stores, emits or publishes it ([`HostSyncPorts::store_snapshot`],
//! `emit_conversation`, `publish_conversation`).
use crate::host::AgentHost;
use codebot_runtime::conversation_runtime::Target;
use codebot_runtime::mailbox_sync::{MailboxSync, MailboxSyncPorts};
use codebot_runtime::redaction::Redactor;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

/// `routines.reconcileDelivery(delivery)` (whether a routine changed) and `routines.stateChanged(agentId)` (REV-BD).
pub trait RoutineHooks: Send + Sync {
    fn reconcile_delivery(&self, delivery: &Value) -> bool;
    fn state_changed(&self, agent_id: &str);
}

/// `hooks.queueHold(agentId)`: the hold of a queue (`{ reason, ... }`), or `None`.
pub type QueueHold = Arc<dyn Fn(&Arc<AgentHost>, &str) -> Option<Value> + Send + Sync>;

/// `hooks.threadRequestsChanged(agentId)` (AGENT-TASKS).
pub type ThreadRequestsChanged = Arc<dyn Fn(&Arc<AgentHost>, &str) + Send + Sync>;

/// A queue sync that waits for the one that runs ([`run_stateful`]).
type Pending = Box<dyn FnOnce(&mut MailboxSync, &mut HostSyncPorts<'_>, &Redactor) + Send>;

/// The sync state of the host and the hooks that other parts set.
#[derive(Default)]
pub struct SyncState {
    /// The runtime's sync (its state: the awaited thread requests of the last `emitQueue`).
    sync: Mutex<MailboxSync>,
    /// True while `emitQueue` or `retryDeliveryReconciliation` runs.
    running: std::sync::atomic::AtomicBool,
    /// The queue syncs that a hook asked for meanwhile.
    pending: Mutex<Vec<Pending>>,
    routines: RwLock<Option<Arc<dyn RoutineHooks>>>,
    queue_hold: RwLock<Option<QueueHold>>,
    thread_requests_changed: RwLock<Option<ThreadRequestsChanged>>,
}

fn read<T: Clone>(lock: &RwLock<Option<T>>) -> Option<T> {
    lock.read().unwrap_or_else(PoisonError::into_inner).clone()
}

fn write<T>(lock: &RwLock<Option<T>>, value: T) {
    *lock.write().unwrap_or_else(PoisonError::into_inner) = Some(value);
}

impl SyncState {
    /// Sets the routine hooks (REV-BD: the routine scheduler).
    pub fn set_routines(&self, hooks: Arc<dyn RoutineHooks>) {
        write(&self.routines, hooks);
    }

    /// Sets `hooks.queueHold` (the drain and provider holds).
    pub fn set_queue_hold(&self, hold: QueueHold) {
        write(&self.queue_hold, hold);
    }

    /// Sets `hooks.threadRequestsChanged` (AGENT-TASKS).
    pub fn set_thread_requests_changed(&self, hook: ThreadRequestsChanged) {
        write(&self.thread_requests_changed, hook);
    }
}

/// The ports of [`MailboxSync`] in the host.
pub struct HostSyncPorts<'a> {
    host: &'a Arc<AgentHost>,
}

impl<'a> HostSyncPorts<'a> {
    pub fn new(host: &'a Arc<AgentHost>) -> Self {
        Self { host }
    }

    fn conversation<R>(&self, work: impl FnOnce(&mut codebot_runtime::conversation_runtime::ConversationRuntime<crate::conversation::HostConversationStore>) -> R) -> Option<R> {
        match self.host.conversation().with(self.host, work) {
            Ok(result) => Some(result),
            Err(error) => {
                tracing::warn!(error = %error, "The mailbox sync could not reach the conversation runtime.");
                None
            }
        }
    }

    fn db<T: Default>(&self, work: impl FnOnce(&codebot_db::store::CodeBotDb) -> codebot_db::schema::Result<T>) -> T {
        match self.host.with_db(work) {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "A database read of the mailbox sync failed.");
                T::default()
            }
            Err(error) => {
                tracing::warn!(error = %error.message, "The database of the mailbox sync is not open.");
                T::default()
            }
        }
    }

    /// The edited copy goes back to the live snapshot of its agent.
    fn put_back(&self, snapshot: &Value) {
        let Some(agent_id) = snapshot.get("agentId").and_then(Value::as_str) else { return };
        let target = Target::Agent(agent_id.to_string());
        let copy = snapshot.clone();
        self.conversation(|runtime| runtime.edit_snapshot(&target, |live| *live = copy));
    }
}

fn object_of(entries: impl IntoIterator<Item = (String, Value)>) -> Value {
    Value::Object(entries.into_iter().collect::<Map<String, Value>>())
}

impl MailboxSyncPorts for HostSyncPorts<'_> {
    fn get_delivery(&mut self, id: &str) -> Option<Value> {
        self.host.mailbox().with(|m| m.get_delivery(id)).ok().flatten()
    }

    fn conversation_messages(&mut self, agent_id: &str, from_created_at: Option<&str>) -> Vec<Value> {
        self.host.mailbox().with(|m| m.conversation_messages(agent_id, from_created_at, None)).unwrap_or_default()
    }

    fn reactions_for(&mut self, agent_id: &str) -> Value {
        let reactions = self.host.mailbox().with(|m| m.reactions_for(agent_id));
        object_of(reactions.into_iter().map(|(id, list)| (id, Value::Array(list))))
    }

    fn outgoing_request_status(&mut self, delivery: &Value, expects_reply: bool) -> String {
        self.host.mailbox().with(|m| m.outgoing_request_status(delivery, expects_reply, None))
    }

    fn queued_positions(&mut self) -> Value {
        let positions = self.host.mailbox().with(|m| m.queued_positions());
        object_of(positions.into_iter().map(|(id, position)| (id, json!(position))))
    }

    fn awaited_thread_requests(&mut self) -> Vec<Value> {
        let requests = self.host.mailbox().with(|m| m.awaited_thread_requests());
        requests.iter().map(|request| request.to_value()).collect()
    }

    fn list_queue(&mut self, agent_id: &str) -> Value {
        self.host.mailbox().with(|m| m.list_queue(agent_id)).unwrap_or_default()
    }

    fn task_routine_deliveries(&mut self, agent_id: &str) -> Vec<Value> {
        self.host.mailbox().with(|m| m.task_routine_deliveries(agent_id)).unwrap_or_default()
    }

    fn sender_agent_ids_for_recipient(&mut self, agent_id: &str) -> Vec<String> {
        self.host.mailbox().with(|m| m.sender_agent_ids_for_recipient(agent_id)).unwrap_or_default()
    }

    fn mark_running(&mut self, delivery_id: &str, turn_id: &str) -> Result<(), String> {
        self.host.mailbox().with(|m| m.mark_running(delivery_id, turn_id)).map_err(|error| error.message)
    }

    fn deleted_conversation_message_ids(&mut self, thread_id: &str) -> Vec<String> {
        self.db(|db| codebot_db::thread_messages::deleted_thread_message_ids(db.connection(), thread_id))
    }

    fn read_conversation_page(&mut self, agent_id: &str, thread_id: &str) -> Value {
        self.db(|db| {
            codebot_db::conversation_queries::read_conversation_page(
                db.connection(),
                agent_id,
                Some(thread_id),
                &json!({ "type": "latest" }),
                100,
                &json!({}),
            )
        })
    }

    fn changed_conversation_messages(&mut self, thread_id: &str, messages: &[Value]) -> Vec<Value> {
        self.db(|db| codebot_db::conversation_writer::changed_conversation_messages(db, thread_id, messages))
    }

    fn persist_conversation_changes(&mut self, input: &Value) {
        let mut input = input.clone();
        if let Some(record) = input.as_object_mut() {
            let event = record.get("eventType").and_then(Value::as_str).unwrap_or("").to_string();
            let given = record.get("commandId").is_some_and(|id| !id.is_null());
            if !given {
                record.insert("commandId".into(), json!(format!("conversation:{event}:{}", crate::files::random_uuid())));
            }
            record.insert("commandIdGiven".into(), json!(given));
            record.insert("activityId".into(), json!(crate::files::random_uuid()));
            record.insert("now".into(), json!(codebot_db::schema::now_iso()));
        }
        self.db(|db| codebot_db::conversation_writer::persist_conversation_changes(db, &input).map(|_| ()));
    }

    fn is_execution_thread(&mut self, thread_id: Option<&str>) -> bool {
        self.conversation(|runtime| runtime.is_execution_thread(thread_id)).unwrap_or(false)
    }

    fn snapshot(&mut self, agent_id: &str) -> Option<Value> {
        self.conversation(|runtime| runtime.snapshot(agent_id).ok().flatten()).flatten()
    }

    fn store_snapshot(&mut self, _agent_id: &str, snapshot: Value) {
        self.put_back(&snapshot);
    }

    fn snapshot_to_update(&mut self, agent_id: &str) -> Option<Value> {
        self.snapshot(agent_id)
    }

    fn emit_conversation(&mut self, snapshot: &Value) {
        self.put_back(snapshot);
        let Some(agent_id) = snapshot.get("agentId").and_then(Value::as_str) else { return };
        let target = Target::Agent(agent_id.to_string());
        if let Some(Err(error)) = self.conversation(|runtime| runtime.emit_conversation(&target, None, None)) {
            tracing::warn!(error = %error, "The mailbox sync could not emit the conversation.");
        }
    }

    fn has_published_conversation(&mut self, agent_id: &str) -> bool {
        self.conversation(|runtime| runtime.has_published_conversation(agent_id)).unwrap_or(false)
    }

    fn publish_conversation(&mut self, snapshot: &Value, signature: &str) {
        let mut published = snapshot.clone();
        let published_ok = self.conversation(|runtime| runtime.publish_conversation(&mut published, Some(signature)));
        if let Some(Err(error)) = published_ok {
            tracing::warn!(error = %error, "The mailbox sync could not publish the conversation.");
        }
        self.put_back(&published);
    }

    fn has_snapshot_with_turn(&mut self, agent_id: &str, turn_id: &str) -> bool {
        self.conversation(|runtime| runtime.head_with_turn(agent_id, turn_id).is_some()).unwrap_or(false)
    }

    fn reconcile_delivery(&mut self, delivery: &Value) -> bool {
        read(&self.host.mailbox().sync_state().routines).is_some_and(|routines| routines.reconcile_delivery(delivery))
    }

    fn state_changed(&mut self, agent_id: &str) {
        if let Some(routines) = read(&self.host.mailbox().sync_state().routines) {
            routines.state_changed(agent_id);
        }
    }

    fn emit(&mut self, event: &Value) {
        self.host.emit(event.clone());
    }

    fn emit_error(&mut self, code: &str, error: &str, agent_id: Option<&str>) {
        self.host.emit_error(code, &crate::host::ReportedError::error(error, None), agent_id, None, None);
    }

    fn queue_hold(&mut self, agent_id: &str) -> Option<Value> {
        read(&self.host.mailbox().sync_state().queue_hold).and_then(|hold| hold(self.host, agent_id))
    }

    fn thread_requests_changed(&mut self, agent_id: &str) {
        if let Some(hook) = read(&self.host.mailbox().sync_state().thread_requests_changed) {
            hook(self.host, agent_id);
        }
    }
}

/// Runs a sync that does not use the sync's state (every one but `emitQueue` and `retryDeliveryReconciliation`), with
/// its ports and the app's redactor (a copy, so no lock is held meanwhile).
fn run<R>(host: &Arc<AgentHost>, work: impl FnOnce(&MailboxSync, &mut HostSyncPorts<'_>, &Redactor) -> R) -> R {
    let redactor = host.parts().redactor().clone();
    let mut ports = HostSyncPorts::new(host);
    work(&MailboxSync::default(), &mut ports, &redactor)
}

/// Runs `emitQueue` or `retryDeliveryReconciliation` on the sync's state (no lock is held meanwhile).
///
/// The state is the awaited thread requests of the last `emitQueue`. When a hook of a running one asks for another
/// (TypeScript would run it at once, inside), it runs right after the running one ends, on the state that one left;
/// the state stays the one of the last `emitQueue`, as in TypeScript.
fn run_stateful(host: &Arc<AgentHost>, work: Pending) {
    use std::sync::atomic::Ordering;
    let state = host.mailbox().sync_state();
    if state.running.swap(true, Ordering::SeqCst) {
        state.pending.lock().unwrap_or_else(PoisonError::into_inner).push(work);
        return;
    }
    /// Ends the run even when a sync panics.
    struct Running<'a>(&'a std::sync::atomic::AtomicBool);
    impl Drop for Running<'_> {
        fn drop(&mut self) {
            self.0.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let _running = Running(&state.running);
    let mut sync = std::mem::take(&mut *state.sync.lock().unwrap_or_else(PoisonError::into_inner));
    let mut next = Some(work);
    while let Some(work) = next.take() {
        let redactor = host.parts().redactor().clone();
        let mut ports = HostSyncPorts::new(host);
        work(&mut sync, &mut ports, &redactor);
        let mut pending = state.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if !pending.is_empty() {
            next = Some(pending.remove(0));
        }
    }
    *state.sync.lock().unwrap_or_else(PoisonError::into_inner) = sync;
}

/// `mailboxSync.emitQueue(agentId)`.
pub fn emit_queue(host: &Arc<AgentHost>, agent_id: &str) {
    let agent_id = agent_id.to_string();
    run_stateful(host, Box::new(move |sync, ports, redactor| sync.emit_queue(ports, redactor, &agent_id)));
}

/// `mailboxSync.queueSnapshot(agentId)`.
pub fn queue_snapshot(host: &Arc<AgentHost>, agent_id: &str) -> Value {
    run(host, |sync, ports, _| sync.queue_snapshot(ports, agent_id))
}

/// `mailboxSync.withHold(queue)`.
pub fn with_hold(host: &Arc<AgentHost>, queue: Value) -> Value {
    run(host, |sync, ports, _| sync.with_hold(ports, queue))
}

/// `mailboxSync.syncDeliveryMessage(snapshot, deliveryId)` on a snapshot value.
pub fn sync_delivery_message(host: &Arc<AgentHost>, snapshot: &mut Value, delivery_id: &str) {
    run(host, |sync, ports, _| sync.sync_delivery_message(ports, snapshot, delivery_id));
}

/// `mailboxSync.syncMailboxMessages(snapshot)` on a snapshot value.
pub fn sync_mailbox_messages(host: &Arc<AgentHost>, snapshot: &mut Value) {
    run(host, |sync, ports, redactor| sync.sync_mailbox_messages(ports, redactor, snapshot, None));
}

/// `mailboxSync.refreshQueuePositions(messages)`: the queued deliveries of a page get their queue positions (added by
/// AGENT-STORE for `agent:read-conversation-page`).
pub fn refresh_queue_positions(host: &Arc<AgentHost>, messages: &mut [Value]) {
    run(host, |sync, ports, _| sync.refresh_queue_positions(ports, messages));
}

/// `mailboxSync.reconcilePersistedMailboxMessages(agent)`.
pub fn reconcile_persisted_mailbox_messages(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>) {
    run(host, |sync, ports, redactor| sync.reconcile_persisted_mailbox_messages(ports, redactor, agent_id, thread_id));
}

/// The body of `mailboxSync.retryDeliveryReconciliation(agentId, turnId, deliveryIds)`: TypeScript runs it in a
/// microtask, so the caller runs it after its own step ([`AgentHost::spawn`]).
pub fn retry_delivery_reconciliation(host: &Arc<AgentHost>, agent_id: &str, turn_id: Option<&str>, delivery_ids: &[String]) {
    let (agent_id, turn_id, delivery_ids) = (agent_id.to_string(), turn_id.map(str::to_string), delivery_ids.to_vec());
    run_stateful(
        host,
        Box::new(move |sync, ports, redactor| {
            sync.retry_delivery_reconciliation(ports, redactor, &agent_id, turn_id.as_deref(), &delivery_ids);
        }),
    );
}

/// Edits the live snapshot at `target` with `edit` (on a copy, outside the conversation lock) and gives the new value.
pub(crate) fn edit_live(host: &Arc<AgentHost>, target: &Target, edit: impl FnOnce(&Arc<AgentHost>, &mut Value)) -> Result<Value, String> {
    let current = host
        .conversation()
        .with(host, |runtime| runtime.edit_snapshot(target, |live| live.clone()))?
        .ok_or_else(|| "The conversation snapshot is no longer kept.".to_string())?;
    let mut snapshot = current;
    edit(host, &mut snapshot);
    let stored = snapshot.clone();
    host.conversation().with(host, |runtime| runtime.edit_snapshot(target, |live| *live = stored))?;
    Ok(snapshot)
}

/// The `mailboxSync.*` engine ports in `scope`. `syncDeliveryMessage` and `syncMailboxMessages` edit the live snapshot
/// of their argument and answer it (the route's special cases); `emitQueue` and `retryDeliveryReconciliation` answer
/// `null`.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    ports.answer(scope, "mailboxSync.emitQueue", move |request| {
        let host = weak.upgrade().ok_or_else(super::ports::not_ready)?;
        emit_queue(&host, request.arg(0).as_str().unwrap_or(""));
        Ok(Value::Null)
    });
    let weak = Arc::downgrade(host);
    ports.answer(scope, "mailboxSync.retryDeliveryReconciliation", move |request| {
        let host = weak.upgrade().ok_or_else(super::ports::not_ready)?;
        let agent_id = request.arg(0).as_str().unwrap_or("").to_string();
        let turn_id = request.arg(1).as_str().map(str::to_string);
        let delivery_ids: Vec<String> = request
            .arg(2)
            .as_array()
            .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        host.spawn(move |host| async move {
            retry_delivery_reconciliation(&host, &agent_id, turn_id.as_deref(), &delivery_ids);
        });
        Ok(Value::Null)
    });
    let weak = Arc::downgrade(host);
    ports.answer(scope, "mailboxSync.syncDeliveryMessage", move |request| {
        let host = weak.upgrade().ok_or_else(super::ports::not_ready)?;
        let delivery_id = request.arg(1).as_str().unwrap_or("").to_string();
        match request.live_target(0).cloned() {
            Some(target) => edit_live(&host, &target, |host, snapshot| sync_delivery_message(host, snapshot, &delivery_id)),
            None => {
                let mut snapshot = request.arg(0).clone();
                sync_delivery_message(&host, &mut snapshot, &delivery_id);
                Ok(snapshot)
            }
        }
    });
    let weak = Arc::downgrade(host);
    ports.answer(scope, "mailboxSync.syncMailboxMessages", move |request| {
        let host = weak.upgrade().ok_or_else(super::ports::not_ready)?;
        match request.live_target(0).cloned() {
            Some(target) => edit_live(&host, &target, sync_mailbox_messages),
            None => {
                let mut snapshot = request.arg(0).clone();
                sync_mailbox_messages(&host, &mut snapshot);
                Ok(snapshot)
            }
        }
    });
}
