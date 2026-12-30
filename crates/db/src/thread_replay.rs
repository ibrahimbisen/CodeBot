//! Thread tables, piece 6 (WIP): event fold, projection rebuild and event compaction. Port of
//! `thread-message-fold.ts`, `thread-replay.ts` and `thread-event-compaction.ts`. TypeScript supplies the time
//! (`now`) and, for a rebuild, enough activity ids (`activityIds`, one per thread event).

use crate::conversation_writer::{CONVERSATION_UPDATED, GENERATED_UPDATE_COMMAND, activity_turn_id, delete_receipts_of, merge_imported_message, merge_live_message};
use crate::line_json::parse_stored;
use crate::schema::{DbError, Result, with_transaction};
use crate::store::CodeBotDb;
use crate::thread_messages::{current_conversation_message, refresh_thread_order, without_deleted_messages};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};

fn err(text: impl Into<String>) -> DbError {
    DbError::Message(text.into())
}

fn string_of(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

fn to_text(value: &Value) -> Result<String> {
    serde_json::to_string(value).map_err(|e| err(e.to_string()))
}

fn is_plain_object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

// ---- thread-message-fold

/// A decoded conversation snapshot: keys in the order of `conversationSnapshotValue`.
#[derive(Clone)]
pub struct Snapshot {
    pub agent_id: String,
    pub thread_id: Value,
    pub active_turn_id: Value,
    pub revision: Value,
    pub messages: Vec<Value>,
}

impl Snapshot {
    pub fn to_json(&self) -> Value {
        json!({
            "agentId": self.agent_id, "threadId": self.thread_id, "activeTurnId": self.active_turn_id,
            "revision": self.revision, "messages": self.messages,
        })
    }
}

pub fn conversation_snapshot_value(value: Option<&Value>) -> Option<Snapshot> {
    let map = is_plain_object(value)?;
    let agent = map.get("agentId").filter(|v| !v.is_null()).or_else(|| map.get("botId"));
    let agent_id = agent.and_then(Value::as_str)?;
    let thread_id = map.get("threadId")?;
    if !thread_id.is_string() && !thread_id.is_null() {
        return None;
    }
    let active = map.get("activeTurnId")?;
    if !active.is_string() && !active.is_null() {
        return None;
    }
    let revision = map.get("revision").filter(|v| v.is_number())?;
    let raw = map.get("messages").and_then(Value::as_array)?;
    let messages: Vec<Value> = raw.iter().filter_map(current_conversation_message).collect();
    if messages.len() != raw.len() {
        return None;
    }
    Some(Snapshot { agent_id: agent_id.into(), thread_id: thread_id.clone(), active_turn_id: active.clone(), revision: revision.clone(), messages })
}

pub struct ThreadEventMessages {
    pub snapshot: Option<Snapshot>,
    pub appended: Option<Value>,
    pub streamed: Option<Value>,
    pub imported: Option<Value>,
    pub changed_entries: Vec<Option<Value>>,
    pub changed_messages: Vec<Value>,
    pub removed_message_ids: Vec<String>,
    pub active_turn_id: Option<Value>,
    pub has_active_turn_change: bool,
}

pub fn thread_event_messages(record: Option<&Value>) -> ThreadEventMessages {
    let map = is_plain_object(record);
    let field = |key: &str| map.and_then(|m| m.get(key));
    let current = |key: &str| field(key).and_then(current_conversation_message);
    let changed_entries: Vec<Option<Value>> = match field("changedMessages").and_then(Value::as_array) {
        Some(list) => list.iter().map(current_conversation_message).collect(),
        None => Vec::new(),
    };
    ThreadEventMessages {
        snapshot: conversation_snapshot_value(field("snapshot")),
        appended: current("appendedMessage"),
        streamed: current("streamedMessage"),
        imported: current("importedMessage"),
        changed_messages: changed_entries.iter().flatten().cloned().collect(),
        changed_entries,
        removed_message_ids: field("removedMessageIds")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default(),
        active_turn_id: field("activeTurnId").cloned(),
        has_active_turn_change: map.is_some_and(|m| m.contains_key("activeTurnId")),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Branch {
    Snapshot,
    Streamed,
    Message,
    Changes,
    None,
}

pub struct ThreadMessageFold {
    agent_id: String,
    thread_id: String,
    pub latest: Option<Snapshot>,
    pub latest_sequence: i64,
}

fn id_of(message: &Value) -> Option<&str> {
    message.get("id").and_then(Value::as_str)
}

impl ThreadMessageFold {
    pub fn new(agent_id: &str, thread_id: &str) -> Self {
        Self { agent_id: agent_id.into(), thread_id: thread_id.into(), latest: None, latest_sequence: 0 }
    }

    pub fn branch_of(&self, event: &ThreadEventMessages) -> Branch {
        if event.snapshot.is_some() {
            Branch::Snapshot
        } else if self.latest.is_some() && event.streamed.is_some() {
            Branch::Streamed
        } else if event.appended.is_some() || event.imported.is_some() {
            Branch::Message
        } else if !event.changed_messages.is_empty() || !event.removed_message_ids.is_empty() || event.has_active_turn_change {
            Branch::Changes
        } else {
            Branch::None
        }
    }

    fn ensure_latest(&mut self) -> &mut Snapshot {
        let (agent, thread) = (self.agent_id.clone(), self.thread_id.clone());
        self.latest.get_or_insert_with(|| Snapshot { agent_id: agent, thread_id: Value::String(thread), active_turn_id: Value::Null, revision: json!(0), messages: Vec::new() })
    }

    pub fn apply(&mut self, sequence: i64, event: &ThreadEventMessages) -> Branch {
        let branch = self.branch_of(event);
        let sets_turn = event.active_turn_id.as_ref().filter(|v| v.is_string() || v.is_null());
        match branch {
            Branch::Snapshot => {
                self.latest = event.snapshot.clone();
                self.latest_sequence = sequence;
            }
            Branch::Streamed => {
                let (Some(latest), Some(streamed)) = (self.latest.as_mut(), event.streamed.as_ref()) else { return branch };
                match latest.messages.iter().position(|m| id_of(m) == id_of(streamed)) {
                    Some(index) => latest.messages[index] = streamed.clone(),
                    None => latest.messages.push(streamed.clone()),
                }
                if let Some(turn) = sets_turn {
                    latest.active_turn_id = turn.clone();
                }
                self.latest_sequence = sequence;
            }
            Branch::Message => {
                let Some(message) = event.appended.as_ref().or(event.imported.as_ref()) else { return branch };
                let latest = self.ensure_latest();
                let index = latest.messages.iter().position(|m| id_of(m) == id_of(message));
                match index {
                    Some(i) if event.imported.is_some() => latest.messages[i] = merge_imported_message(&latest.messages[i], message),
                    None => latest.messages.push(message.clone()),
                    Some(_) => {}
                }
                if let Some(turn) = sets_turn {
                    latest.active_turn_id = turn.clone();
                }
                self.latest_sequence = sequence;
            }
            Branch::Changes => {
                let latest = self.ensure_latest();
                let removed: BTreeSet<&str> = event.removed_message_ids.iter().map(String::as_str).collect();
                if !removed.is_empty() {
                    latest.messages.retain(|m| !id_of(m).is_some_and(|id| removed.contains(id)));
                }
                let changed_by_id: HashMap<&str, &Value> = event.changed_messages.iter().filter_map(|m| Some((id_of(m)?, m))).collect();
                let mut shown: BTreeSet<&str> = BTreeSet::new();
                for message in &mut latest.messages {
                    let Some((id, changed)) = id_of(message).and_then(|id| changed_by_id.get_key_value(id)) else { continue };
                    shown.insert(*id);
                    *message = merge_live_message(message, changed);
                }
                for message in &event.changed_messages {
                    if shown.insert(id_of(message).unwrap_or("")) {
                        latest.messages.push(message.clone());
                    }
                }
                if let Some(turn) = sets_turn {
                    latest.active_turn_id = turn.clone();
                }
                self.latest_sequence = sequence;
            }
            Branch::None => {}
        }
        branch
    }
}

// ---- thread-replay

struct Session {
    id: String,
    provider: String,
    external_session_id: String,
    model: String,
    effort: String,
    state: String,
    created_at: String,
    updated_at: String,
    resume_cursor: Option<String>,
    sequence: i64,
}

fn provider_session_value(value: Option<&Value>, sequence: i64) -> Option<Session> {
    let map = is_plain_object(value)?;
    let s = |key: &str| map.get(key).and_then(Value::as_str).map(String::from);
    map.get("threadId").and_then(Value::as_str)?;
    let provider = s("provider").filter(|p| crate::thread_misc::is_agent_provider(p))?;
    let state = s("state").filter(|v| matches!(v.as_str(), "active" | "inactive" | "failed"))?;
    let resume = map.get("resumeCursor")?;
    if !resume.is_string() && !resume.is_null() {
        return None;
    }
    Some(Session {
        id: s("id")?,
        provider,
        external_session_id: s("externalSessionId")?,
        model: s("model")?,
        effort: s("effort")?,
        state,
        created_at: s("createdAt")?,
        updated_at: s("updatedAt")?,
        resume_cursor: resume.as_str().map(String::from),
        sequence,
    })
}

struct Summary {
    id: String,
    through: Option<String>,
    text: String,
    tokens: Value,
    created_at: String,
    sequence: i64,
}

fn summary_value(value: Option<&Value>, sequence: i64) -> Option<Summary> {
    let map = is_plain_object(value)?;
    map.get("threadId").and_then(Value::as_str)?;
    let through = map.get("throughMessageId")?;
    if !through.is_string() && !through.is_null() {
        return None;
    }
    Some(Summary {
        id: map.get("id").and_then(Value::as_str)?.into(),
        through: through.as_str().map(String::from),
        text: map.get("text").and_then(Value::as_str)?.into(),
        tokens: map.get("estimatedTokens").filter(|v| v.is_number())?.clone(),
        created_at: map.get("createdAt").and_then(Value::as_str)?.into(),
        sequence,
    })
}

/// JS own-key order: array-index keys first (ascending), then the others in insertion order.
fn js_key_order(map: &Map<String, Value>) -> Vec<&String> {
    let is_index = |k: &str| k.parse::<u32>().is_ok_and(|n| n != u32::MAX && n.to_string() == k);
    let mut indexes: Vec<&String> = map.keys().filter(|k| is_index(k)).collect();
    indexes.sort_by_key(|k| k.parse::<u32>().unwrap_or(0));
    indexes.extend(map.keys().filter(|k| !is_index(k)));
    indexes
}

struct EventRow {
    sequence: i64,
    event_type: String,
    occurred_at: String,
    payload_json: String,
}

fn thread_events(conn: &Connection, thread_id: &str) -> Result<Vec<EventRow>> {
    let mut statement = conn.prepare(
        "SELECT sequence, event_type, occurred_at, payload_json
           FROM orchestration_events
           WHERE aggregate_type = 'thread' AND aggregate_id = ? ORDER BY sequence",
    )?;
    let rows = statement.query_map([thread_id], |r| Ok(EventRow { sequence: r.get(0)?, event_type: r.get(1)?, occurred_at: r.get(2)?, payload_json: r.get(3)? }))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// `rebuildThreadProjection(threadId)`; `input` = `{threadId, now, activityIds}`.
pub fn rebuild_thread_projection(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let thread_id = string_of(input.get("threadId")).unwrap_or("");
    let now = string_of(input.get("now")).unwrap_or("").to_string();
    let activity_ids: Vec<String> = input.get("activityIds").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
    let events = thread_events(conn, thread_id)?;
    let agent_id: String = conn
        .query_row("SELECT agent_id FROM projection_threads WHERE thread_id = ?", [thread_id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| err(format!("Unknown CodeBot thread: {thread_id}")))?;

    let mut fold = ThreadMessageFold::new(&agent_id, thread_id);
    let mut sessions: Vec<Session> = Vec::new();
    let mut summaries: Vec<Summary> = Vec::new();
    let mut turn_sessions: HashMap<String, Option<String>> = HashMap::new();
    let mut payloads: Vec<Value> = Vec::with_capacity(events.len());
    for event in &events {
        let payload = parse_stored(&event.payload_json)?;
        let record = payload.as_object().map(|_| &payload);
        match event.event_type.as_str() {
            "provider-session.bound" => {
                if let Some(session) = provider_session_value(record, event.sequence) {
                    for current in &mut sessions {
                        current.state = "inactive".into();
                    }
                    match sessions.iter().position(|s| s.id == session.id) {
                        Some(i) => sessions[i] = session,
                        None => sessions.push(session),
                    }
                }
            }
            "provider-session.deactivated" => {
                for id in record.and_then(|r| r.get("sessionIds")).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                    if let Some(session) = sessions.iter_mut().find(|s| s.id == id) {
                        session.state = "inactive".into();
                    }
                }
            }
            "provider-session.config-updated" => {
                let id = string_of(record.and_then(|r| r.get("sessionId")));
                if let Some(session) = id.and_then(|id| sessions.iter_mut().find(|s| s.id == id)) {
                    if let Some(model) = string_of(record.and_then(|r| r.get("model"))) {
                        session.model = model.into();
                    }
                    if let Some(effort) = string_of(record.and_then(|r| r.get("effort"))) {
                        session.effort = effort.into();
                    }
                    session.sequence = event.sequence;
                }
            }
            "thread.summary-created" => {
                if let Some(summary) = summary_value(record, event.sequence) {
                    summaries.push(summary);
                }
            }
            _ => {}
        }
        let messages = thread_event_messages(record);
        if fold.apply(event.sequence, &messages) == Branch::Snapshot
            && let Some(snapshot) = &messages.snapshot
        {
            if let Some(ids) = is_plain_object(record.and_then(|r| r.get("recovery")).and_then(|r| r.get("turnProviderSessionIds"))) {
                for key in js_key_order(ids) {
                    match &ids[key] {
                        Value::Null => {
                            turn_sessions.insert(key.clone(), None);
                        }
                        Value::String(s) => {
                            turn_sessions.insert(key.clone(), Some(s.clone()));
                        }
                        _ => {}
                    }
                }
            }
            if let Some(active) = snapshot.active_turn_id.as_str().filter(|a| !a.is_empty())
                && !turn_sessions.contains_key(active)
            {
                let session = sessions.iter().find(|s| s.state == "active").map(|s| s.id.clone());
                turn_sessions.insert(active.to_string(), session);
            }
        }
        payloads.push(payload);
    }
    let latest_sequence = fold.latest_sequence;
    let Some(mut latest) = fold.latest else { return Err(err(format!("Thread {thread_id} has no conversation events to replay."))) };
    latest.messages = without_deleted_messages(conn, thread_id, &latest.messages)?;
    if activity_ids.len() < events.len() {
        return Err(err("Not enough activity ids for the thread events."));
    }

    with_transaction(conn, || {
        for table in ["projection_thread_activities", "projection_turns", "projection_thread_messages", "projection_thread_summaries", "projection_provider_sessions"] {
            conn.execute(&format!("DELETE FROM {table} WHERE thread_id = ?"), [thread_id])?;
        }
        conn.execute("DELETE FROM projection_attachments WHERE owner_kind = 'thread-message' AND owner_id >= ? AND owner_id < ?", params![format!("{thread_id}:"), format!("{thread_id};")])?;
        for session in &sessions {
            conn.execute(
                "INSERT INTO projection_provider_sessions (
          id, thread_id, provider, external_session_id, model, effort, state,
          created_at, updated_at, resume_cursor, last_event_sequence
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![session.id, thread_id, session.provider, session.external_session_id, session.model, session.effort, session.state, session.created_at, session.updated_at, session.resume_cursor, session.sequence],
            )?;
        }
        for (ordinal, message) in latest.messages.iter().enumerate() {
            let text = |key: &str| message.get(key).and_then(Value::as_str);
            conn.execute(
                "INSERT INTO projection_thread_messages (
          thread_id, message_id, turn_id, author, status, item_type, created_at,
          ordinal, message_json, last_event_sequence
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![thread_id, text("id"), text("turnId"), text("author"), text("status"), text("itemType"), text("createdAt"), ordinal as i64, to_text(message)?, latest_sequence],
            )?;
            for attachment in message.get("attachments").and_then(Value::as_array).into_iter().flatten() {
                let message_id = text("id").unwrap_or("");
                let attachment_id = string_of(attachment.get("id")).unwrap_or("");
                conn.execute(
                    "INSERT INTO projection_attachments
              (attachment_id, owner_kind, owner_id, name, path, metadata_json, created_at, last_event_sequence)
            VALUES (?, 'thread-message', ?, ?, '', ?, ?, ?)",
                    params![format!("{thread_id}:{message_id}:{attachment_id}"), format!("{thread_id}:{message_id}"), string_of(attachment.get("name")), to_text(attachment)?, text("createdAt"), latest_sequence],
                )?;
            }
        }
        refresh_thread_order(conn, thread_id)?;
        let mut by_turn: Vec<(String, Vec<&Value>)> = Vec::new();
        for message in &latest.messages {
            let Some(turn) = string_of(message.get("turnId")).filter(|t| !t.is_empty()) else { continue };
            match by_turn.iter_mut().find(|(t, _)| t == turn) {
                Some((_, list)) => list.push(message),
                None => by_turn.push((turn.to_string(), vec![message])),
            }
        }
        for (turn, messages) in &by_turn {
            let running = latest.active_turn_id.as_str() == Some(turn.as_str());
            let status_of = |s: &str| messages.iter().any(|m| string_of(m.get("status")) == Some(s));
            let status = if running {
                "running"
            } else if status_of("failed") {
                "failed"
            } else if status_of("interrupted") {
                "interrupted"
            } else {
                "completed"
            };
            let stamp = |m: Option<&&Value>| m.and_then(|m| string_of(m.get("createdAt"))).map_or(now.clone(), String::from);
            conn.execute(
                "INSERT INTO projection_turns (
          turn_id, thread_id, provider_session_id, status, started_at, completed_at, last_event_sequence
        ) VALUES (?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(turn_id) DO NOTHING",
                params![turn, thread_id, turn_sessions.get(turn).cloned().flatten(), status, stamp(messages.first()), if running { None } else { Some(stamp(messages.last())) }, latest_sequence],
            )?;
        }
        for summary in &summaries {
            conn.execute(
                "INSERT INTO projection_thread_summaries (
          summary_id, thread_id, through_message_id, summary_text,
          estimated_tokens, created_at, last_event_sequence
        ) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![summary.id, thread_id, summary.through, summary.text, summary.tokens.as_i64().map_or_else(|| summary.tokens.as_f64().map(rusqlite::types::Value::Real).unwrap_or(rusqlite::types::Value::Null), rusqlite::types::Value::Integer), summary.created_at, summary.sequence],
            )?;
        }
        for (index, (event, payload)) in events.iter().zip(&payloads).enumerate() {
            let record = payload.as_object().map(|_| payload);
            let field = |key: &str| record.and_then(|r| r.get(key));
            let snapshot = conversation_snapshot_value(field("snapshot"));
            let message = field("appendedMessage").and_then(current_conversation_message).or_else(|| field("importedMessage").and_then(current_conversation_message));
            let rewritten = snapshot.is_some() || message.is_some() || field("changedMessages").is_some_and(Value::is_array) || field("removedMessageIds").is_some_and(Value::is_array);
            let activity_payload = if rewritten {
                field("detail").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!({}))
            } else {
                payload.clone()
            };
            let active = snapshot
                .as_ref()
                .map(|s| s.active_turn_id.clone())
                .filter(|v| !v.is_null())
                .or_else(|| field("activeTurnId").filter(|v| !v.is_null()).cloned())
                .unwrap_or(Value::Null);
            let message_turn = message
                .or_else(|| field("streamedMessage").and_then(current_conversation_message))
                .and_then(|m| m.get("turnId").filter(|v| !v.is_null()).cloned());
            let active_text = if active.is_string() { active.clone() } else { Value::Null };
            let turn = message_turn.unwrap_or_else(|| activity_turn_id(&event.event_type, field("detail").unwrap_or(&Value::Null), &active_text));
            conn.execute(
                "INSERT INTO projection_thread_activities (
          activity_id, thread_id, turn_id, activity_type,
          payload_json, created_at, last_event_sequence
        ) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![activity_ids[index], thread_id, turn.as_str(), event.event_type, to_text(&activity_payload)?, event.occurred_at, event.sequence],
            )?;
        }
        conn.execute(
            "UPDATE projection_threads
         SET active_turn_id = ?, updated_at = ?, last_event_sequence = ? WHERE thread_id = ?",
            params![latest.active_turn_id.as_str(), now, latest_sequence, thread_id],
        )?;
        Ok(())
    })?;
    crate::conversation_queries::read_conversation(conn, &agent_id, Some(thread_id))
}

// ---- thread-event-compaction

const BATCH_EVENTS: i64 = 256;
const REFOLD_MIN_NEW_EVENTS: i64 = 1000;
const BATCH_BYTES: usize = 4 * 1024 * 1024;
const MAX_RESTARTS: i64 = 3;

struct MessageUpdate {
    sequence: i64,
    keys: Vec<String>,
}

#[derive(Default)]
struct Superseded {
    last_update: HashMap<String, MessageUpdate>,
    open_items: HashMap<i64, i64>,
}

struct Progress {
    thread_id: String,
    cutoff: i64,
    fold: ThreadMessageFold,
    through: i64,
    count: i64,
    sequence_sum: f64,
    last_sequence: i64,
    deleted_messages: i64,
    restarts: i64,
    updates: Superseded,
}

#[derive(Default)]
pub struct CompactionState {
    current: Option<Progress>,
    after_thread_id: String,
}

fn thread_last_sequence(conn: &Connection, thread_id: &str) -> Result<i64> {
    Ok(conn.query_row("SELECT coalesce(max(sequence), 0) AS last FROM orchestration_events WHERE aggregate_type = 'thread' AND aggregate_id = ?", [thread_id], |r| r.get(0))?)
}

fn deleted_message_count(conn: &Connection, thread_id: &str) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) AS deleted FROM projection_deleted_thread_messages WHERE thread_id = ?", [thread_id], |r| r.get(0))?)
}

