//! The chat snapshot state machine of `ConversationRuntime` (`src/backend/agent/conversation-runtime.ts`), owned by Rust:
//! which snapshot an agent or execution thread has, `ensureSnapshot`, `setSnapshot`, `emitConversation` with change
//! detection by message signatures (so only changed and removed messages are written), the published-signature check
//! that skips an unchanged chat, `forgetDeletedMessage`, `forgetAgent`, the thread registry and the two transaction
//! wrappers. The cache itself (bounding, byte limits, LRU eviction) is [`SnapshotCache`]; the thread binding tables are
//! [`ThreadRegistry`]; storage is the [`ConversationStore`] trait. Replayed against the real TS (`tests/conversation_runtime.rs`).
//!
//! Differences from the TS, by design: snapshots are values owned by the runtime, so a caller changes the live one through
//! [`ConversationRuntime::edit_snapshot`] and then emits it by [`Target`]; a snapshot built elsewhere is emitted with
//! [`ConversationRuntime::emit_detached`] (the TS identity check `cached.snapshot === snapshot` is false for it). An evicted
//! snapshot is reloaded from storage (no `WeakRef`). Nested transactions queue their commit and rollback effects on the
//! outer transaction, as the TS `withDatabaseTransaction` does. The "sent again with no stored change" warning counter is not kept (it only logs).
//! In the TS nothing runs between a change of a snapshot and its emit. An engine does both in two port calls, so the runtime
//! knows what is not saved yet ([`ConversationRuntime::unsaved`]): it stays in the live snapshot and the next emit saves it.

use crate::conversation_order::sort_conversation_messages;
use crate::snapshot_cache::{
    Cached, DEFAULT_LIMITS, Limits, SnapshotCache, WithStored, active_turn_id, content_signature, is_mailbox_message, message_signature,
    messages_of, with_stored_before,
};
use crate::thread_registry::{OrderedMap, ThreadRegistry};
use crate::turn_lifecycle::{StreamedMessage, TextPiece, append_text};
use serde_json::{Value, json};
use std::collections::HashSet;

pub type Res<T> = Result<T, String>;

const PAGE_LIMIT: usize = 100;
const IDLE_MS: u64 = 10 * 60_000;

#[derive(Debug, Clone, PartialEq)]
pub struct AgentThreadInfo {
    pub thread_id: Option<String>,
    pub updated_at: String,
}

/// Storage the runtime needs (names and shapes: `p4-runtime-ports.md`).
pub trait ConversationStore {
    fn agent(&mut self, agent_id: &str) -> Option<AgentThreadInfo>;
    fn owns_thread(&mut self, thread_id: &str) -> bool;
    fn ensure_thread_id_now(&mut self, agent_id: &str) -> Res<String>;
    fn restore_thread_identity(&mut self, agent_id: &str, thread_id: Option<&str>, updated_at: &str) -> Res<()>;
    /// `readConversationPage(agentId, threadId, {type: "latest"}, limit)`: `{agentId, threadId, activeTurnId, revision, messages}`.
    fn read_conversation_page_latest(&mut self, agent_id: &str, thread_id: Option<&str>, limit: usize) -> Res<Value>;
    /// The last `count` stored messages before `message_id`, fewer when the chat has no more. `None`: the store does not
    /// know the message.
    fn messages_before(&mut self, _agent_id: &str, _thread_id: &str, _message_id: &str, _count: usize) -> Res<Option<Vec<Value>>> {
        Ok(None)
    }
    fn deleted_conversation_message_ids(&mut self, thread_id: &str) -> Res<Vec<String>>;
    fn changed_conversation_messages(&mut self, thread_id: &str, messages: &[Value]) -> Res<Vec<Value>>;
    fn persist_conversation_changes(&mut self, input: &Value) -> Res<i64>;
    fn persist_streaming_message(&mut self, input: &Value) -> Res<i64>;
    /// `connection.isTransaction`.
    fn in_transaction(&mut self) -> bool;
    /// `BEGIN IMMEDIATE` (`nested` false) or `SAVEPOINT` (true).
    fn begin_transaction(&mut self, nested: bool) -> Res<()>;
    /// `COMMIT` or `RELEASE`.
    fn commit_transaction(&mut self, nested: bool) -> Res<()>;
    /// `ROLLBACK` or `ROLLBACK TO` + `RELEASE`.
    fn rollback_transaction(&mut self, nested: bool);
}

/// A snapshot of the runtime that a caller changes and emits.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Agent(String),
    Execution(String),
}

/// An open `withConversationTransaction` / `withThreadTransaction`.
#[derive(Debug, Clone, PartialEq)]
pub struct Transaction {
    pub thread_id: String,
    pub snapshot: Value,
}

/// What a transaction does after the database commit or rollback (`onCommit` / `onRollback` of `withDatabaseTransaction`).
enum Effect {
    Publish { agent_id: String, side: bool, snapshot: Value },
    Restore { agent_id: String, previous_agent: Option<AgentThreadInfo>, previous_snapshot: Option<Value> },
}

/// The effects the outermost transaction owns (`TransactionScope`); nested transactions queue theirs here.
#[derive(Default)]
struct Scope {
    rollback: Vec<Effect>,
    commit: Vec<Effect>,
}

struct Pending {
    agent_id: String,
    side_thread: Option<String>,
    /// The database was already in a transaction when this one began.
    nested: bool,
    /// An outer transaction of this runtime owns the scope.
    owned: bool,
    rollback_mark: usize,
    commit_mark: usize,
    previous_agent: Option<AgentThreadInfo>,
    previous_snapshot: Option<Value>,
}

