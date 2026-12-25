//! The chat snapshot cache of `ConversationRuntime` (`src/backend/agent/conversation-runtime.ts`), owned by Rust.
//! A snapshot is JSON `{agentId, threadId, activeTurnId, revision, messages}`. Each cached snapshot is bounded (the last 100
//! completed messages plus the mailbox messages the TS keeps, then the oldest messages are dropped until it fits the
//! per-snapshot byte limit); the total of all cached snapshots is limited too and the least recently used entry that is
//! not in use is dropped first. Differences from the TS, by design: no `WeakRef` (an evicted snapshot is gone, the caller
//! reloads it from storage) and the limits are parameters ([`Limits`]); `TS_LIMITS` are the TS numbers, `DEFAULT_LIMITS` what
//! the Rust runtime uses. Sizes are the UTF-8 length of the JSON text, like the TS. Replayed against the real TS
//! (`tests/snapshot_cache.rs`) for the bounding; the eviction rules have their own tests.

use crate::js_text::utf16_len;
use crate::thread_registry::OrderedMap;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

/// Byte and message limits of the cache.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// One snapshot (`CONVERSATION_CACHE_BYTES_LIMIT`).
    pub snapshot_bytes: usize,
    /// All cached snapshots together (`CONVERSATION_CACHE_TOTAL_BYTES_LIMIT`).
    pub total_bytes: usize,
    /// `CONVERSATION_SNAPSHOT_MESSAGE_LIMIT`.
    pub message_limit: usize,
    /// `MAILBOX_CONVERSATION_MESSAGE_LIMIT`.
    pub mailbox_limit: usize,
}

/// The numbers of the TypeScript (8 MiB per snapshot, 64 MiB in total).
pub const TS_LIMITS: Limits = Limits { snapshot_bytes: 8 * 1024 * 1024, total_bytes: 64 * 1024 * 1024, message_limit: 100, mailbox_limit: 100 };

/// What the Rust runtime uses: half the per-snapshot limit and half the total, because a Rust `Value` tree and the copies made
/// for events and transactions take several times the JSON size, and the app shares an 8 GB Mac with a browser and the
/// providers. The message limits are part of the protocol and stay.
pub const DEFAULT_LIMITS: Limits = Limits { snapshot_bytes: 4 * 1024 * 1024, total_bytes: 32 * 1024 * 1024, message_limit: 100, mailbox_limit: 100 };

fn text_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

pub fn messages_of(snapshot: &Value) -> &[Value] {
    snapshot.get("messages").and_then(Value::as_array).map_or(&[][..], Vec::as_slice)
}

pub fn active_turn_id(snapshot: &Value) -> Option<&str> {
    text_of(snapshot, "activeTurnId")
}

pub fn is_active_message(message: &Value, active_turn: Option<&str>) -> bool {
    active_turn.is_some() && (text_of(message, "turnId") == active_turn || text_of(message, "status") == Some("streaming"))
}

fn is_active_status(status: Option<&str>) -> bool {
    matches!(status, Some("queued" | "starting" | "running"))
}

pub fn has_active_delivery(message: &Value) -> bool {
    if let Some(delivery) = message.get("delivery").filter(|d| !d.is_null()) {
        return is_active_status(text_of(delivery, "status"));
    }
    message.get("exchange").is_some_and(|e| {
        text_of(e, "direction") == Some("outgoing") && e.get("deliveries").and_then(Value::as_array).is_some_and(|d| d.iter().any(|x| is_active_status(text_of(x, "status"))))
    })
}

pub fn is_mailbox_message(message: &Value) -> bool {
    message.get("delivery").is_some() || message.get("exchange").is_some()
}

fn created_at(message: &Value) -> &str {
    text_of(message, "createdAt").unwrap_or("")
}

/// `JSON.stringify(message)`.
fn json_text(message: &Value) -> String {
    serde_json::to_string(message).unwrap_or_default()
}

fn message_bytes(message: &Value) -> usize {
    json_text(message).len() + 1
}