#[derive(Default)]
struct Batch {
    done: bool,
    events: i64,
    rewritten: i64,
    deleted: i64,
    bytes_before: i64,
    bytes_after: i64,
    completed_thread: bool,
    failed_thread: Option<String>,
}

impl Batch {
    fn to_json(&self) -> Value {
        json!({
            "done": self.done, "events": self.events, "rewritten": self.rewritten, "deleted": self.deleted,
            "bytesBefore": self.bytes_before, "bytesAfter": self.bytes_after,
            "completedThread": self.completed_thread, "failedThread": self.failed_thread,
        })
    }
}

fn start_next_thread(conn: &Connection, state: &mut CompactionState) -> Result<Option<Progress>> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT t.thread_id, t.agent_id FROM projection_threads t
           WHERE t.thread_id > ?
             AND NOT EXISTS (
               SELECT 1 FROM thread_event_compaction c
               WHERE c.thread_id = t.thread_id AND (
                 SELECT count(*) FROM orchestration_events e
                 WHERE e.aggregate_type = 'thread' AND e.aggregate_id = t.thread_id AND e.sequence > c.through_sequence
               ) < max(?, (SELECT count(*) FROM projection_thread_messages m WHERE m.thread_id = t.thread_id))
             )
           ORDER BY t.thread_id LIMIT 1",
            params![state.after_thread_id, REFOLD_MIN_NEW_EVENTS],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((thread_id, agent_id)) = row else { return Ok(None) };
    state.after_thread_id = thread_id.clone();
    let last = thread_last_sequence(conn, &thread_id)?;
    Ok(Some(Progress {
        cutoff: last,
        fold: ThreadMessageFold::new(&agent_id, &thread_id),
        through: 0,
        count: 0,
        sequence_sum: 0.0,
        last_sequence: last,
        deleted_messages: deleted_message_count(conn, &thread_id)?,
        restarts: 0,
        updates: Superseded::default(),
        thread_id,
    }))
}