pub struct ConversationRuntime<S: ConversationStore> {
    pub store: S,
    cache: SnapshotCache,
    pub registry: ThreadRegistry,
    task_threads: OrderedMap<()>,
    channel_threads: OrderedMap<String>,
    forgotten: HashSet<String>,
    signatures: OrderedMap<String>,
    deleted_ids: OrderedMap<HashSet<String>>,
    /// Each chat below the limit that gets no older messages: its first message that did not go through the mailbox and,
    /// when older ones do not fit, the first message after them ([`Self::with_older_messages`]).
    chat_starts: OrderedMap<(String, Option<String>)>,
    publishes: u64,
    events: Vec<Value>,
    pending: Vec<Pending>,
    scope: Option<Scope>,
}

/// A snapshot without its messages: the agent, the thread, the active turn and the revision of the chat.
fn head_of(snapshot: &Value) -> Value {
    let Some(record) = snapshot.as_object() else { return snapshot.clone() };
    Value::Object(record.iter().filter(|(key, _)| *key != "messages").map(|(key, value)| (key.clone(), value.clone())).collect())
}

fn s_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn is_turn_end_event(event_type: &str) -> bool {
    matches!(event_type, "turn.completed" | "turn.reconciled-after-restart" | "turn.interrupted-by-restart")
}

fn page_snapshot(page: &Value) -> Value {
    json!({
        "agentId": page.get("agentId").cloned().unwrap_or(Value::Null),
        "threadId": page.get("threadId").cloned().unwrap_or(Value::Null),
        "activeTurnId": page.get("activeTurnId").cloned().unwrap_or(Value::Null),
        "revision": page.get("revision").cloned().unwrap_or(Value::Null),
        "messages": page.get("messages").cloned().unwrap_or_else(|| json!([])),
    })
}

impl<S: ConversationStore> ConversationRuntime<S> {
    pub fn new(store: S, limits: Limits) -> Self {
        ConversationRuntime {
            store,
            cache: SnapshotCache::new(limits),
            registry: ThreadRegistry::default(),
            task_threads: OrderedMap::default(),
            channel_threads: OrderedMap::default(),
            forgotten: HashSet::new(),
            signatures: OrderedMap::default(),
            deleted_ids: OrderedMap::default(),
            chat_starts: OrderedMap::default(),
            publishes: 0,
            events: Vec::new(),
            pending: Vec::new(),
            scope: None,
        }
    }

    pub fn with_default_limits(store: S) -> Self {
        Self::new(store, DEFAULT_LIMITS)
    }

    /// Sets the clock (`Date.now()` in the TS) used to stamp cache entries.
    pub fn set_now(&mut self, now_ms: u64) {
        self.cache.now = now_ms;
    }

    pub fn cache(&self) -> &SnapshotCache {
        &self.cache
    }