/// `digests.snapshotBytes(snapshot, messages)`.
fn snapshot_bytes(snapshot: &Value, messages: &[&Value]) -> usize {
    let mut head = snapshot.clone();
    head["messages"] = json!([]);
    let mut size = json_text(&head).len();
    for m in messages {
        size += message_bytes(m);
    }
    if messages.is_empty() { size } else { size - 1 }
}

/// `withoutQueuePositions`: delivery positions are not part of what is stored.
pub fn without_queue_positions(message: &Value) -> Value {
    let (delivery, exchange) = (message.get("delivery"), message.get("exchange"));
    if delivery.is_none() && exchange.is_none() {
        return message.clone();
    }
    let mut out = message.clone();
    if let Some(d) = delivery.filter(|d| d.is_object() || d.as_bool() == Some(true)) {
        let mut d = d.clone();
        d["position"] = Value::Null;
        out["delivery"] = d;
    }
    if let Some(e) = exchange.filter(|e| e.is_object()) {
        let mut e = e.clone();
        if let Some(list) = e.get("deliveries").and_then(Value::as_array) {
            let fixed: Vec<Value> = list
                .iter()
                .map(|item| {
                    let mut item = item.clone();
                    item["position"] = Value::Null;
                    item
                })
                .collect();
            e["deliveries"] = Value::Array(fixed);
        }
        out["exchange"] = e;
    }
    out
}