/// `compactNext()`; `input` = `{now}`. The progress lives in the database object, like the TS class field.
pub fn compact_next(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let now = string_of(input.get("now")).unwrap_or("").to_string();
    let mut state = db.compaction.borrow_mut();
    let current = match state.current.take() {
        Some(current) => Some(current),
        None => start_next_thread(conn, &mut state)?,
    };
    let Some(mut progress) = current else {
        state.after_thread_id = String::new();
        return Ok(Batch { done: true, ..Default::default() }.to_json());
    };
    let mut keep_current = true;
    let result = with_transaction(conn, || compact_batch(conn, &mut progress, &now, &mut keep_current));
    match result {
        Ok(batch) => {
            if keep_current {
                state.current = Some(progress);
            }
            Ok(batch.to_json())
        }
        Err(_) => Ok(Batch { failed_thread: Some("Error".into()), ..Default::default() }.to_json()),
    }
}

fn earlier_events_unchanged(conn: &Connection, progress: &Progress) -> Result<bool> {
    if deleted_message_count(conn, &progress.thread_id)? != progress.deleted_messages {
        return Ok(false);
    }
    if thread_last_sequence(conn, &progress.thread_id)? == progress.last_sequence {
        return Ok(true);
    }
    let (events, sequences): (i64, f64) = conn.query_row(
        "SELECT count(*) AS events, total(sequence) AS sequences FROM orchestration_events
           WHERE aggregate_type = 'thread' AND aggregate_id = ? AND sequence <= ?",
        params![progress.thread_id, progress.through],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(events == progress.count && sequences == progress.sequence_sum)
}

fn definite_keys(message: &Value) -> Vec<String> {
    message.as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default()
}

fn count_ids<'a>(messages: impl Iterator<Item = &'a Value>) -> HashMap<&'a str, i64> {
    let mut counts = HashMap::new();
    for message in messages {
        *counts.entry(id_of(message).unwrap_or("")).or_insert(0) += 1;
    }
    counts
}