    /// The events published since the last call (`{type: "conversation", snapshot}`).
    pub fn take_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }

    fn agent_thread(&mut self, agent_id: &str) -> Option<String> {
        self.store.agent(agent_id).and_then(|a| a.thread_id)
    }

    // ---- snapshots ----

    /// `snapshot(agentId)`: the live snapshot (reloaded from storage when it was evicted).
    pub fn snapshot(&mut self, agent_id: &str) -> Res<Option<Value>> {
        if self.cache.agent_snapshot(agent_id).is_some() {
            self.cache.touch_agent(agent_id);
            return Ok(self.cache.agent_snapshot(agent_id).cloned());
        }
        let Some(thread) = self.cache.evicted_thread(agent_id).map(str::to_string) else { return Ok(None) };
        let page = self.store.read_conversation_page_latest(agent_id, Some(&thread), PAGE_LIMIT)?;
        let snapshot = page_snapshot(&page);
        self.cache.keep_agent(agent_id, &snapshot, None);
        Ok(Some(self.cache.agent_snapshot(agent_id).cloned().unwrap_or(snapshot)))
    }

    pub fn loaded_snapshot(&self, agent_id: &str) -> Option<&Value> {
        self.cache.agent_snapshot(agent_id)
    }

    /// `setSnapshot(agentId, snapshot)`.
    pub fn set_snapshot(&mut self, agent_id: &str, snapshot: &Value) {
        if s_of(snapshot, "threadId").is_some_and(|t| self.forgotten.contains(t)) {
            return;
        }
        if let Some(current) = self.cache.agent_snapshot(agent_id).cloned()
            && active_turn_id(&current).is_some()
            && active_turn_id(&current) == active_turn_id(snapshot)
        {
            let bounded = crate::snapshot_cache::bounded_conversation_snapshot(snapshot, &self.cache.limits, self.cache.now, None).snapshot;
            let mut merged = current;
            for key in ["threadId", "activeTurnId", "revision", "messages"] {
                merged[key] = bounded.get(key).cloned().unwrap_or(Value::Null);
            }
            self.cache.put_agent(agent_id, &merged);
            self.cache.remember_read(agent_id);
            return;
        }
        let own_thread = self.agent_thread(agent_id);
        match s_of(snapshot, "threadId") {
            Some(thread) if own_thread.as_deref() != Some(thread) => self.cache.put_execution(thread, snapshot),
            _ => {
                self.cache.put_agent(agent_id, snapshot);
                self.cache.remember_read(agent_id);
            }
        }
    }

    /// What the store does not have yet of the live snapshot of the agent: `None` when it has all, else the messages that
    /// must still leave it.
    pub fn unsaved(&self, agent_id: &str) -> Option<Vec<String>> {
        self.unsaved_in(self.cache.agent_snapshot(agent_id)?, self.cache.agent_cached(agent_id)?)
    }

    fn unsaved_in(&self, snapshot: &Value, cached: &Cached) -> Option<Vec<String>> {
        let deleted = s_of(snapshot, "threadId").and_then(|thread| self.deleted_ids.get(thread));
        cached.unsaved_in(snapshot, |id| deleted.is_some_and(|ids| ids.contains(id)))
    }

    /// `evictIdleSnapshots(now)`.
    pub fn evict_idle_snapshots(&mut self, now_ms: u64) {
        let in_tx = self.store.in_transaction();
        self.cache.evict_idle(now_ms, IDLE_MS, in_tx);
    }

    /// Runs `edit` on the live snapshot (the TS callers mutate the object they got from `ensureSnapshot`).
    pub fn edit_snapshot<R>(&mut self, target: &Target, edit: impl FnOnce(&mut Value) -> R) -> Option<R> {
        let snapshot = match target {
            Target::Agent(id) => self.cache.agent_snapshot_mut(id),
            Target::Execution(id) => self.cache.execution_snapshot_mut(id),
        }?;
        Some(edit(snapshot))
    }

    /// Where `ensureSnapshot(agentId, threadId)` finds its snapshot when it needs no read from the store.
    pub fn loaded_target(&self, agent_id: &str, thread_id: &str) -> Option<Target> {
        let public = self.registry.public_thread_for(thread_id).unwrap_or(thread_id);
        if self.cache.has_execution(public) {
            let execution = self.loaded_execution_snapshot(public)?;
            return (s_of(execution, "agentId") == Some(agent_id)).then(|| Target::Execution(public.to_string()));
        }
        let own = self.cache.agent_snapshot(agent_id)?;
        [Some(thread_id), Some(public)].contains(&s_of(own, "threadId")).then(|| Target::Agent(agent_id.to_string()))
    }

    /// Adds a piece of streamed text to its message in the live snapshot itself ([`append_text`]). `None`, with no
    /// change: the snapshot is not loaded, or the piece needs the full handling of the turn loop.
    pub fn append_text(&mut self, agent_id: &str, thread_id: &str, piece: &TextPiece<'_>) -> Option<StreamedMessage> {
        let target = self.loaded_target(agent_id, thread_id)?;
        self.edit_snapshot(&target, |snapshot| append_text(snapshot, piece))?
    }

    // ---- the working turns, which the app and the engines look up all the time: heads, without the messages ([`head_of`]) ----

    /// `activeSnapshots()`: agent snapshots, then execution snapshots, as `(agentId, head)`.
    pub fn active_snapshots(&self) -> Vec<(String, Value)> {
        self.cache.snapshots().map(|(id, s)| (id.to_string(), head_of(s))).collect()
    }

    /// The live snapshots of the agent in which a turn runs.
    fn working(&self, agent_id: &str) -> impl Iterator<Item = &Value> {
        self.cache.snapshots().filter(move |(id, s)| *id == agent_id && active_turn_id(s).is_some()).map(|(_, s)| s)
    }

    /// `workingSnapshot(agentId)`, as a head.
    pub fn working_snapshot(&self, agent_id: &str) -> Option<Value> {
        self.working(agent_id).find(|s| !self.is_side_thread(s_of(s, "threadId"))).map(head_of)
    }

    /// `anyWorkingSnapshot(agentId)`, as a head.
    pub fn any_working_snapshot(&self, agent_id: &str) -> Option<Value> {
        self.working(agent_id).next().map(head_of)
    }

    /// The live snapshots in which one of these turns is the active one.
    pub fn targets_with_turn(&self, turns: &[String]) -> Vec<Target> {
        let runs = |snapshot: Option<&Value>| snapshot.and_then(active_turn_id).is_some_and(|turn| turns.iter().any(|one| one == turn));
        let agents = self.cache.agent_ids().into_iter().filter(|id| runs(self.cache.agent_snapshot(id))).map(Target::Agent);
        let threads = self.cache.execution_ids().into_iter().filter(|id| runs(self.cache.execution_snapshot(id))).map(Target::Execution);
        agents.chain(threads).collect()
    }

    fn with_turn(&self, agent_id: &str, turn_id: &str) -> Option<&Value> {
        self.working(agent_id).find(|s| active_turn_id(s) == Some(turn_id))
    }

    /// `snapshotWithTurn(agentId, turnId)`: the whole snapshot. [`Self::head_with_turn`] is enough for its thread.
    pub fn snapshot_with_turn(&self, agent_id: &str, turn_id: &str) -> Option<Value> {
        self.with_turn(agent_id, turn_id).cloned()
    }

    pub fn head_with_turn(&self, agent_id: &str, turn_id: &str) -> Option<Value> {
        self.with_turn(agent_id, turn_id).map(head_of)
    }

    fn working_executions(&self, agent_id: &str) -> impl Iterator<Item = &Value> {
        self.cache.execution_snapshots().filter(move |s| s_of(s, "agentId") == Some(agent_id) && active_turn_id(s).is_some())
    }

    /// `workingTaskSnapshots(agentId)`, as heads.
    pub fn working_task_snapshots(&self, agent_id: &str) -> Vec<Value> {
        self.working_executions(agent_id).filter(|s| self.is_task_thread(s_of(s, "threadId"))).map(head_of).collect()
    }

    /// `workingChannelSnapshots(agentId)`, as heads.
    pub fn working_channel_snapshots(&self, agent_id: &str) -> Vec<Value> {
        self.working_executions(agent_id).filter(|s| self.channel_for_thread(s_of(s, "threadId")).is_some()).map(head_of).collect()
    }

    // ---- threads ----

    pub fn register_channel_thread(&mut self, agent_id: &str, thread_id: &str, channel_id: &str) -> Res<()> {
        if self.forgotten.contains(thread_id) || self.store.owns_thread(thread_id) {
            return Ok(());
        }
        self.channel_threads.set(thread_id, channel_id.to_string());
        self.register_execution_thread(agent_id, thread_id)
    }

    pub fn channel_for_thread(&self, thread_id: Option<&str>) -> Option<&str> {
        thread_id.and_then(|t| self.channel_threads.get(t)).map(String::as_str)
    }

    pub fn is_side_thread(&self, thread_id: Option<&str>) -> bool {
        self.is_task_thread(thread_id) || self.channel_for_thread(thread_id).is_some()
    }

    pub fn register_task_thread(&mut self, agent_id: &str, thread_id: &str) -> Res<()> {
        if self.forgotten.contains(thread_id) || self.store.owns_thread(thread_id) {
            return Ok(());
        }
        self.task_threads.set(thread_id, ());
        self.register_execution_thread(agent_id, thread_id)
    }

    pub fn is_task_thread(&self, thread_id: Option<&str>) -> bool {
        thread_id.is_some_and(|t| self.task_threads.has(t))
    }

    pub fn register_execution_thread(&mut self, agent_id: &str, thread_id: &str) -> Res<()> {
        if self.forgotten.contains(thread_id) || self.store.owns_thread(thread_id) {
            return Ok(());
        }
        if !self.cache.has_execution(thread_id) {
            let page = self.store.read_conversation_page_latest(agent_id, Some(thread_id), PAGE_LIMIT)?;
            let snapshot = json!({
                "agentId": agent_id,
                "threadId": page.get("threadId").cloned().unwrap_or(Value::Null),
                "activeTurnId": page.get("activeTurnId").cloned().unwrap_or(Value::Null),
                "revision": page.get("revision").cloned().unwrap_or(Value::Null),
                "messages": page.get("messages").cloned().unwrap_or_else(|| json!([])),
            });
            self.cache.set_execution(thread_id, &snapshot, None);
        }
        Ok(())
    }

    pub fn loaded_execution_snapshot(&self, thread_id: &str) -> Option<&Value> {
        if self.cache.execution_has_cache(thread_id) { self.cache.execution_snapshot(thread_id) } else { None }
    }

    /// `executionSnapshot(threadId)`: reloads the messages of an execution thread whose cache was dropped.
    pub fn execution_snapshot(&mut self, thread_id: &str) -> Res<Option<Value>> {
        let Some(execution) = self.cache.execution_snapshot(thread_id).cloned() else { return Ok(None) };
        if self.cache.execution_has_cache(thread_id) {
            return Ok(Some(execution));
        }
        let agent_id = s_of(&execution, "agentId").unwrap_or("").to_string();
        let page = self.store.read_conversation_page_latest(&agent_id, Some(thread_id), PAGE_LIMIT)?;
        let reloaded = json!({
            "agentId": agent_id,
            "threadId": page.get("threadId").cloned().unwrap_or(Value::Null),
            "activeTurnId": page.get("activeTurnId").cloned().unwrap_or(Value::Null),
            "revision": page.get("revision").cloned().unwrap_or(Value::Null),
            "messages": page.get("messages").cloned().unwrap_or_else(|| json!([])),
        });
        self.cache.set_execution(thread_id, &reloaded, None);
        Ok(Some(self.loaded_execution_snapshot(thread_id).cloned().unwrap_or(reloaded)))
    }

    pub fn is_execution_thread(&self, thread_id: Option<&str>) -> bool {
        thread_id.is_some_and(|t| self.cache.has_execution(t))
    }

    pub fn snapshot_of_message(&mut self, agent_id: &str, thread_id: &str, message_id: &str) -> Res<Value> {
        let public = self.registry.public_thread_for(thread_id).unwrap_or(thread_id);
        let live = match self.cache.execution_snapshot(public) {
            Some(execution) => {
                Some(execution).filter(|_| self.cache.execution_has_cache(public) && s_of(execution, "agentId") == Some(agent_id))
            }
            None => self.cache.agent_snapshot(agent_id).filter(|cached| [Some(thread_id), Some(public)].contains(&s_of(cached, "threadId"))),
        };
        if let Some(fields) = live.and_then(Value::as_object) {
            let kept = fields.iter().map(|(key, value)| {
                let messages = value.as_array().filter(|_| key == "messages").map(|messages| {
                    messages.iter().filter(|message| s_of(message, "id") == Some(message_id)).cloned().collect::<Vec<_>>()
                });
                (key.clone(), messages.map_or_else(|| value.clone(), Value::Array))
            });
            return Ok(Value::Object(kept.collect()));
        }
        self.ensure_snapshot(agent_id, Some(thread_id))
    }

    /// `ensureSnapshot(agentId, threadId)`.
    pub fn ensure_snapshot(&mut self, agent_id: &str, thread_id: Option<&str>) -> Res<Value> {
        let public_id = thread_id.map(|t| self.registry.public_thread_for(t).unwrap_or(t).to_string());
        if let Some(public) = &public_id
            && let Some(execution) = self.cache.execution_snapshot(public).cloned()
        {
            if s_of(&execution, "agentId") != Some(agent_id) {
                return Err("Execution thread belongs to another agent.".into());
            }
            return Ok(self.execution_snapshot(public)?.unwrap_or(execution));
        }
        if let Some(cached) = self.cache.agent_snapshot(agent_id)
            && (thread_id.is_none() || [thread_id, public_id.as_deref()].contains(&s_of(cached, "threadId")))
        {
            return Ok(cached.clone());
        }
        let public_thread = self.agent_thread(agent_id).or_else(|| thread_id.map(str::to_string));
        if self.unsaved(agent_id).is_some()
            && let Some(live) = self.cache.agent_snapshot(agent_id)
            && s_of(live, "threadId") == public_thread.as_deref()
        {
            return Ok(live.clone());
        }
        let page = self.store.read_conversation_page_latest(agent_id, public_thread.as_deref(), PAGE_LIMIT)?;
        let snapshot = json!({
            "agentId": agent_id,
            "threadId": if page.get("threadId").is_some_and(|t| !t.is_null()) { page["threadId"].clone() } else { json!(public_thread) },
            "activeTurnId": page.get("activeTurnId").cloned().unwrap_or(Value::Null),
            "revision": page.get("revision").cloned().unwrap_or(Value::Null),
            "messages": page.get("messages").cloned().unwrap_or_else(|| json!([])),
        });
        self.cache.keep_agent(agent_id, &snapshot, None);
        Ok(self.cache.agent_snapshot(agent_id).cloned().unwrap_or(snapshot))
    }

    pub fn public_thread_id(&mut self, agent_id: &str, fallback: &str) -> String {
        if let Some(p) = self.registry.public_thread_for(fallback) {
            return p.to_string();
        }
        if self.cache.has_execution(fallback) {
            return fallback.to_string();
        }
        self.agent_thread(agent_id).unwrap_or_else(|| fallback.to_string())
    }

    pub fn has_published_conversation(&mut self, agent_id: &str) -> bool {
        let key = self.agent_thread(agent_id).unwrap_or_else(|| agent_id.to_string());
        self.signatures.has(&key)
    }

    // ---- emit and publish ----

    /// `emitConversation(snapshot, eventType, detail)` for a live snapshot.
    pub fn emit_conversation(&mut self, target: &Target, event_type: Option<&str>, detail: Option<Value>) -> Res<()> {
        self.emit_live(target, event_type, detail, None)
    }

    /// `emitReplacedMessage(snapshot, messageId, eventType)` for a live snapshot.
    pub fn emit_replaced_message(&mut self, target: &Target, message_id: &str, event_type: &str) -> Res<()> {
        self.emit_live(target, Some(event_type), Some(json!({ "messageId": message_id })), Some(message_id))
    }

    fn emit_live(&mut self, target: &Target, event_type: Option<&str>, detail: Option<Value>, replaced: Option<&str>) -> Res<()> {
        let Some(mut snapshot) = (match target {
            Target::Agent(id) => self.cache.agent_snapshot(id).cloned(),
            Target::Execution(id) => self.cache.execution_snapshot(id).cloned(),
        }) else {
            return Ok(());
        };
        self.emit_inner(&mut snapshot, Some(target), event_type, detail, replaced)
    }

    /// Emits a snapshot that did not come from the cache (the TS identity check fails): every message is compared with the
    /// store, nothing is detected as removed. The snapshot is changed (revision) and becomes the cached one.
    pub fn emit_detached(&mut self, snapshot: &mut Value, event_type: Option<&str>, detail: Option<Value>) -> Res<()> {
        self.emit_inner(snapshot, None, event_type, detail, None)
    }

    fn emit_inner(&mut self, snapshot: &mut Value, live: Option<&Target>, event_type: Option<&str>, detail: Option<Value>, replaced: Option<&str>) -> Res<()> {
        let event_type = event_type.unwrap_or("conversation.snapshot-updated").to_string();
        let detail = detail.unwrap_or_else(|| json!({ "activeTurnId": snapshot.get("activeTurnId").cloned().unwrap_or(Value::Null), "messageCount": messages_of(snapshot).len() }));
        let thread = s_of(snapshot, "threadId").map(str::to_string);
        if thread.as_ref().is_some_and(|t| self.forgotten.contains(t)) {
            return Ok(());
        }
        self.drop_deleted_messages(snapshot)?;
        let sorted = sort_conversation_messages(messages_of(snapshot));
        snapshot["messages"] = Value::Array(sorted);
        let signature = content_signature(snapshot);
        let key = thread.clone().unwrap_or_else(|| s_of(snapshot, "agentId").unwrap_or("").to_string());
        let unchanged = self.signatures.get(&key) == Some(&signature);
        let turn_end = is_turn_end_event(&event_type);
        if unchanged && !turn_end && self.cached_for(snapshot, live).is_none_or(|cached| self.unsaved_in(snapshot, &cached).is_none()) {
            self.retain_published(snapshot, Some(&signature));
            return Ok(());
        }
        if let Some(thread) = &thread {
            let cached = self.cached_for(snapshot, live);
            let changed = self.changed_messages(snapshot, thread, cached.as_ref())?;
            let removed = cached.as_ref().map(|cached| cached.removed_from(snapshot)).unwrap_or_default();
            let active = snapshot.get("activeTurnId").and_then(Value::as_str).map(str::to_string);
            if let (Some(c), Some(replaced_id)) = (&cached, replaced)
                && changed.len() == 1
                && s_of(&changed[0], "id") == Some(replaced_id)
                && c.message_signatures.has(replaced_id)
                && removed.is_empty()
                && c.active_turn_id == active
            {
                let revision = self.store.persist_streaming_message(&json!({ "snapshot": snapshot, "messageId": replaced_id, "eventType": event_type, "detail": detail }))?;
                snapshot["revision"] = json!(revision);
            } else if cached.is_none() || !changed.is_empty() || !removed.is_empty() || cached.as_ref().is_some_and(|c| c.active_turn_id != active) || turn_end {
                let revision = self.store.persist_conversation_changes(&json!({
                    "agentId": snapshot.get("agentId").cloned().unwrap_or(Value::Null),
                    "threadId": thread,
                    "activeTurnId": snapshot.get("activeTurnId").cloned().unwrap_or(Value::Null),
                    "changedMessages": changed,
                    "removedMessageIds": removed,
                    "eventType": event_type,
                    "detail": detail,
                }))?;
                snapshot["revision"] = json!(revision);
            }
        }
        let publishes = self.publishes;
        let published = self.publish_inner(snapshot, Some(&signature))?;
        if self.publishes == publishes + 1 {
            self.retain_published(snapshot, published.as_deref());
        } else {
            self.retain_published(snapshot, None);
        }
        Ok(())
    }

    fn retain_published(&mut self, snapshot: &Value, signature: Option<&str>) {
        match s_of(snapshot, "threadId") {
            Some(thread) if self.cache.has_execution(thread) => self.cache.set_execution(thread, snapshot, signature),
            _ => self.cache.keep_agent(s_of(snapshot, "agentId").unwrap_or(""), snapshot, signature),
        }
    }

    fn cached_for(&self, snapshot: &Value, live: Option<&Target>) -> Option<Cached> {
        match live? {
            Target::Agent(id) => self.cache.agent_cached(id).cloned(),
            Target::Execution(id) => self.cache.execution_cached(id).cloned(),
        }
        .filter(|_| s_of(snapshot, "agentId").is_some())
    }

    fn changed_messages(&mut self, snapshot: &Value, thread: &str, cached: Option<&Cached>) -> Res<Vec<Value>> {
        let messages = messages_of(snapshot);
        let Some(cached) = cached else { return self.store.changed_conversation_messages(thread, messages) };
        let mut changed: Vec<usize> = vec![];
        let mut untracked: Vec<usize> = vec![];
        for (i, m) in messages.iter().enumerate() {
            match cached.message_signatures.get(s_of(m, "id").unwrap_or("")) {
                None => untracked.push(i),
                Some(sig) if *sig != message_signature(m) => changed.push(i),
                Some(_) => {}
            }
        }
        if untracked.is_empty() {
            return Ok(changed.into_iter().map(|i| messages[i].clone()).collect());
        }
        let candidates: Vec<Value> = untracked.iter().map(|&i| messages[i].clone()).collect();
        let from_store = self.store.changed_conversation_messages(thread, &candidates)?;
        let ids: HashSet<String> = from_store.iter().filter_map(|m| s_of(m, "id").map(str::to_string)).collect();
        let mut all: HashSet<usize> = changed.into_iter().collect();
        all.extend(untracked.into_iter().filter(|&i| ids.contains(s_of(&messages[i], "id").unwrap_or(""))));
        Ok(messages.iter().enumerate().filter(|(i, _)| all.contains(i)).map(|(_, m)| m.clone()).collect())
    }

    /// `publishConversation(snapshot, signature)`.
    pub fn publish_conversation(&mut self, snapshot: &mut Value, signature: Option<&str>) -> Res<()> {
        self.publish_inner(snapshot, signature).map(|_| ())
    }

    fn publish_inner(&mut self, snapshot: &mut Value, signature: Option<&str>) -> Res<Option<String>> {
        if s_of(snapshot, "threadId").is_some_and(|t| self.forgotten.contains(t)) {
            return Ok(None);
        }
        let dropped = self.drop_deleted_messages(snapshot)?;
        let signature = match signature {
            Some(signature) if !dropped => signature.to_string(),
            _ => content_signature(snapshot),
        };
        let key = s_of(snapshot, "threadId").or_else(|| s_of(snapshot, "agentId")).unwrap_or("").to_string();
        self.signatures.set(&key, signature.clone());
        self.publishes += 1;
        let sent = self.with_older_messages(snapshot).unwrap_or(None).unwrap_or_else(|| snapshot.clone());
        self.events.push(json!({ "type": "conversation", "snapshot": sent }));
        Ok(Some(signature))
    }

    /// The snapshot with its older stored messages, when it has fewer messages than the limit and is not the whole chat:
    /// a window takes a snapshot below the limit as the whole chat, and drops each message that is not in it. When they do
    /// not all fit, `hasOlder` says so.
    fn with_older_messages(&mut self, snapshot: &Value) -> Res<Option<Value>> {
        let messages = messages_of(snapshot);
        let limit = self.cache.limits.message_limit;
        let at = messages.iter().position(|m| !is_mailbox_message(m)).unwrap_or(0);
        let start = messages.get(at).and_then(|m| s_of(m, "id"));
        let (Some(agent), Some(thread), Some(start)) = (s_of(snapshot, "agentId"), s_of(snapshot, "threadId"), start) else { return Ok(None) };
        if messages.len() >= limit {
            return Ok(None);
        }
        let (all, cut) = match self.chat_starts.get(thread).filter(|(known, _)| known == start) {
            Some((_, None)) => return Ok(None),
            Some((_, Some(first))) => {
                let from = messages.iter().position(|m| s_of(m, "id") == Some(first)).unwrap_or(at);
                (messages[from..].to_vec(), true)
            }
            None => {
                let Some(stored) = self.store.messages_before(agent, thread, start, limit + at - messages.len())? else { return Ok(None) };
                let WithStored { messages, added, cut } = with_stored_before(snapshot, at, stored, &self.cache.limits);
                if added == 0 {
                    let first = messages.first().and_then(|m| s_of(m, "id")).unwrap_or(start).to_string();
                    self.chat_starts.set(thread, (start.to_string(), cut.then_some(first)));
                    if !cut {
                        return Ok(None);
                    }
                }
                (messages, cut)
            }
        };
        let mut sent = head_of(snapshot);
        sent["messages"] = Value::Array(all);
        if cut {
            sent["hasOlder"] = json!(true);
        }
        Ok(Some(sent))
    }

    /// `rememberConversationSignature(snapshot)`.
    pub fn remember_conversation_signature(&mut self, snapshot: &Value) {
        if s_of(snapshot, "threadId").is_some_and(|t| self.forgotten.contains(t)) {
            return;
        }
        let key = s_of(snapshot, "threadId").or_else(|| s_of(snapshot, "agentId")).unwrap_or("").to_string();
        self.signatures.set(&key, content_signature(snapshot));
    }

    fn drop_deleted_messages(&mut self, snapshot: &mut Value) -> Res<bool> {
        let Some(thread) = s_of(snapshot, "threadId").map(str::to_string) else { return Ok(false) };
        if !self.deleted_ids.has(&thread) {
            let ids: HashSet<String> = self.store.deleted_conversation_message_ids(&thread)?.into_iter().collect();
            self.deleted_ids.set(&thread, ids);
        }
        let deleted = self.deleted_ids.get(&thread).unwrap();
        if deleted.is_empty() {
            return Ok(false);
        }
        let before = messages_of(snapshot).len();
        let kept: Vec<Value> = messages_of(snapshot).iter().filter(|m| !s_of(m, "id").is_some_and(|id| deleted.contains(id))).cloned().collect();
        let changed = kept.len() != before;
        snapshot["messages"] = Value::Array(kept);
        Ok(changed)
    }

    // ---- forgetting ----

    pub fn forget_execution_thread(&mut self, thread_id: &str) {
        self.forgotten.insert(thread_id.to_string());
        self.task_threads.delete(thread_id);
        self.channel_threads.delete(thread_id);
        self.cache.remove_execution(thread_id);
        self.signatures.delete(thread_id);
        self.deleted_ids.delete(thread_id);
        self.chat_starts.delete(thread_id);
    }

    pub fn reuse_execution_thread(&mut self, thread_id: &str) {
        self.forgotten.remove(thread_id);
    }

    pub fn forget_deleted_history(&mut self, thread_id: &str) {
        self.deleted_ids.delete(thread_id);
    }

    pub fn reload_main_chat(&mut self, agent_id: &str, thread_id: &str) -> Res<()> {
        self.deleted_ids.delete(thread_id);
        self.chat_starts.delete(thread_id);
        self.cache.remove_agent(agent_id);
        let mut snapshot = self.ensure_snapshot(agent_id, Some(thread_id))?;
        self.publish_conversation(&mut snapshot, None)
    }

    /// `forgetDeletedMessage(agentId, threadId, messageId, revision)`: the snapshot without the message, when one is cached.
    pub fn forget_deleted_message(&mut self, agent_id: &str, thread_id: &str, message_id: &str, revision: i64) -> Res<Option<Value>> {
        let remove = |snapshot: &mut Value| {
            let kept: Vec<Value> = {
                let messages = messages_of(snapshot);
                match messages.iter().position(|m| s_of(m, "id") == Some(message_id)) {
                    Some(i) => messages.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, m)| m.clone()).collect(),
                    None => messages.to_vec(),
                }
            };
            snapshot["messages"] = Value::Array(kept);
            let current = snapshot.get("revision").and_then(Value::as_i64).unwrap_or(0);
            snapshot["revision"] = json!(current.max(revision));
        };
        if let Some(deleted) = self.deleted_ids.get_mut(thread_id) {
            deleted.insert(message_id.to_string());
        } else {
            let ids: HashSet<String> = self.store.deleted_conversation_message_ids(thread_id)?.into_iter().collect();
            self.deleted_ids.set(thread_id, ids);
        }
        if let Some(mut execution) = self.execution_snapshot(thread_id)? {
            remove(&mut execution);
            self.cache.put_execution(thread_id, &execution);
            return Ok(Some(self.loaded_execution_snapshot(thread_id).cloned().unwrap_or(execution)));
        }
        let Some(mut live) = self.cache.agent_snapshot(agent_id).cloned() else { return Ok(None) };
        if s_of(&live, "threadId") != Some(thread_id) {
            return Ok(None);
        }
        remove(&mut live);
        self.cache.put_agent(agent_id, &live);
        Ok(self.cache.agent_snapshot(agent_id).cloned())
    }

    pub fn clear_loaded_threads(&mut self) {
        self.registry.clear_loaded_threads();
    }

    /// `forgetAgent(agentId)`.
    pub fn forget_agent(&mut self, agent_id: &str) {
        for thread in self.cache.execution_ids() {
            if self.cache.execution_snapshot(&thread).and_then(|s| s_of(s, "agentId")) != Some(agent_id) {
                continue;
            }
            self.task_threads.delete(&thread);
            self.channel_threads.delete(&thread);
            self.cache.remove_execution(&thread);
            self.signatures.delete(&thread);
            self.deleted_ids.delete(&thread);
            self.chat_starts.delete(&thread);
        }
        let thread = match self.cache.agent_snapshot(agent_id) {
            Some(s) => s_of(s, "threadId"),
            None => self.cache.evicted_thread(agent_id),
        }
        .map(str::to_string);
        if let Some(thread) = thread {
            self.signatures.delete(&thread);
            self.deleted_ids.delete(&thread);
            self.chat_starts.delete(&thread);
        }
        self.cache.remove_agent(agent_id);
        self.registry.forget_agent_routine_sessions(agent_id);
        self.cache.clear_evicted(agent_id);
        self.signatures.delete(agent_id);
    }

    // ---- transactions ----

    fn require_known_agent(&mut self, agent_id: &str) -> Res<AgentThreadInfo> {
        self.store.agent(agent_id).ok_or_else(|| format!("Unknown agent: {agent_id}"))
    }

    /// Opens `withConversationTransaction` (`side_thread` `None`) or `withThreadTransaction`.
    pub fn begin_transaction(&mut self, agent_id: &str, side_thread: Option<&str>) -> Res<Transaction> {
        let (previous_agent, previous_snapshot) = if side_thread.is_none() {
            let agent = self.require_known_agent(agent_id)?;
            (Some(agent), self.snapshot(agent_id)?)
        } else {
            (None, None)
        };
        let side_current = match side_thread {
            Some(t) => Some(self.ensure_snapshot(agent_id, Some(t))?),
            None => None,
        };
        let nested = self.store.in_transaction();
        let owned = nested && self.scope.is_some();
        let (rollback_mark, commit_mark) = self.scope.as_ref().map_or((0, 0), |sc| (sc.rollback.len(), sc.commit.len()));
        self.store.begin_transaction(nested)?;
        if !nested {
            self.scope = Some(Scope::default());
        }
        let opened = (|| -> Res<Transaction> {
            match side_thread {
                None => {
                    let thread_id = self.store.ensure_thread_id_now(agent_id)?;
                    let mut next = self.ensure_snapshot(agent_id, Some(&thread_id))?;
                    next["threadId"] = json!(thread_id);
                    Ok(Transaction { thread_id, snapshot: next })
                }
                Some(t) => Ok(Transaction { thread_id: t.to_string(), snapshot: side_current.clone().unwrap_or(Value::Null) }),
            }
        })();
        match opened {
            Ok(tx) => {
                self.pending.push(Pending { agent_id: agent_id.to_string(), side_thread: side_thread.map(str::to_string), nested, owned, rollback_mark, commit_mark, previous_agent, previous_snapshot });
                Ok(tx)
            }
            Err(e) => {
                self.pending.push(Pending { agent_id: agent_id.to_string(), side_thread: side_thread.map(str::to_string), nested, owned, rollback_mark, commit_mark, previous_agent, previous_snapshot });
                self.fail(None);
                Err(e)
            }
        }
    }

    fn run_effect(&mut self, effect: Effect) -> Res<()> {
        match effect {
            Effect::Publish { agent_id, side, mut snapshot } => {
                if side {
                    self.set_snapshot(&agent_id, &snapshot);
                } else {
                    self.cache.put_agent(&agent_id, &snapshot);
                }
                let signature = content_signature(&snapshot);
                let before = messages_of(&snapshot).len();
                let published = self.publish_inner(&mut snapshot, Some(&signature)).map(|_| ());
                // the TS publishes the very object the cache keeps, so messages dropped while publishing leave the cache too
                if messages_of(&snapshot).len() != before {
                    let thread = s_of(&snapshot, "threadId").map(str::to_string);
                    let cached = match thread.as_deref().filter(|t| self.cache.has_execution(t)) {
                        Some(t) => self.cache.execution_snapshot_mut(t),
                        None => self.cache.agent_snapshot_mut(&agent_id),
                    };
                    if let Some(cached) = cached.filter(|c| messages_of(c).len() == before) {
                        *cached = snapshot;
                    }
                }
                published
            }
            Effect::Restore { agent_id, previous_agent, previous_snapshot } => {
                if let Some(prev) = &previous_agent
                    && prev.thread_id.is_none()
                {
                    self.store.restore_thread_identity(&agent_id, None, &prev.updated_at)?;
                }
                match &previous_snapshot {
                    Some(prev) => self.cache.put_agent(&agent_id, prev),
                    None => self.cache.remove_agent(&agent_id),
                }
                Ok(())
            }
        }
    }

    /// The failure path: undo this transaction's queued effects, roll the database back when it is the outermost, then
    /// restore the earlier state.
    fn fail(&mut self, _tx: Option<Transaction>) {
        let Some(p) = self.pending.pop() else { return };
        self.store.rollback_transaction(p.nested);
        let mut scope = self.scope.take();
        if let Some(sc) = scope.as_mut() {
            sc.commit.truncate(p.commit_mark);
        }
        let restores: Vec<Effect> = scope.as_mut().map(|sc| sc.rollback.drain(p.rollback_mark.min(sc.rollback.len())..).rev().collect()).unwrap_or_default();
        if p.nested {
            self.scope = scope;
        }
        for e in restores {
            let _ = self.run_effect(e);
        }
        if p.side_thread.is_none() {
            let _ = self.run_effect(Effect::Restore { agent_id: p.agent_id, previous_agent: p.previous_agent, previous_snapshot: p.previous_snapshot });
        }
    }

    pub fn roll_back_open_transactions(&mut self) {
        while !self.pending.is_empty() {
            self.fail(None);
        }
    }

    /// Ends the innermost open transaction: `ok` commits (the snapshot is stored and published, at once for the outermost
    /// or a nested one without an owner, queued on the outer transaction otherwise); not `ok` rolls back.
    pub fn end_transaction(&mut self, tx: Transaction, ok: bool) -> Res<()> {
        if !ok {
            if self.pending.is_empty() {
                return Err("no open transaction".into());
            }
            self.fail(Some(tx));
            return Ok(());
        }
        let Some(p) = self.pending.pop() else { return Err("no open transaction".into()) };
        let side = p.side_thread.is_some();
        let publish = Effect::Publish { agent_id: p.agent_id.clone(), side, snapshot: tx.snapshot };
        let restore = (!side).then(|| Effect::Restore { agent_id: p.agent_id.clone(), previous_agent: p.previous_agent.clone(), previous_snapshot: p.previous_snapshot.clone() });
        if p.nested {
            self.store.commit_transaction(true)?;
        }
        if p.owned {
            let sc = self.scope.as_mut().expect("owned scope");
            if let Some(r) = restore {
                sc.rollback.push(r);
            }
            sc.commit.push(publish);
            return Ok(());
        }
        if p.nested {
            return self.run_effect(publish);
        }
        self.store.commit_transaction(false)?;
        let scope = self.scope.take().unwrap_or_default();
        let mut failures: Vec<String> = Vec::new();
        for effect in scope.commit.into_iter().chain(std::iter::once(publish)) {
            if let Err(e) = self.run_effect(effect) {
                failures.push(e);
            }
        }
        match failures.len() {
            0 => Ok(()),
            1 => Err(failures.remove(0)),
            _ => Err(format!("Commit effects failed: {}", failures.join("; "))),
        }
    }
}