fn sha(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// `digests.signature(message)`: what the store would hold for the message. The order of the keys does not count: a
/// message that was read from the store and its copy from the mailbox can differ only there, and TS compares them by
/// value (`changedConversationMessages`).
pub fn message_signature(message: &Value) -> String {
    let mut text = String::new();
    write_in_key_order(&without_queue_positions(message), &mut text);
    sha(&text)
}

fn write_in_key_order(value: &Value, out: &mut String) {
    match value {
        Value::Object(fields) => {
            let mut fields: Vec<(&String, &Value)> = fields.iter().collect();
            fields.sort_unstable_by_key(|(key, _)| *key);
            out.push('{');
            for (key, value) in fields {
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write_in_key_order(value, out);
                out.push(',');
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for item in items {
                write_in_key_order(item, out);
                out.push(',');
            }
            out.push(']');
        }
        other => out.push_str(&json_text(other)),
    }
}

/// `conversationContentSignature(snapshot)` (hex here, base64 in the TS; only equality matters).
pub fn content_signature(snapshot: &Value) -> String {
    let mut hash = Sha256::new();
    let field = |k: &str| json_text(snapshot.get(k).unwrap_or(&Value::Null));
    hash.update(format!("{{\"agentId\":{},\"threadId\":{},\"activeTurnId\":{},\"messages\":[", field("agentId"), field("threadId"), field("activeTurnId")));
    for (i, m) in messages_of(snapshot).iter().enumerate() {
        if i > 0 {
            hash.update(",");
        }
        hash.update(json_text(m));
    }
    hash.update("]}");
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// `textSize(snapshot)`.
pub fn text_size(snapshot: &Value) -> usize {
    messages_of(snapshot).len() + messages_of(snapshot).iter().map(|m| text_of(m, "text").map_or(0, utf16_len)).sum::<usize>()
}

/// `withMailboxMessages(completed, recent, active)` on indices into `messages`.
fn with_mailbox_messages(messages: &[Value], completed: &[usize], recent: &[usize], active: &[usize], mailbox_limit: usize) -> Vec<usize> {
    let older = &completed[..completed.len() - recent.len()];
    if older.is_empty() {
        return recent.to_vec();
    }
    let queued: Vec<usize> = older.iter().copied().filter(|&i| has_active_delivery(&messages[i])).collect();
    let oldest = recent.iter().chain(active).chain(queued.iter()).map(|&i| created_at(&messages[i])).min();
    let Some(from) = oldest else { return recent.to_vec() };
    let in_use = recent.iter().chain(active).filter(|&&i| is_mailbox_message(&messages[i]) && !has_active_delivery(&messages[i])).count() as i64;
    let mut completed_left = mailbox_limit as i64 - in_use;
    let mut sent: Vec<usize> = older.iter().copied().filter(|i| !queued.contains(i) && is_mailbox_message(&messages[*i]) && created_at(&messages[*i]) >= from).collect();
    sent.sort_by(|&a, &b| created_at(&messages[b]).cmp(created_at(&messages[a])));
    let mut kept: HashSet<usize> = queued.iter().copied().collect();
    for i in sent {
        if completed_left <= 0 {
            break;
        }
        kept.insert(i);
        completed_left -= 1;
    }
    older.iter().copied().filter(|i| kept.contains(i)).chain(recent.iter().copied()).collect()
}

/// `oldestMessagesToRemove(messages, active, excessBytes)`: indices (into `messages`, which are the completed ones) to drop.
fn oldest_messages_to_remove(all: &[Value], completed: &[usize], active: &[usize], excess: usize, mailbox_limit: usize) -> HashSet<usize> {
    let mut removed: HashSet<usize> = HashSet::new();
    for count in 1..=completed.len() {
        let kept: HashSet<usize> = with_mailbox_messages(all, completed, &completed[count..], active, mailbox_limit).into_iter().collect();
        removed = completed[..count].iter().copied().filter(|i| !kept.contains(i)).collect();
        let bytes: usize = removed.iter().map(|&i| message_bytes(&all[i])).sum();
        if bytes >= excess {
            break;
        }
    }
    removed
}

/// What the cache knows about one cached snapshot.
#[derive(Debug, Clone)]
pub struct Cached {
    pub bytes: usize,
    pub used_at: u64,
    pub signature: String,
    pub text_size: usize,
    pub active_turn_id: Option<String>,
    pub message_signatures: OrderedMap<String>,
    pub omitted_ids: HashSet<String>,
    /// The snapshot was kept with changes that nobody saved yet ([`SnapshotCache::put_agent`]).
    pub unsaved: bool,
}

impl Cached {
    /// The saved messages that `snapshot` no longer has.
    pub fn removed_from(&self, snapshot: &Value) -> Vec<String> {
        let current: HashSet<&str> = messages_of(snapshot).iter().filter_map(|m| text_of(m, "id")).collect();
        self.message_signatures.iter().map(|(id, _)| id).filter(|id| !current.contains(id) && !self.omitted_ids.contains(*id)).map(str::to_string).collect()
    }

    /// What the store does not have yet of `snapshot`: `None` when it has all, else the messages that must leave it
    /// (`deleted`: the store itself deleted this message).
    pub fn unsaved_in(&self, snapshot: &Value, deleted: impl Fn(&str) -> bool) -> Option<Vec<String>> {
        let removed: Vec<String> = self.removed_from(snapshot).into_iter().filter(|id| !deleted(id)).collect();
        let changed = !removed.is_empty()
            || self.active_turn_id.as_deref() != active_turn_id(snapshot)
            || messages_of(snapshot).iter().any(|m| self.message_signatures.get(text_of(m, "id").unwrap_or("")) != Some(&message_signature(m)));
        changed.then_some(removed)
    }
}

#[derive(Debug, Clone)]
pub struct Bounded {
    pub snapshot: Value,
    pub cached: Cached,
}

/// `boundedConversationSnapshot(snapshot, digests, signature)`.
pub fn bounded_conversation_snapshot(snapshot: &Value, limits: &Limits, now: u64, signature: Option<&str>) -> Bounded {
    let messages = messages_of(snapshot);
    let turn = active_turn_id(snapshot);
    let active: Vec<usize> = if turn.is_some() { (0..messages.len()).filter(|&i| is_active_message(&messages[i], turn)).collect() } else { vec![] };
    let completed_all: Vec<usize> = (0..messages.len()).filter(|i| !active.contains(i)).collect();
    let recent_from = completed_all.len().saturating_sub(limits.message_limit);
    let mut completed = with_mailbox_messages(messages, &completed_all, &completed_all[recent_from..], &active, limits.mailbox_limit);
    let refs = |idx: &[usize]| idx.iter().map(|&i| &messages[i]).collect::<Vec<_>>();
    let mut completed_bytes = snapshot_bytes(snapshot, &refs(&completed));
    if completed_bytes > limits.snapshot_bytes {
        let removed = oldest_messages_to_remove(messages, &completed, &active, completed_bytes - limits.snapshot_bytes, limits.mailbox_limit);
        completed.retain(|i| !removed.contains(i));
        completed_bytes = snapshot_bytes(snapshot, &refs(&completed));
    }
    let retained_all = completed.len() == completed_all.len() && completed.len() + active.len() == messages.len();
    let retained: HashSet<usize> = completed.iter().chain(active.iter()).copied().collect();
    let kept: Vec<Value> = if retained_all { messages.to_vec() } else { (0..messages.len()).filter(|i| retained.contains(i)).map(|i| messages[i].clone()).collect() };
    let mut bounded = snapshot.clone();
    bounded["messages"] = Value::Array(kept);
    let kept_ids: HashSet<&str> = messages_of(&bounded).iter().filter_map(|m| text_of(m, "id")).collect();
    let mut message_signatures = OrderedMap::default();
    for m in messages_of(&bounded) {
        message_signatures.set(text_of(m, "id").unwrap_or(""), message_signature(m));
    }
    let omitted_ids = messages.iter().filter_map(|m| text_of(m, "id")).filter(|id| !kept_ids.contains(id)).map(str::to_string).collect();
    let signature = match signature {
        Some(s) if retained_all => s.to_string(),
        _ => content_signature(&bounded),
    };
    let cached = Cached {
        bytes: completed_bytes,
        used_at: now,
        signature,
        text_size: text_size(&bounded),
        active_turn_id: turn.map(str::to_string),
        message_signatures,
        omitted_ids,
        unsaved: false,
    };
    Bounded { snapshot: bounded, cached }
}

/// The messages of a snapshot with the stored ones before them ([`with_stored_before`]).
pub struct WithStored {
    pub messages: Vec<Value>,
    /// The messages that the snapshot did not have.
    pub added: usize,
    /// Older messages did not fit into the byte limit.
    pub cut: bool,
}

/// The messages of `snapshot` with `stored`, the ones that the store has before its message `at`. When they do not all fit
/// into the byte limit, the messages have no gap: the old messages that still wait, which the cache keeps before a gap,
/// stay away.
pub fn with_stored_before(snapshot: &Value, at: usize, stored: Vec<Value>, limits: &Limits) -> WithStored {
    let (waiting, rest) = messages_of(snapshot).split_at(at);
    let newer: HashSet<&str> = rest.iter().filter_map(|m| text_of(m, "id")).collect();
    let mut live: HashMap<&str, &Value> = waiting.iter().filter_map(|m| Some((text_of(m, "id")?, m))).collect();
    let mut room = limits.snapshot_bytes.saturating_sub(json_text(snapshot).len());
    let (mut messages, mut added, mut cut) = (Vec::new(), 0, false);
    for message in stored.into_iter().rev() {
        let id = text_of(&message, "id").unwrap_or("");
        if newer.contains(id) {
            continue;
        }
        if let Some(own) = live.remove(id) {
            messages.push(own.clone());
            continue;
        }
        let size = message_bytes(&message);
        if size > room {
            cut = true;
            break;
        }
        room -= size;
        added += 1;
        messages.push(message);
    }
    if !cut {
        messages.extend(waiting.iter().rev().filter(|m| text_of(m, "id").is_some_and(|id| live.contains_key(id))).cloned());
    }
    messages.reverse();
    messages.extend_from_slice(rest);
    WithStored { messages, added, cut }
}

/// `next` takes the place of the snapshot `live`, but nobody saved all of it: what `live` had not saved yet stays
/// unsaved, so the next emit saves it. An engine changes a chat in one step and saves it in a later one, and another
/// part of the app may store the chat between the two.
fn carry_unsaved(live: &Value, saved: &Cached, next: &mut Bounded) {
    let Bounded { snapshot, cached } = next;
    let live_message = |id: &str| messages_of(live).iter().find(|m| text_of(m, "id") == Some(id));
    let mut kept: HashSet<&str> = HashSet::new();
    for message in messages_of(snapshot) {
        let Some(id) = text_of(message, "id") else { continue };
        kept.insert(id);
        let before = saved.message_signatures.get(id);
        if before == cached.message_signatures.get(id) || live_message(id) != Some(message) {
            continue;
        }
        match before {
            Some(signature) => cached.message_signatures.set(id, signature.clone()),
            None => cached.message_signatures.delete(id),
        }
        cached.unsaved = true;
    }
    for (id, signature) in saved.message_signatures.iter() {
        if live_message(id).is_none() && !kept.contains(id) && !saved.omitted_ids.contains(id) && !cached.omitted_ids.contains(id) {
            cached.message_signatures.set(id, signature.clone());
            cached.unsaved = true;
        }
    }
    let turn = active_turn_id(live);
    if saved.active_turn_id.as_deref() != turn && cached.active_turn_id.as_deref() == turn {
        cached.active_turn_id = saved.active_turn_id.clone();
        cached.unsaved = true;
    }
}

/// `completedCacheBytes(snapshot)`.
fn completed_cache_bytes(snapshot: &Value) -> usize {
    let turn = active_turn_id(snapshot);
    let completed: Vec<&Value> = messages_of(snapshot).iter().filter(|m| !is_active_message(m, turn)).collect();
    snapshot_bytes(snapshot, &completed)
}

#[derive(Debug, Clone)]
struct AgentEntry {
    snapshot: Value,
    cached: Cached,
}

#[derive(Debug, Clone)]
struct ExecEntry {
    snapshot: Value,
    cached: Option<Cached>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Agent,
    Execution,
}

/// The cached snapshots of all agents (by agent id) and execution threads (by thread id) with exact size accounting.
#[derive(Debug, Clone)]
pub struct SnapshotCache {
    pub limits: Limits,
    /// The clock the entries are stamped with (`Date.now()` in the TS); the caller sets it before each call.
    pub now: u64,
    agents: OrderedMap<AgentEntry>,
    execution: OrderedMap<ExecEntry>,
    /// Agents whose snapshot was evicted, with the thread it was for (the TS keeps a `WeakRef`; Rust keeps nothing).
    evicted: OrderedMap<String>,
    /// `#snapshotUsedAt`: when an agent snapshot was last read or kept (separate from the LRU stamp of the entry).
    used_at: OrderedMap<u64>,
    total: usize,
}

impl SnapshotCache {
    pub fn new(limits: Limits) -> Self {
        SnapshotCache { limits, now: 0, agents: OrderedMap::default(), execution: OrderedMap::default(), evicted: OrderedMap::default(), used_at: OrderedMap::default(), total: 0 }
    }

    /// The sum of `bytes` of every cached snapshot (what `#cachedSnapshotBytes` is in the TS).
    pub fn total_bytes(&self) -> usize {
        self.total
    }

    /// The sum recomputed from the entries; equals [`Self::total_bytes`] when the accounting is exact.
    pub fn recomputed_bytes(&self) -> usize {
        self.agents.iter().map(|(_, e)| e.cached.bytes).sum::<usize>() + self.execution.iter().filter_map(|(_, e)| e.cached.as_ref().map(|c| c.bytes)).sum::<usize>()
    }

    pub fn agent_snapshot(&self, agent_id: &str) -> Option<&Value> {
        self.agents.get(agent_id).map(|e| &e.snapshot)
    }

    pub fn agent_cached(&self, agent_id: &str) -> Option<&Cached> {
        self.agents.get(agent_id).map(|e| &e.cached)
    }

    pub fn agent_ids(&self) -> Vec<String> {
        self.agents.iter().map(|(k, _)| k.to_string()).collect()
    }

    pub fn execution_snapshot(&self, thread_id: &str) -> Option<&Value> {
        self.execution.get(thread_id).map(|e| &e.snapshot)
    }

    pub fn execution_cached(&self, thread_id: &str) -> Option<&Cached> {
        self.execution.get(thread_id).and_then(|e| e.cached.as_ref())
    }

    pub fn execution_ids(&self) -> Vec<String> {
        self.execution.iter().map(|(k, _)| k.to_string()).collect()
    }

    /// The live snapshots of the agents, then those of the execution threads, each with its agent.
    pub fn snapshots(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.agents.iter().map(|(id, e)| (id, &e.snapshot)).chain(self.execution_snapshots().map(|s| (text_of(s, "agentId").unwrap_or(""), s)))
    }

    pub fn execution_snapshots(&self) -> impl Iterator<Item = &Value> {
        self.execution.iter().map(|(_, e)| &e.snapshot)
    }

    pub fn clear_evicted(&mut self, agent_id: &str) {
        self.evicted.delete(agent_id);
    }

    pub fn execution_has_cache(&self, thread_id: &str) -> bool {
        self.execution.get(thread_id).is_some_and(|e| e.cached.is_some())
    }

    pub fn has_execution(&self, thread_id: &str) -> bool {
        self.execution.has(thread_id)
    }

    pub fn evicted_thread(&self, agent_id: &str) -> Option<&str> {
        self.evicted.get(agent_id).map(String::as_str)
    }

    /// `snapshot()` on a live snapshot: both stamps move.
    pub fn touch_agent(&mut self, agent_id: &str) {
        let now = self.now;
        if self.agents.has(agent_id) {
            self.used_at.set(agent_id, now);
        }
        self.remember_read(agent_id);
    }

    /// `#rememberRead`: the LRU stamp moves, then the cache is trimmed.
    pub fn remember_read(&mut self, agent_id: &str) {
        let now = self.now;
        if let Some(e) = self.agents.get_mut(agent_id) {
            e.cached.used_at = now;
        }
        self.evict();
    }

    /// The live value of an agent for an edit in place, which does not touch the accounting.
    pub fn agent_snapshot_mut(&mut self, agent_id: &str) -> Option<&mut Value> {
        self.agents.get_mut(agent_id).map(|e| &mut e.snapshot)
    }

    pub fn execution_snapshot_mut(&mut self, thread_id: &str) -> Option<&mut Value> {
        self.execution.get_mut(thread_id).map(|e| &mut e.snapshot)
    }

    /// `#keepSnapshot`: stores the bounded snapshot for the agent, then evicts what is over the total limit. The store
    /// has all of the snapshot; [`Self::put_agent`] is for one that it may not have.
    pub fn keep_agent(&mut self, agent_id: &str, snapshot: &Value, signature: Option<&str>) {
        let b = bounded_conversation_snapshot(snapshot, &self.limits, self.now, signature);
        self.place_agent(agent_id, b);
    }

    /// `#keepSnapshot` for a snapshot that was made from the live one: what was not saved before stays unsaved.
    pub fn put_agent(&mut self, agent_id: &str, snapshot: &Value) {
        let mut b = bounded_conversation_snapshot(snapshot, &self.limits, self.now, None);
        if let Some(live) = self.agents.get(agent_id) {
            carry_unsaved(&live.snapshot, &live.cached, &mut b);
        }
        self.place_agent(agent_id, b);
    }

    fn place_agent(&mut self, agent_id: &str, b: Bounded) {
        self.evicted.delete(agent_id);
        self.drop_agent_cache(agent_id);
        self.total += b.cached.bytes;
        self.agents.set(agent_id, AgentEntry { snapshot: b.snapshot, cached: b.cached });
        self.evict();
        let now = self.now;
        self.used_at.set(agent_id, now);
    }

    /// `#setExecutionSnapshot` (the store has all of the snapshot, as in [`Self::keep_agent`]).
    pub fn set_execution(&mut self, thread_id: &str, snapshot: &Value, signature: Option<&str>) {
        let b = bounded_conversation_snapshot(snapshot, &self.limits, self.now, signature);
        self.place_execution(thread_id, b);
    }

    /// `#setExecutionSnapshot` for a snapshot that was made from the live one, as [`Self::put_agent`].
    pub fn put_execution(&mut self, thread_id: &str, snapshot: &Value) {
        let mut b = bounded_conversation_snapshot(snapshot, &self.limits, self.now, None);
        if let Some(live) = self.execution.get(thread_id)
            && let Some(saved) = &live.cached
        {
            carry_unsaved(&live.snapshot, saved, &mut b);
        }
        self.place_execution(thread_id, b);
    }

    fn place_execution(&mut self, thread_id: &str, b: Bounded) {
        self.drop_execution_cache(thread_id);
        self.total += b.cached.bytes;
        self.execution.set(thread_id, ExecEntry { snapshot: b.snapshot, cached: Some(b.cached) });
        self.evict();
    }

    fn drop_agent_cache(&mut self, agent_id: &str) {
        if let Some(e) = self.agents.get(agent_id) {
            self.total -= e.cached.bytes;
        }
        self.agents.delete(agent_id);
    }

    fn drop_execution_cache(&mut self, thread_id: &str) {
        if let Some(e) = self.execution.get_mut(thread_id)
            && let Some(c) = e.cached.take()
        {
            self.total -= c.bytes;
        }
    }

    /// Removes an agent entry (what `forgetAgent` and `evictIdleSnapshots` do to `#snapshots`).
    pub fn remove_agent(&mut self, agent_id: &str) {
        self.drop_agent_cache(agent_id);
        self.used_at.delete(agent_id);
    }

    /// Removes an execution thread completely (`forgetExecutionThread`).
    pub fn remove_execution(&mut self, thread_id: &str) {
        self.drop_execution_cache(thread_id);
        self.execution.delete(thread_id);
    }

    fn is_committed(cached: &Cached, snapshot: &Value) -> bool {
        !cached.unsaved && cached.text_size == text_size(snapshot) && cached.signature == content_signature(snapshot)
    }

    /// `#trimCompletedCache`: drops the oldest completed messages until the total fits; false when nothing can go.
    fn trim_completed(&mut self, kind: Kind, id: &str) -> bool {
        let excess = self.total.saturating_sub(self.limits.total_bytes);
        let mailbox_limit = self.limits.mailbox_limit;
        let (snapshot, cached) = match kind {
            Kind::Agent => self.agents.get_mut(id).map(|e| (&mut e.snapshot, &mut e.cached)),
            Kind::Execution => self.execution.get_mut(id).and_then(|e| e.cached.as_mut().map(|c| (&mut e.snapshot, c))),
        }
        .expect("entry exists");
        let turn = active_turn_id(snapshot).map(str::to_string);
        let all = messages_of(snapshot).to_vec();
        let completed: Vec<usize> = (0..all.len()).filter(|&i| !is_active_message(&all[i], turn.as_deref())).collect();
        let active: Vec<usize> = (0..all.len()).filter(|&i| is_active_message(&all[i], turn.as_deref())).collect();
        let removed = oldest_messages_to_remove(&all, &completed, &active, excess, mailbox_limit);
        if removed.is_empty() {
            return false;
        }
        let mut kept = Vec::new();
        for (i, m) in all.iter().enumerate() {
            if removed.contains(&i) {
                let id = text_of(m, "id").unwrap_or("").to_string();
                cached.message_signatures.delete(&id);
                cached.omitted_ids.insert(id);
            } else {
                kept.push(m.clone());
            }
        }
        snapshot["messages"] = Value::Array(kept);
        let previous = cached.bytes;
        cached.bytes = completed_cache_bytes(snapshot);
        cached.signature = content_signature(snapshot);
        cached.text_size = text_size(snapshot);
        cached.active_turn_id = turn;
        let new_bytes = cached.bytes;
        self.total = self.total + new_bytes - previous;
        true
    }

    /// `#evictCachedSnapshots`: while the total is over the limit, the least recently used entry that is not in use goes.
    pub fn evict(&mut self) {
        let mut untrimmable: Vec<(Kind, String)> = vec![];
        let mut by_age: Option<Vec<(Kind, String)>> = None;
        while self.total > self.limits.total_bytes {
            if by_age.is_none() {
                let mut list: Vec<(Kind, String, u64)> = self.agents.iter().map(|(id, e)| (Kind::Agent, id.to_string(), e.cached.used_at)).collect();
                list.extend(self.execution.iter().filter_map(|(id, e)| e.cached.as_ref().map(|c| (Kind::Execution, id.to_string(), c.used_at))));
                list.sort_by_key(|(_, _, used)| *used);
                by_age = Some(list.into_iter().map(|(k, id, _)| (k, id)).collect());
            }
            let candidate = by_age.as_ref().unwrap().iter().find(|(kind, id)| {
                if untrimmable.iter().any(|(k, i)| k == kind && i == id) {
                    return false;
                }
                let (snapshot, cached) = match kind {
                    Kind::Agent => match self.agents.get(id) {
                        Some(e) => (&e.snapshot, &e.cached),
                        None => return false,
                    },
                    Kind::Execution => match self.execution.get(id).and_then(|e| e.cached.as_ref().map(|c| (&e.snapshot, c))) {
                        Some(x) => x,
                        None => return false,
                    },
                };
                let turn = active_turn_id(snapshot);
                let messages = messages_of(snapshot);
                if messages.iter().all(|m| is_active_message(m, turn)) {
                    return false;
                }
                if turn.is_none() && messages.iter().any(has_active_delivery) {
                    return false;
                }
                Self::is_committed(cached, snapshot)
            });
            let Some((kind, id)) = candidate.cloned() else { return };
            let turn_active = match kind {
                Kind::Agent => self.agents.get(&id).and_then(|e| active_turn_id(&e.snapshot)).is_some(),
                Kind::Execution => self.execution.get(&id).and_then(|e| active_turn_id(&e.snapshot)).is_some(),
            };
            match kind {
                Kind::Agent => {
                    if turn_active {
                        if !self.trim_completed(kind, &id) {
                            untrimmable.push((kind, id));
                        }
                    } else {
                        if let Some(thread) = self.agents.get(&id).and_then(|e| text_of(&e.snapshot, "threadId")).map(str::to_string) {
                            self.evicted.set(&id, thread);
                        }
                        self.drop_agent_cache(&id);
                        self.used_at.delete(&id);
                    }
                }
                Kind::Execution => {
                    if turn_active {
                        if !self.trim_completed(kind, &id) {
                            untrimmable.push((kind, id));
                        }
                    } else {
                        if let Some(e) = self.execution.get_mut(&id) {
                            e.snapshot["messages"] = json!([]);
                        }
                        self.drop_execution_cache(&id);
                    }
                }
            }
        }
    }

    /// `evictIdleSnapshots(now)`: agent snapshots unused for `idle_ms` leave the cache when nothing about them is in use.
    pub fn evict_idle(&mut self, now: u64, idle_ms: u64, in_transaction: bool) {
        if in_transaction {
            return;
        }
        let ids = self.agent_ids();
        for id in ids {
            let Some(e) = self.agents.get(&id) else { continue };
            if self.used_at.get(&id).copied().unwrap_or(0) > now.saturating_sub(idle_ms) {
                continue;
            }
            self.used_at.set(&id, now);
            let snapshot = &e.snapshot;
            if text_of(snapshot, "threadId").is_none() || active_turn_id(snapshot).is_some() || messages_of(snapshot).iter().any(has_active_delivery) {
                continue;
            }
            if e.cached.unsaved || e.cached.signature != content_signature(snapshot) {
                continue;
            }
            let thread = text_of(snapshot, "threadId").unwrap_or("").to_string();
            self.drop_agent_cache(&id);
            self.used_at.delete(&id);
            self.evicted.set(&id, thread);
        }
    }
}