fn track_superseded(updates: &mut Superseded, latest: Option<&Snapshot>, sequence: i64, branch: Branch, messages: &ThreadEventMessages, deletable: bool) -> Vec<i64> {
    if branch == Branch::Snapshot {
        updates.last_update.clear();
        return Vec::new();
    }
    if branch != Branch::Changes {
        let touched = messages.streamed.as_ref().or(messages.appended.as_ref()).or(messages.imported.as_ref());
        if let Some(id) = touched.and_then(id_of) {
            updates.last_update.remove(id);
        }
        return Vec::new();
    }
    let removed: BTreeSet<&str> = messages.removed_message_ids.iter().map(String::as_str).collect();
    for id in &removed {
        updates.last_update.remove(*id);
    }
    let changed_times = count_ids(messages.changed_messages.iter());
    let shown = latest.map(|l| l.messages.iter()).into_iter().flatten();
    let shown_times = count_ids(shown.filter(|m| changed_times.contains_key(id_of(m).unwrap_or(""))));
    let single = |id: &str| changed_times.get(id) == Some(&1) && shown_times.get(id) == Some(&1) && !removed.contains(id);
    let sets_turn = messages.active_turn_id.as_ref().is_some_and(|v| v.is_string() || v.is_null());
    let tracked = deletable
        && removed.is_empty()
        && !messages.changed_messages.is_empty()
        && messages.changed_entries.iter().all(Option::is_some)
        && messages.changed_messages.iter().all(|m| single(id_of(m).unwrap_or("")));
    let mut done = Vec::new();
    for message in &messages.changed_messages {
        let id = id_of(message).unwrap_or("");
        let previous = updates.last_update.remove(id);
        if !single(id) {
            continue;
        }
        let keys = definite_keys(message);
        if let Some(previous) = previous
            && sets_turn
            && previous.keys.iter().all(|k| keys.contains(k))
        {
            let open = updates.open_items.get(&previous.sequence).copied().unwrap_or(0) - 1;
            if open > 0 {
                updates.open_items.insert(previous.sequence, open);
            } else if updates.open_items.remove(&previous.sequence).is_some() {
                done.push(previous.sequence);
            }
        }
        if tracked {
            updates.last_update.insert(id.to_string(), MessageUpdate { sequence, keys });
        }
    }
    if tracked {
        updates.open_items.insert(sequence, messages.changed_messages.len() as i64);
    }
    done
}

fn same_value(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_value(x, y)),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().zip(b).all(|((ka, va), (kb, vb))| ka == kb && same_value(va, vb)),
        _ => left == right,
    }
}

fn kept_changed_messages(latest: Option<&Snapshot>, record: &Value, messages: &ThreadEventMessages) -> Option<Vec<Value>> {
    let raw = record.get("changedMessages")?.as_array()?;
    let latest = latest?;
    if messages.changed_messages.is_empty() {
        return None;
    }
    let mut order: Vec<&str> = Vec::new();
    let mut last_by_id: HashMap<&str, &Value> = HashMap::new();
    for message in &messages.changed_messages {
        let id = id_of(message).unwrap_or("");
        if !last_by_id.contains_key(id) {
            order.push(id);
        }
        last_by_id.insert(id, message);
    }
    let mut shown: HashMap<&str, &Value> = HashMap::new();
    let mut repeated: BTreeSet<&str> = BTreeSet::new();
    for message in &latest.messages {
        let id = id_of(message).unwrap_or("");
        if last_by_id.contains_key(id) && shown.insert(id, message).is_some() {
            repeated.insert(id);
        }
    }
    let removed: BTreeSet<&str> = messages.removed_message_ids.iter().map(String::as_str).collect();
    let mut unneeded: BTreeSet<&str> = BTreeSet::new();
    for id in order {
        let Some(existing) = shown.get(id) else { continue };
        if removed.contains(id) || repeated.contains(id) {
            continue;
        }
        if same_value(&merge_live_message(existing, last_by_id[id]), existing) {
            unneeded.insert(id);
        }
    }
    if unneeded.is_empty() {
        return None;
    }
    let mut needed: Vec<bool> = messages.changed_entries.iter().map(|m| m.as_ref().is_none_or(|m| !unneeded.contains(id_of(m).unwrap_or("")))).collect();
    let keeps = messages.changed_entries.iter().zip(&needed).any(|(m, n)| m.is_some() && *n);
    if !keeps
        && messages.removed_message_ids.is_empty()
        && !messages.has_active_turn_change
        && let Some(first) = messages.changed_entries.iter().position(Option::is_some)
    {
        needed[first] = true;
    }
    if needed.iter().all(|n| *n) {
        return None;
    }
    Some(raw.iter().zip(&needed).filter(|(_, n)| **n).map(|(v, _)| v.clone()).collect())
}

fn compact_batch(conn: &Connection, progress: &mut Progress, now: &str, keep_current: &mut bool) -> Result<Batch> {
    let mut batch = Batch::default();
    let agent: Option<String> = conn.query_row("SELECT agent_id FROM projection_threads WHERE thread_id = ?", [&progress.thread_id], |r| r.get(0)).optional()?;
    let Some(agent_id) = agent else {
        *keep_current = false;
        return Ok(batch);
    };
    if !earlier_events_unchanged(conn, progress)? {
        if progress.restarts >= MAX_RESTARTS {
            *keep_current = false;
            return Ok(Batch { failed_thread: Some("RestartLimit".into()), ..batch });
        }
        let last = thread_last_sequence(conn, &progress.thread_id)?;
        progress.cutoff = last;
        progress.fold = ThreadMessageFold::new(&agent_id, &progress.thread_id);
        progress.through = 0;
        progress.count = 0;
        progress.sequence_sum = 0.0;
        progress.last_sequence = last;
        progress.deleted_messages = deleted_message_count(conn, &progress.thread_id)?;
        progress.restarts += 1;
        progress.updates = Superseded::default();
    }

    struct Row {
        sequence: i64,
        event_id: String,
        command_id: String,
        aggregate_type: String,
        aggregate_id: String,
        event_type: String,
        occurred_at: String,
    }
    let mut rewrites: Vec<(Row, String)> = Vec::new();
    let mut superseded: Vec<i64> = Vec::new();
    let mut bytes = 0usize;
    let mut reached_end = true;
    {
        let mut select = conn.prepare(
            "SELECT sequence, event_id, command_id, aggregate_type, aggregate_id, event_type, occurred_at, payload_json
       FROM orchestration_events
       WHERE aggregate_type = 'thread' AND aggregate_id = ? AND sequence > ? AND sequence <= ?
       ORDER BY sequence",
        )?;
        let mut rows = select.query(params![progress.thread_id, progress.through, progress.cutoff])?;
        while let Some(row) = rows.next()? {
            if batch.events >= BATCH_EVENTS || bytes >= BATCH_BYTES {
                reached_end = false;
                break;
            }
            let row_data = Row { sequence: row.get(0)?, event_id: row.get(1)?, command_id: row.get(2)?, aggregate_type: row.get(3)?, aggregate_id: row.get(4)?, event_type: row.get(5)?, occurred_at: row.get(6)? };
            let payload_json: String = row.get(7)?;
            let sequence = row_data.sequence;
            bytes += payload_json.encode_utf16().count();
            batch.events += 1;
            let parsed = parse_stored(&payload_json)?;
            let record = parsed.is_object().then_some(&parsed);
            let messages = thread_event_messages(record);
            let branch = progress.fold.branch_of(&messages);
            let deletable = row_data.event_type == CONVERSATION_UPDATED && GENERATED_UPDATE_COMMAND.is_match(&row_data.command_id);
            let mut stored = None;
            if let (Some(record), Branch::Changes) = (record, branch)
                && let Some(kept) = kept_changed_messages(progress.fold.latest.as_ref(), record, &messages)
            {
                let mut compacted_record = record.clone();
                if let Value::Object(map) = &mut compacted_record {
                    map.insert("changedMessages".into(), Value::Array(kept));
                }
                let compacted = to_text(&compacted_record)?;
                batch.bytes_before += payload_json.len() as i64;
                batch.bytes_after += compacted.len() as i64;
                stored = Some(thread_event_messages(Some(&compacted_record)));
                rewrites.push((row_data, compacted));
            }
            superseded.extend(track_superseded(&mut progress.updates, progress.fold.latest.as_ref(), sequence, branch, stored.as_ref().unwrap_or(&messages), deletable));
            progress.fold.apply(sequence, &messages);
            progress.through = sequence;
            progress.count += 1;
            progress.sequence_sum += sequence as f64;
        }
    }
    for (row, payload) in &rewrites {
        conn.execute("DELETE FROM orchestration_events WHERE sequence = ?", [row.sequence])?;
        conn.execute(
            "INSERT INTO orchestration_events
         (sequence, event_id, command_id, aggregate_type, aggregate_id, event_type, occurred_at, payload_json)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![row.sequence, row.event_id, row.command_id, row.aggregate_type, row.aggregate_id, row.event_type, row.occurred_at, payload],
        )?;
    }
    batch.rewritten = rewrites.len() as i64;
    let mut command_ids: Vec<String> = Vec::new();
    let mut removed: Vec<i64> = Vec::new();
    for sequence in &superseded {
        let command: Option<String> = conn
            .query_row(
                "DELETE FROM orchestration_events
     WHERE sequence = ? AND aggregate_type = 'thread' AND aggregate_id = ? AND event_type = ?
     RETURNING command_id",
                params![sequence, progress.thread_id, CONVERSATION_UPDATED],
                |r| r.get(0),
            )
            .optional()?;
        let Some(command) = command else { continue };
        command_ids.push(command);
        removed.push(*sequence);
        progress.count -= 1;
        progress.sequence_sum -= *sequence as f64;
    }
    if !removed.is_empty() {
        conn.execute(
            "DELETE FROM projection_thread_activities WHERE thread_id = ? AND last_event_sequence IN (SELECT value FROM json_each(?))",
            params![progress.thread_id, json!(removed).to_string()],
        )?;
    }
    delete_receipts_of(conn, &command_ids)?;
    batch.deleted = command_ids.len() as i64;

    progress.last_sequence = thread_last_sequence(conn, &progress.thread_id)?;
    progress.deleted_messages = deleted_message_count(conn, &progress.thread_id)?;
    if reached_end {
        conn.execute(
            "INSERT INTO thread_event_compaction (thread_id, through_sequence, compacted_at) VALUES (?, ?, ?)
         ON CONFLICT(thread_id) DO UPDATE SET
           through_sequence = excluded.through_sequence, compacted_at = excluded.compacted_at",
            params![progress.thread_id, progress.cutoff, now],
        )?;
        *keep_current = false;
        batch.completed_thread = true;
    }
    Ok(batch)
}
