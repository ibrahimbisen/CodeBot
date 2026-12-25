//! Thread tables, piece 4 (WIP): the conversation writer. Port of `database/conversation-writer.ts`.
//!
//! Each public function is one TypeScript write method and runs its WHOLE transaction here (the caller sends one
//! request), so no TypeScript transaction ever has to call Rust. Everything non-deterministic comes in with the
//! request: `now` (the one ISO time used for every `new Date()` of the method), `commandId`, `activityId` (the
//! `randomUUID()` of the activity row). Messages and snapshots are `serde_json::Value`s with `preserve_order`, so the
//! JSON stored is the text `JSON.stringify` makes in TypeScript, including the key order of the JS spreads.

use crate::line_json::parse_stored;
use crate::schema::{DbError, Result};
use crate::store::{CodeBotDb, DispatchOutcome, EventInput};
use crate::thread_messages as tm;
use crate::unreadable_messages::{is_unreadable_line, readable_message};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::sync::LazyLock;

pub const CONVERSATION_UPDATED: &str = "conversation.snapshot-updated";

fn err(text: impl Into<String>) -> DbError {
    DbError::Message(text.into())
}

pub(crate) fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A non-empty string field (`if (!x)` in TypeScript).
fn truthy<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    text(value, key).filter(|s| !s.is_empty())
}

fn now_of(input: &Value) -> String {
    text(input, "now").map_or_else(crate::schema::now_iso, str::to_string)
}

fn to_text(value: &Value) -> Result<String> {
    serde_json::to_string(value).map_err(|e| err(e.to_string()))
}

pub(crate) fn object(pairs: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in pairs {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

fn revision_of(outcome: DispatchOutcome<Value>) -> i64 {
    match outcome {
        DispatchOutcome::Done(value) | DispatchOutcome::Replayed(value) => value["revision"].as_i64().unwrap_or(0),
    }
}

fn thread_revision(conn: &Connection, thread_id: &str) -> Result<i64> {
    Ok(conn
        .query_row("SELECT last_event_sequence FROM projection_threads WHERE thread_id = ?", [thread_id], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

pub fn delete_receipts_of(conn: &Connection, command_ids: &[String]) -> Result<()> {
    let mut delete = conn.prepare_cached(
        "DELETE FROM orchestration_command_receipts
     WHERE command_id = ?
       AND NOT EXISTS (SELECT 1 FROM orchestration_events WHERE command_id = ?)",
    )?;
    for id in command_ids {
        delete.execute(params![id, id])?;
    }
    Ok(())
}

fn is_turn_end_event(event_type: &str) -> bool {
    ["turn.completed", "turn.reconciled-after-restart", "turn.interrupted-by-restart"].contains(&event_type)
}

pub fn activity_turn_id(event_type: &str, detail: &Value, active_turn_id: &Value) -> Value {
    if is_turn_end_event(event_type)
        && let Some(turn) = detail.get("turnId").filter(|v| v.is_string())
    {
        return turn.clone();
    }
    active_turn_id.clone()
}

fn agent_of(conn: &Connection, agent_id: &str) -> Result<Option<(Value, String)>> {
    let json: Option<String> = conn.query_row("SELECT agent_json FROM projection_agents WHERE agent_id = ?", [agent_id], |r| r.get(0)).optional()?;
    match json {
        None => Ok(None),
        Some(json) => Ok(Some((parse_stored(&json)?, json))),
    }
}

/// `recordUsageMessage`.
fn record_usage_message(db: &CodeBotDb, agent_id: &str, message: &Value, provider: &str, model: &str) -> Result<()> {
    let author = text(message, "author").unwrap_or("");
    if author != "user" && author != "assistant" {
        return Ok(());
    }
    if author == "assistant" {
        let item = truthy(message, "itemType");
        if text(message, "status") != Some("completed") || item.is_some_and(|i| i != "agentMessage" && i != "final_answer") {
            return Ok(());
        }
    }
    crate::usage::AgentUsage::new(db).record_usage_message(
        agent_id,
        text(message, "id").unwrap_or(""),
        text(message, "turnId").unwrap_or(""),
        provider,
        model,
        author,
        text(message, "createdAt").unwrap_or(""),
    )
}

const UPSERT_MESSAGE: &str = "
          INSERT INTO projection_thread_messages (
            thread_id, message_id, turn_id, author, status, item_type, created_at,
            ordinal, message_json, last_event_sequence
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
          ON CONFLICT(thread_id, message_id) DO UPDATE SET
            turn_id = excluded.turn_id,
            author = excluded.author,
            status = excluded.status,
            item_type = excluded.item_type,
            created_at = excluded.created_at,
            ordinal = excluded.ordinal,
            message_json = excluded.message_json,
            last_event_sequence = excluded.last_event_sequence
        ";

pub(crate) fn upsert_message(conn: &Connection, thread_id: &str, message: &Value, ordinal: i64, sequence: i64) -> Result<()> {
    conn.prepare_cached(UPSERT_MESSAGE)?.execute(params![
        thread_id,
        text(message, "id"),
        text(message, "turnId"),
        text(message, "author"),
        text(message, "status"),
        text(message, "itemType"),
        text(message, "createdAt"),
        ordinal,
        to_text(message)?,
        sequence
    ])?;
    Ok(())
}

pub(crate) fn insert_attachments(conn: &Connection, thread_id: &str, message: &Value, sequence: i64, or_replace: bool) -> Result<()> {
    let sql = if or_replace {
        "INSERT OR REPLACE INTO projection_attachments
            (attachment_id, owner_kind, owner_id, name, path, metadata_json, created_at, last_event_sequence)
          VALUES (?, 'thread-message', ?, ?, '', ?, ?, ?)"
    } else {
        "INSERT INTO projection_attachments
               (attachment_id, owner_kind, owner_id, name, path, metadata_json, created_at, last_event_sequence)
             VALUES (?, 'thread-message', ?, ?, '', ?, ?, ?)"
    };
    let id = text(message, "id").unwrap_or("");
    for attachment in message.get("attachments").and_then(Value::as_array).into_iter().flatten() {
        conn.prepare_cached(sql)?.execute(params![
            format!("{thread_id}:{id}:{}", text(attachment, "id").unwrap_or("")),
            format!("{thread_id}:{id}"),
            text(attachment, "name"),
            to_text(attachment)?,
            text(message, "createdAt"),
            sequence
        ])?;
    }
    Ok(())
}

fn next_ordinal(conn: &Connection, thread_id: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(ordinal), -1) + 1 AS ordinal FROM projection_thread_messages WHERE thread_id = ?",
        [thread_id],
        |r| r.get(0),
    )?)
}

#[allow(clippy::too_many_arguments)] // the columns of one row
pub(crate) fn insert_activity(conn: &Connection, id: &str, thread_id: &str, turn: &Value, event_type: &str, payload: &Value, created_at: &str, sequence: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO projection_thread_activities
            (activity_id, thread_id, turn_id, activity_type, payload_json, created_at, last_event_sequence)
          VALUES (?, ?, ?, ?, ?, ?, ?)",
    )?
    .execute(params![id, thread_id, turn.as_str(), event_type, to_text(payload)?, created_at, sequence])?;
    Ok(())
}

fn running_turn(conn: &Connection, active: &str, thread_id: &str, now: &str, sequence: i64) -> Result<()> {
    conn.prepare_cached(
        "
            INSERT INTO projection_turns
              (turn_id, thread_id, provider_session_id, status, started_at, completed_at, last_event_sequence)
            VALUES (?, ?, (
              SELECT id FROM projection_provider_sessions
              WHERE thread_id = ? AND state = 'active' ORDER BY created_at DESC LIMIT 1
            ), 'running', ?, NULL, ?)
            ON CONFLICT(turn_id) DO UPDATE SET status = 'running', last_event_sequence = excluded.last_event_sequence
            WHERE projection_turns.completed_at IS NULL
          ",
    )?
    .execute(params![active, thread_id, thread_id, now, sequence])?;
    Ok(())
}

fn finish_turn(conn: &Connection, event_type: &str, detail: &Value, thread_id: &str, now: &str, sequence: i64) -> Result<()> {
    if is_turn_end_event(event_type)
        && let Some(turn) = detail.get("turnId").and_then(Value::as_str)
    {
        let status = match detail.get("status").and_then(Value::as_str) {
            Some(status) => status,
            None if event_type == "turn.interrupted-by-restart" => "interrupted",
            None => "completed",
        };
        conn.prepare_cached(
            "UPDATE projection_turns
             SET status = ?, completed_at = ?, last_event_sequence = ?
             WHERE thread_id = ? AND turn_id = ?",
        )?
        .execute(params![status, now, sequence, thread_id, turn])?;
    }
    Ok(())
}

/// `conversationRecoveryState`.
fn recovery_state(conn: &Connection, thread_id: &str, active_turn_id: Option<&str>) -> Result<Value> {
    let mut ids = Map::new();
    let mut statement = conn.prepare("SELECT turn_id, provider_session_id FROM projection_turns WHERE thread_id = ?")?;
    let rows = statement.query_map([thread_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
    for row in rows {
        let (turn, session) = row?;
        ids.insert(turn, session.map_or(Value::Null, Value::String));
    }
    if let Some(active) = active_turn_id
        && !ids.contains_key(active)
    {
        let session: Option<String> = conn
            .query_row(
                "SELECT id FROM projection_provider_sessions
           WHERE thread_id = ? AND state = 'active'
           ORDER BY created_at DESC, last_event_sequence DESC LIMIT 1",
                [thread_id],
                |r| r.get(0),
            )
            .optional()?;
        ids.insert(active.to_string(), session.map_or(Value::Null, Value::String));
    }
    Ok(json!({ "turnProviderSessionIds": Value::Object(ids) }))
}

/// `pruneConversationSnapshots`.
fn prune_conversation_snapshots(conn: &Connection, thread_id: &str, retained: i64) -> Result<()> {
    let superseded = "
    aggregate_type = 'thread' AND aggregate_id = ? AND sequence < ?
      AND (json_type(payload_json, '$.snapshot') = 'object'
        OR json_type(payload_json, '$.streamedMessage') = 'object')";
    conn.execute(
        &format!(
            "DELETE FROM projection_thread_activities
     WHERE thread_id = ? AND last_event_sequence IN (
       SELECT sequence FROM orchestration_events WHERE {superseded}
     )"
        ),
        params![thread_id, thread_id, retained],
    )?;
    let commands: Vec<String> = {
        let mut statement = conn.prepare(&format!("DELETE FROM orchestration_events WHERE {superseded} RETURNING command_id"))?;
        statement.query_map(params![thread_id, retained], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?
    };
    delete_receipts_of(conn, &commands)
}

pub(crate) fn event(thread_id: &str, event_type: &str, payload: &Value, occurred_at: Option<String>) -> Result<EventInput> {
    Ok(EventInput {
        aggregate_type: "thread".into(),
        aggregate_id: thread_id.into(),
        event_type: event_type.into(),
        payload_json: to_text(payload)?,
        occurred_at,
    })
}

// ---- persistConversation

/// Input: `{snapshot, eventType, payload, commandId, activityId, now}`. Returns the written snapshot with the new revision.
pub fn persist_conversation(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let written = &input["snapshot"];
    let Some(thread_id) = truthy(written, "threadId") else { return Ok(written.clone()) };
    let conn = db.connection();
    let (event_type, payload, now) = (text(input, "eventType").unwrap_or(""), &input["payload"], now_of(input));
    let mut snapshot = written.clone();
    let messages: Vec<Value> = written.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let messages = tm::without_deleted_messages(conn, thread_id, &messages)?;
    snapshot["messages"] = Value::Array(messages.clone());
    let active = snapshot.get("activeTurnId").cloned().unwrap_or(Value::Null);
    let recovery = recovery_state(conn, thread_id, active.as_str())?;
    let body = object(vec![("detail", payload.clone()), ("snapshot", snapshot.clone()), ("recovery", recovery)]);
    let command_id = text(input, "commandId").unwrap_or("");
    let outcome = db.dispatch(command_id, &[event(thread_id, event_type, &body, Some(now.clone()))?], |db, sequences| {
        let conn = db.connection();
        let sequence = sequences.first().copied().unwrap_or_else(|| snapshot["revision"].as_i64().unwrap_or(0));
        let agent_id = text(&snapshot, "agentId").unwrap_or("");
        let Some((agent, agent_json)) = agent_of(conn, agent_id)? else {
            return Err(err(format!("Unknown agent for conversation: {agent_id}")));
        };
        crate::roster::ensure_projection_of(conn, &agent_json, sequence)?;
        conn.execute(
            "UPDATE projection_threads
           SET active_turn_id = ?, updated_at = ?, last_event_sequence = ? WHERE thread_id = ?",
            params![active.as_str(), now, sequence, thread_id],
        )?;
        let kept: BTreeSet<&str> = messages.iter().filter_map(|m| text(m, "id")).collect();
        for id in tm::thread_message_ids(conn, thread_id)?.iter().filter(|id| !kept.contains(id.as_str())) {
            if stored_message(conn, thread_id, id)?.is_some_and(|(_, message)| message.is_none()) {
                continue;
            }
            conn.execute("DELETE FROM projection_attachments WHERE owner_kind = 'thread-message' AND owner_id = ?", [format!("{thread_id}:{id}")])?;
            conn.execute("DELETE FROM projection_thread_messages WHERE thread_id = ? AND message_id = ?", params![thread_id, id])?;
        }
        let (provider, model) = (text(&agent, "provider").unwrap_or(""), text(&agent, "model").unwrap_or(""));
        for (ordinal, message) in messages.iter().enumerate() {
            record_usage_message(db, text(&agent, "id").unwrap_or(""), message, provider, model)?;
            upsert_message(conn, thread_id, message, ordinal as i64, sequence)?;
            insert_attachments(conn, thread_id, message, sequence, true)?;
        }
        insert_activity(conn, text(input, "activityId").unwrap_or(""), thread_id, &activity_turn_id(event_type, payload, &active), event_type, payload, &now, sequence)?;
        if let Some(turn) = active.as_str() {
            running_turn(conn, turn, thread_id, &now, sequence)?;
        }
        finish_turn(conn, event_type, payload, thread_id, &now, sequence)?;
        tm::refresh_thread_order(conn, thread_id)?;
        prune_conversation_snapshots(conn, thread_id, sequence)?;
        Ok(json!({ "revision": sequence }))
    })?;
    snapshot["revision"] = json!(revision_of(outcome));
    Ok(snapshot)
}

// ---- persistStreamingMessage

fn streamed_key(thread_id: &str, event_type: &str, message_id: &str) -> String {
    serde_json::to_string(&[thread_id, event_type, message_id]).unwrap_or_default()
}

fn supersede_streamed(db: &CodeBotDb, thread_id: &str, message_id: &str, event_type: &str, retained: i64, remembered: Option<i64>) -> Result<()> {
    let conn = db.connection();
    let previous: Option<(i64, String)> = conn
        .prepare_cached(
            "SELECT e.sequence, e.command_id FROM projection_thread_messages m
         JOIN orchestration_events e ON e.sequence = m.last_event_sequence
         WHERE m.thread_id = ? AND m.message_id = ? AND e.aggregate_type = 'thread' AND e.aggregate_id = ?
           AND e.event_type = ? AND e.sequence < ? AND json_extract(e.payload_json, '$.streamedMessage.id') = ?",
        )?
        .query_row(params![thread_id, message_id, thread_id, event_type, retained, message_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let previous = match (previous, remembered) {
        (Some(found), _) => Some(found),
        (None, None) => None,
        (None, Some(sequence)) => conn
            .prepare_cached(
                "SELECT sequence, command_id FROM orchestration_events
               WHERE sequence = ? AND aggregate_type = 'thread' AND aggregate_id = ? AND event_type = ?
                 AND sequence < ? AND json_extract(payload_json, '$.streamedMessage.id') = ?",
            )?
            .query_row(params![sequence, thread_id, event_type, retained, message_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?,
    };
    if let Some((sequence, command)) = previous {
        conn.prepare_cached("DELETE FROM orchestration_events WHERE sequence = ?")?.execute([sequence])?;
        delete_receipts_of(conn, &[command])?;
    }
    Ok(())
}

/// Input: `{snapshot, messageId, eventType, detail, commandId, now}`. Returns the revision.
pub fn persist_streaming_message(db: &CodeBotDb, input: &Value) -> Result<i64> {
    let snapshot = &input["snapshot"];
    let conn = db.connection();
    let thread_id = truthy(snapshot, "threadId");
    let message_id = text(input, "messageId").unwrap_or("");
    if let Some(thread) = thread_id
        && tm::is_deleted_thread_message(conn, thread, message_id)?
    {
        return thread_revision(conn, thread);
    }
    let Some(thread_id) = thread_id else { return Ok(snapshot["revision"].as_i64().unwrap_or(0)) };
    let messages = snapshot.get("messages").and_then(Value::as_array);
    let Some(message) = messages.and_then(|m| m.iter().find(|c| text(c, "id") == Some(message_id) && !is_unreadable_line(c))) else {
        return thread_revision(conn, thread_id);
    };
    let (event_type, now) = (text(input, "eventType").unwrap_or(""), now_of(input));
    let active = snapshot.get("activeTurnId").cloned().unwrap_or(Value::Null);
    let detail = input.get("detail").filter(|d| !d.is_null()).cloned().unwrap_or_else(|| json!({}));
    let body = object(vec![("detail", detail), ("streamedMessage", message.clone()), ("activeTurnId", active.clone())]);
    let outcome = db.dispatch(text(input, "commandId").unwrap_or(""), &[event(thread_id, event_type, &body, Some(now.clone()))?], |db, sequences| {
        let conn = db.connection();
        let sequence = sequences.first().copied().unwrap_or_else(|| snapshot["revision"].as_i64().unwrap_or(0));
        let agent_id = text(snapshot, "agentId").unwrap_or("");
        let Some((agent, agent_json)) = agent_of(conn, agent_id)? else {
            return Err(err(format!("Unknown agent for conversation: {agent_id}")));
        };
        crate::roster::ensure_projection_of(conn, &agent_json, sequence)?;
        let key = streamed_key(thread_id, event_type, message_id);
        let remembered = db.streamed_events.borrow().get(&key);
        supersede_streamed(db, thread_id, message_id, event_type, sequence, remembered)?;
        db.streamed_events.borrow_mut().set(key, sequence);
        let id = vec![message_id.to_string()];
        let before = tm::read_order_inputs(conn, thread_id, &id)?;
        type Stored = (i64, Option<String>, String, Option<String>, String);
        let stored: Option<Stored> = conn
            .prepare_cached(
                "SELECT ordinal, turn_id, author, item_type, created_at FROM projection_thread_messages
         WHERE thread_id = ? AND message_id = ?",
            )?
            .query_row(params![thread_id, message_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .optional()?;
        let same_key = stored.as_ref().is_some_and(|(_, turn, author, item, created)| {
            turn.as_deref() == text(message, "turnId")
                && Some(author.as_str()) == text(message, "author")
                && item.as_deref() == text(message, "itemType")
                && Some(created.as_str()) == text(message, "createdAt")
        });
        if same_key {
            conn.prepare_cached(
                "UPDATE projection_thread_messages SET status = ?, message_json = ?, last_event_sequence = ?
               WHERE thread_id = ? AND message_id = ?",
            )?
            .execute(params![text(message, "status"), to_text(message)?, sequence, thread_id, message_id])?;
        } else {
            let ordinal = match &stored {
                Some((ordinal, ..)) => *ordinal,
                None => next_ordinal(conn, thread_id)?,
            };
            upsert_message(conn, thread_id, message, ordinal, sequence)?;
        }
        tm::refresh_changed_order(conn, thread_id, &before, &id)?;
        record_usage_message(db, text(&agent, "id").unwrap_or(""), message, text(&agent, "provider").unwrap_or(""), text(&agent, "model").unwrap_or(""))?;
        conn.prepare_cached(
            "UPDATE projection_threads
             SET active_turn_id = ?, updated_at = ?, last_event_sequence = ? WHERE thread_id = ?",
        )?
        .execute(params![active.as_str(), now, sequence, thread_id])?;
        Ok(json!({ "revision": sequence }))
    })?;
    Ok(revision_of(outcome))
}

/// `persistStreamingMessages`: one transaction, each input in its own savepoint; a failed input reports its error.
pub fn persist_streaming_messages(db: &CodeBotDb, inputs: &[Value]) -> Result<Value> {
    let conn = db.connection();
    crate::schema::with_transaction(conn, || {
        let mut results = Vec::new();
        for input in inputs {
            results.push(match persist_streaming_message(db, input) {
                Ok(revision) => json!({ "revision": revision }),
                Err(error) => {
                    if conn.is_autocommit() {
                        return Err(error);
                    }
                    json!({ "error": error.to_string() })
                }
            });
        }
        Ok(Value::Array(results))
    })
}

// ---- appendConversationMessage

/// Input: `{agentId, threadId, activeTurnId, message, eventType, detail, commandId, now}`.
pub fn append_conversation_message(db: &CodeBotDb, input: &Value) -> Result<i64> {
    let conn = db.connection();
    let (agent_id, thread_id, message) = (text(input, "agentId").unwrap_or(""), text(input, "threadId").unwrap_or(""), &input["message"]);
    let message_id = text(message, "id").unwrap_or("");
    if tm::is_deleted_thread_message(conn, thread_id, message_id)? {
        return thread_revision(conn, thread_id);
    }
    let event_type = text(input, "eventType").unwrap_or("");
    let active = input.get("activeTurnId").cloned().unwrap_or(Value::Null);
    let detail = input.get("detail").filter(|d| !d.is_null()).cloned().unwrap_or_else(|| json!({}));
    let created_at = text(message, "createdAt").unwrap_or("").to_string();
    let body = object(vec![("detail", detail.clone()), ("appendedMessage", message.clone()), ("activeTurnId", active.clone())]);
    let outcome = db.dispatch(text(input, "commandId").unwrap_or(""), &[event(thread_id, event_type, &body, Some(created_at.clone()))?], |db, sequences| {
        let conn = db.connection();
        let sequence = sequences.first().copied().unwrap_or(0);
        let found = agent_of(conn, agent_id)?;
        let Some((agent, agent_json)) = found.filter(|(a, _)| text(a, "threadId") == Some(thread_id)) else {
            return Err(err(format!("Unknown agent thread for conversation append: {agent_id}")));
        };
        crate::roster::ensure_projection_of(conn, &agent_json, sequence)?;
        let ordinal = next_ordinal(conn, thread_id)?;
        conn.execute(
            "INSERT INTO projection_thread_messages (
             thread_id, message_id, turn_id, author, status, item_type, created_at,
             ordinal, message_json, last_event_sequence
           ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                thread_id,
                message_id,
                text(message, "turnId"),
                text(message, "author"),
                text(message, "status"),
                text(message, "itemType"),
                created_at,
                ordinal,
                to_text(message)?,
                sequence
            ],
        )?;
        tm::refresh_changed_order(conn, thread_id, &Default::default(), &[message_id.to_string()])?;
        record_usage_message(db, text(&agent, "id").unwrap_or(""), message, text(&agent, "provider").unwrap_or(""), text(&agent, "model").unwrap_or(""))?;
        insert_attachments(conn, thread_id, message, sequence, false)?;
        conn.execute(
            "UPDATE projection_threads
           SET active_turn_id = ?, updated_at = ?, last_event_sequence = ? WHERE thread_id = ?",
            params![active.as_str(), created_at, sequence, thread_id],
        )?;
        let turn = text(message, "turnId").map_or_else(|| active.clone(), |t| Value::String(t.into()));
        insert_activity(conn, text(input, "activityId").unwrap_or(""), thread_id, &turn, event_type, &detail, &created_at, sequence)?;
        Ok(json!({ "revision": sequence }))
    })?;
    Ok(revision_of(outcome))
}

// ---- message merges (JS spread semantics: existing keys keep their position, new keys are appended)

/// `a ?? b`.
fn coalesce<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    a.filter(|v| !v.is_null()).or(b)
}

fn spread(target: &mut Map<String, Value>, source: &Value) {
    if let Value::Object(map) = source {
        for (key, value) in map {
            target.insert(key.clone(), value.clone());
        }
    }
}

/// `mergeLiveMessage(existing, updated)`.
pub fn merge_live_message(existing: &Value, updated: &Value) -> Value {
    let mut result = Map::new();
    spread(&mut result, existing);
    spread(&mut result, updated);
    result.insert("id".into(), existing["id"].clone());
    result.insert("author".into(), existing["author"].clone());
    let created = if updated.get("delivery").is_some_and(|d| !d.is_null()) { updated.get("createdAt") } else { existing.get("createdAt") };
    if let Some(created) = created {
        result.insert("createdAt".into(), created.clone());
    }
    if let Some(turn) = coalesce(updated.get("turnId"), existing.get("turnId")) {
        result.insert("turnId".into(), turn.clone());
    }
    Value::Object(result)
}

static PIXEL_SIZE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[\s\x{FEFF}]*([0-9]{1,5})[\s\x{FEFF}]*[×xX][\s\x{FEFF}]*([0-9]{1,5})[\s\x{FEFF}]*$").expect("regex"));

fn has_pixel_size(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).and_then(|s| PIXEL_SIZE.captures(s)).is_some_and(|c| {
        let n = |i: usize| c[i].parse::<u32>().unwrap_or(0);
        n(1) > 0 && n(2) > 0
    })
}

/// `mergeImageGenerationInfo` (also used by the agent host's `mergeConversationSnapshots`).
pub fn merge_image_generation(stored: Option<&Value>, update: Option<&Value>) -> Option<Value> {
    let (Some(stored), Some(update)) = (stored.filter(|v| !v.is_null()), update.filter(|v| !v.is_null())) else {
        return update.or(stored).filter(|v| !v.is_null()).cloned();
    };
    let keep_size = has_pixel_size(stored.get("resolution")) && !has_pixel_size(update.get("resolution"));
    let mut result = Map::new();
    spread(&mut result, update);
    if update.get("prompt").is_none()
        && let Some(prompt) = stored.get("prompt")
    {
        result.insert("prompt".into(), prompt.clone());
    }
    if keep_size {
        for key in ["resolution", "aspectRatio"] {
            if let Some(value) = stored.get(key) {
                result.insert(key.into(), value.clone());
            }
        }
    }
    Some(Value::Object(result))
}

fn has_items(value: Option<&Value>) -> bool {
    value.and_then(Value::as_array).is_some_and(|a| !a.is_empty())
}

/// `keptUnsavedImage`: the keys to spread over the merged message.
fn kept_unsaved_image(existing: &Value, imported: &Value, image: Option<&Value>) -> Map<String, Value> {
    let mut kept = Map::new();
    let status = text(existing, "status");
    if text(existing, "itemType") != Some("image_generation")
        || !matches!(status, Some("failed" | "interrupted"))
        || has_items(existing.get("attachments"))
        || has_items(imported.get("attachments"))
    {
        return kept;
    }
    kept.insert("status".into(), existing["status"].clone());
    let stored = existing.get("imageGeneration").filter(|v| !v.is_null());
    if let Some(error) = stored.and_then(|s| s.get("error")) {
        let mut base = Map::new();
        spread(&mut base, image.or(stored).unwrap_or(&Value::Null));
        base.insert("error".into(), error.clone());
        kept.insert("imageGeneration".into(), Value::Object(base));
    }
    kept
}

fn merge_values(existing: Option<&Value>, imported: Option<&Value>, key: impl Fn(&Value) -> String) -> Option<Value> {
    if existing.is_none() && imported.is_none() {
        return None;
    }
    let mut order: Vec<String> = Vec::new();
    let mut values: std::collections::HashMap<String, Value> = Default::default();
    for value in existing.and_then(Value::as_array).into_iter().flatten().chain(imported.and_then(Value::as_array).into_iter().flatten()) {
        let k = key(value);
        if !values.contains_key(&k) {
            order.push(k.clone());
        }
        values.insert(k, value.clone());
    }
    Some(Value::Array(order.iter().map(|k| values[k].clone()).collect()))
}

/// `mergeImportedMessage(existing, imported)`.
pub fn merge_imported_message(existing: &Value, imported: &Value) -> Value {
    let attachments = merge_values(existing.get("attachments"), imported.get("attachments"), |v| text(v, "id").unwrap_or("").to_string());
    let reactions = merge_values(existing.get("reactions"), imported.get("reactions"), |v| serde_json::to_string(v).unwrap_or_default());
    let image = merge_image_generation(existing.get("imageGeneration"), imported.get("imageGeneration"));
    let mut result = Map::new();
    spread(&mut result, existing);
    spread(&mut result, imported);
    result.insert("id".into(), existing["id"].clone());
    result.insert("author".into(), existing["author"].clone());
    result.insert("createdAt".into(), existing["createdAt"].clone());
    if let Some(turn) = coalesce(existing.get("turnId"), imported.get("turnId")) {
        result.insert("turnId".into(), turn.clone());
    }
    if let Some(v) = attachments {
        result.insert("attachments".into(), v);
    }
    if let Some(v) = reactions {
        result.insert("reactions".into(), v);
    }
    for key in ["delivery", "exchange", "senderMember"] {
        if imported.get(key).is_none()
            && let Some(old) = existing.get(key).filter(|v| !v.is_null() && v.as_bool() != Some(false))
        {
            result.insert(key.into(), old.clone());
        }
    }
    if let Some(v) = &image {
        result.insert("imageGeneration".into(), v.clone());
    }
    for (key, value) in kept_unsaved_image(existing, imported, image.as_ref()) {
        result.insert(key, value);
    }
    Value::Object(result)
}

fn without_queue_positions(message: &Value) -> Value {
    let mut result = message.clone();
    if let Some(Value::Object(delivery)) = result.get_mut("delivery") {
        delivery.insert("position".into(), Value::Null);
    }
    if let Some(Value::Object(exchange)) = result.get_mut("exchange")
        && let Some(Value::Array(items)) = exchange.get_mut("deliveries")
    {
        for item in items {
            if let Value::Object(map) = item {
                map.insert("position".into(), Value::Null);
            }
        }
    }
    result
}

fn stored_message(conn: &Connection, thread_id: &str, message_id: &str) -> Result<Option<(i64, Option<Value>)>> {
    let row: Option<(i64, String)> = conn
        .prepare_cached("SELECT ordinal, message_json FROM projection_thread_messages WHERE thread_id = ? AND message_id = ?")?
        .query_row(params![thread_id, message_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    row.map(|(ordinal, json)| {
        Ok((ordinal, readable_message(thread_id, message_id, &json)))
    })
    .transpose()
}

/// `changedConversationMessages(threadId, written)`.
pub fn changed_conversation_messages(db: &CodeBotDb, thread_id: &str, written: &[Value]) -> Result<Vec<Value>> {
    let conn = db.connection();
    let messages = tm::without_deleted_messages(conn, thread_id, written)?;
    let mut out = Vec::new();
    for message in messages {
        let id = text(&message, "id").unwrap_or("");
        let stored = stored_message(conn, thread_id, id)?.and_then(|(_, existing)| existing);
        match stored {
            None => out.push(message),
            Some(existing) => {
                let merged = without_queue_positions(&merge_live_message(&existing, &message));
                if merged != without_queue_positions(&existing) {
                    out.push(message);
                }
            }
        }
    }
    Ok(out)
}

// ---- persistConversationChanges

pub static GENERATED_UPDATE_COMMAND: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^conversation:conversation\.snapshot-updated:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").expect("regex")
});

fn update_activity_id(sequence: i64) -> String {
    format!("{CONVERSATION_UPDATED}:{sequence}")
}

fn replaced_update(previous: &Value, changed: &[Value], active: &Value) -> bool {
    if !previous.is_object() || previous.get("activeTurnId") != Some(active) {
        return false;
    }
    if !previous.get("removedMessageIds").and_then(Value::as_array).is_some_and(|r| r.is_empty()) {
        return false;
    }
    let Some(messages) = previous.get("changedMessages").and_then(Value::as_array) else { return false };
    if messages.len() > changed.len() {
        return false;
    }
    messages.iter().enumerate().all(|(index, message)| {
        let next = &changed[index];
        let (Some(old), Some(new)) = (message.as_object(), next.as_object()) else { return false };
        if old.get("id") != new.get("id") || old.get("author") != new.get("author") {
            return false;
        }
        if new.get("delivery").is_none() && old.get("createdAt") != new.get("createdAt") {
            return false;
        }
        old.keys().all(|key| new.contains_key(key))
    })
}

fn supersede_previous_update(conn: &Connection, thread_id: &str, sequence: i64, changed: &[Value], active: &Value) -> Result<()> {
    let previous: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT sequence, command_id, event_type FROM orchestration_events
         WHERE aggregate_type = 'thread' AND aggregate_id = ? AND sequence < ?
         ORDER BY sequence DESC LIMIT 1",
            params![thread_id, sequence],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((previous_sequence, command_id, event_type)) = previous else { return Ok(()) };
    if event_type != CONVERSATION_UPDATED || !GENERATED_UPDATE_COMMAND.is_match(&command_id) {
        return Ok(());
    }
    let payload: Option<String> = conn.query_row("SELECT payload_json FROM orchestration_events WHERE sequence = ?", [previous_sequence], |r| r.get(0)).optional()?;
    let Some(payload) = payload else { return Ok(()) };
    let parsed = parse_stored(&payload)?;
    if !replaced_update(&parsed, changed, active) {
        return Ok(());
    }
    conn.execute("DELETE FROM projection_thread_activities WHERE activity_id = ?", [update_activity_id(previous_sequence)])?;
    conn.execute("DELETE FROM orchestration_events WHERE sequence = ?", [previous_sequence])?;
    delete_receipts_of(conn, &[command_id])
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect()
}

/// Input: `{agentId, threadId, activeTurnId, changedMessages, removedMessageIds, eventType, detail, commandId,
/// commandIdGiven, deletedMessageIds, activityId, now}`.
pub fn persist_conversation_changes(db: &CodeBotDb, input: &Value) -> Result<i64> {
    let conn = db.connection();
    let (agent_id, thread_id, event_type, now) =
        (text(input, "agentId").unwrap_or(""), text(input, "threadId").unwrap_or(""), text(input, "eventType").unwrap_or(""), now_of(input));
    let active = input.get("activeTurnId").cloned().unwrap_or(Value::Null);
    let deleted_in = string_list(input.get("deletedMessageIds"));
    let mut removed: Vec<String> = Vec::new();
    for id in string_list(input.get("removedMessageIds")).into_iter().chain(deleted_in.iter().cloned()) {
        if !removed.contains(&id) {
            removed.push(id);
        }
    }
    let mut deleted: BTreeSet<String> = tm::deleted_thread_message_ids(conn, thread_id)?.into_iter().collect();
    deleted.extend(deleted_in.iter().cloned());
    let changed: Vec<Value> = input
        .get("changedMessages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|m| !is_unreadable_line(m) && !text(m, "id").is_some_and(|id| deleted.contains(id)))
        .cloned()
        .collect();
    let detail = input.get("detail").filter(|d| !d.is_null()).cloned().unwrap_or_else(|| json!({}));
    let body = object(vec![
        ("detail", detail.clone()),
        ("changedMessages", Value::Array(changed.clone())),
        ("removedMessageIds", json!(removed)),
        ("activeTurnId", active.clone()),
    ]);
    let outcome = db.dispatch(text(input, "commandId").unwrap_or(""), &[event(thread_id, event_type, &body, Some(now.clone()))?], |db, sequences| {
        let conn = db.connection();
        let sequence = sequences.first().copied().unwrap_or(0);
        let found = agent_of(conn, agent_id)?;
        let owner: Option<String> = conn.query_row("SELECT agent_id FROM projection_threads WHERE thread_id = ?", [thread_id], |r| r.get(0)).optional()?;
        let valid = found.as_ref().is_some_and(|(agent, _)| match &owner {
            Some(owner) => Some(owner.as_str()) == text(agent, "id"),
            None => text(agent, "threadId") == Some(thread_id),
        });
        let (Some((agent, agent_json)), true) = (found, valid) else {
            return Err(err(format!("Unknown agent for conversation changes: {agent_id}")));
        };
        if owner.is_none() {
            crate::roster::ensure_projection_of(conn, &agent_json, sequence)?;
        }
        let written: Vec<String> = changed.iter().filter_map(|m| text(m, "id").map(str::to_string)).chain(removed.iter().cloned()).collect();
        let before = tm::read_order_inputs(conn, thread_id, &written)?;
        let mut append_ordinal: Option<i64> = None;
        let (provider, model) = (text(&agent, "provider").unwrap_or(""), text(&agent, "model").unwrap_or(""));
        for imported in &changed {
            let id = text(imported, "id").unwrap_or("");
            let stored = stored_message(conn, thread_id, id)?;
            let message = match stored.as_ref().and_then(|(_, existing)| existing.as_ref()) {
                Some(existing) => merge_live_message(existing, imported),
                None => imported.clone(),
            };
            let ordinal = match &stored {
                Some((ordinal, _)) => *ordinal,
                None => {
                    let next = match append_ordinal {
                        Some(next) => next,
                        None => next_ordinal(conn, thread_id)?,
                    };
                    append_ordinal = Some(next + 1);
                    next
                }
            };
            upsert_message(conn, thread_id, &message, ordinal, sequence)?;
            record_usage_message(db, text(&agent, "id").unwrap_or(""), &message, provider, model)?;
            let mid = text(&message, "id").unwrap_or("");
            conn.execute("DELETE FROM projection_attachments WHERE owner_kind = 'thread-message' AND owner_id = ?", [format!("{thread_id}:{mid}")])?;
            insert_attachments(conn, thread_id, &message, sequence, true)?;
        }
        for id in &deleted_in {
            tm::record_deleted_thread_message(conn, thread_id, id, &now)?;
        }
        for id in &removed {
            conn.execute("DELETE FROM projection_attachments WHERE owner_kind = 'thread-message' AND owner_id = ?", [format!("{thread_id}:{id}")])?;
            conn.execute("DELETE FROM projection_thread_messages WHERE thread_id = ? AND message_id = ?", params![thread_id, id])?;
        }
        tm::refresh_changed_order(conn, thread_id, &before, &written)?;
        conn.execute(
            "UPDATE projection_threads
           SET active_turn_id = ?, updated_at = ?, last_event_sequence = ? WHERE thread_id = ?",
            params![active.as_str(), now, sequence, thread_id],
        )?;
        if let Some(turn) = active.as_str() {
            running_turn(conn, turn, thread_id, &now, sequence)?;
        }
        finish_turn(conn, event_type, &detail, thread_id, &now, sequence)?;
        if event_type == "turn.interrupted-by-restart" {
            conn.execute(
                "UPDATE projection_turns
             SET status = 'interrupted', completed_at = COALESCE(completed_at, ?), last_event_sequence = ?
             WHERE thread_id = ? AND status = 'running'",
                params![now, sequence, thread_id],
            )?;
        }
        let activity_id = if event_type == CONVERSATION_UPDATED { update_activity_id(sequence) } else { text(input, "activityId").unwrap_or("").to_string() };
        insert_activity(conn, &activity_id, thread_id, &activity_turn_id(event_type, &detail, &active), event_type, &detail, &now, sequence)?;
        if event_type == CONVERSATION_UPDATED && !input.get("commandIdGiven").and_then(Value::as_bool).unwrap_or(false) {
            supersede_previous_update(conn, thread_id, sequence, &changed, &active)?;
        }
        Ok(json!({ "revision": sequence }))
    })?;
    Ok(revision_of(outcome))
}

// ---- deleteThreadHistory

/// Input: `{agentId, threadId, commandId, now}`. Returns the new sequence.
pub fn delete_thread_history(db: &CodeBotDb, input: &Value) -> Result<i64> {
    let (agent_id, thread_id, now) = (text(input, "agentId").unwrap_or(""), text(input, "threadId").unwrap_or(""), now_of(input));
    let event_type = "conversation.history-deleted";
    let body = object(vec![
        ("detail", json!({})),
        ("changedMessages", json!([])),
        ("removedMessageIds", json!([])),
        ("activeTurnId", Value::Null),
    ]);
    let outcome = db.dispatch(text(input, "commandId").unwrap_or(""), &[event(thread_id, event_type, &body, Some(now.clone()))?], |db, sequences| {
        let conn = db.connection();
        let sequence = sequences.first().copied().unwrap_or(0);
        let owner: Option<String> = conn.query_row("SELECT agent_id FROM projection_threads WHERE thread_id = ?", [thread_id], |r| r.get(0)).optional()?;
        if owner.as_deref() != Some(agent_id) {
            return Err(err(format!("Unknown agent for conversation changes: {agent_id}")));
        }
        tm::record_deleted_thread_history(conn, thread_id, &now)?;
        conn.execute(
            "DELETE FROM projection_attachments WHERE owner_kind = 'thread-message' AND owner_id >= ? AND owner_id < ?",
            params![format!("{thread_id}:"), format!("{thread_id};")],
        )?;
        conn.execute("DELETE FROM projection_thread_messages WHERE thread_id = ?", [thread_id])?;
        conn.execute("DELETE FROM projection_thread_summaries WHERE thread_id = ?", [thread_id])?;
        crate::thread_rewinds::delete_of_thread(conn, thread_id)?;
        let summary_events = "FROM orchestration_events WHERE aggregate_type = 'thread' AND aggregate_id = ? AND event_type = 'thread.summary-created'";
        let commands: Vec<String> = {
            let mut statement = conn.prepare(&format!("SELECT DISTINCT command_id {summary_events}"))?;
            statement.query_map([thread_id], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?
        };
        conn.execute(
            &format!("DELETE FROM projection_thread_activities WHERE thread_id = ? AND last_event_sequence IN (SELECT sequence {summary_events})"),
            params![thread_id, thread_id],
        )?;
        conn.execute(&format!("DELETE {summary_events}"), [thread_id])?;
        delete_receipts_of(conn, &commands)?;
        conn.execute("UPDATE projection_threads SET updated_at = ?, last_event_sequence = ? WHERE thread_id = ?", params![now, sequence, thread_id])?;
        Ok(json!(sequence))
    })?;
    Ok(match outcome {
        DispatchOutcome::Done(v) | DispatchOutcome::Replayed(v) => v.as_i64().unwrap_or(0),
    })
}

// ---- upsertProviderHistoryMessage

/// Input: `{agentId, threadId, activeTurnId (absent = undefined), message, eventType, detail, commandId, activityId, now}`.
pub fn upsert_provider_history_message(db: &CodeBotDb, input: &Value) -> Result<i64> {
    let conn = db.connection();
    let (agent_id, thread_id, message) = (text(input, "agentId").unwrap_or(""), text(input, "threadId").unwrap_or(""), &input["message"]);
    let message_id = text(message, "id").unwrap_or("");
    let event_type = text(input, "eventType").unwrap_or("provider-history.message-imported");
    if tm::is_deleted_thread_message(conn, thread_id, message_id)? {
        return thread_revision(conn, thread_id);
    }
    let active_given = input.get("activeTurnId").is_some();
    if !active_given
        && let Some((_, Some(existing))) = stored_message(conn, thread_id, message_id)?
        && to_text(&merge_imported_message(&existing, message))? == to_text(&existing)?
    {
        return thread_revision(conn, thread_id);
    }
    let now = now_of(input);
    let created_at = text(message, "createdAt").unwrap_or("").to_string();
    let detail = input.get("detail").filter(|d| !d.is_null()).cloned().unwrap_or_else(|| json!({}));
    let mut pairs = vec![("detail", detail.clone()), ("importedMessage", message.clone())];
    if active_given {
        pairs.push(("activeTurnId", input["activeTurnId"].clone()));
    }
    let body = object(pairs);
    let outcome = db.dispatch(text(input, "commandId").unwrap_or(""), &[event(thread_id, event_type, &body, Some(created_at.clone()))?], |db, sequences| {
        let conn = db.connection();
        let sequence = sequences.first().copied().unwrap_or(0);
        let Some((agent, agent_json)) = agent_of(conn, agent_id)? else {
            return Err(err(format!("Unknown agent thread for provider history: {agent_id}")));
        };
        let owner: Option<String> = conn.query_row("SELECT agent_id FROM projection_threads WHERE thread_id = ?", [thread_id], |r| r.get(0)).optional()?;
        match owner {
            Some(owner) if Some(owner.as_str()) != text(&agent, "id") => {
                return Err(err(format!("Provider history thread belongs to another agent: {thread_id}")));
            }
            Some(_) => {}
            None => {
                if text(&agent, "threadId") != Some(thread_id) {
                    return Err(err(format!("Unknown provider history thread: {thread_id}")));
                }
                crate::roster::ensure_projection_of(conn, &agent_json, sequence)?;
            }
        }
        let stored = stored_message(conn, thread_id, message_id)?;
        let merged = match stored.as_ref().and_then(|(_, existing)| existing.as_ref()) {
            Some(existing) => merge_imported_message(existing, message),
            None => message.clone(),
        };
        let id = vec![text(&merged, "id").unwrap_or("").to_string()];
        let before = tm::read_order_inputs(conn, thread_id, &id)?;
        let ordinal = match &stored {
            Some((ordinal, _)) => *ordinal,
            None => next_ordinal(conn, thread_id)?,
        };
        upsert_message(conn, thread_id, &merged, ordinal, sequence)?;
        tm::refresh_changed_order(conn, thread_id, &before, &id)?;
        record_usage_message(db, text(&agent, "id").unwrap_or(""), &merged, text(&agent, "provider").unwrap_or(""), text(&agent, "model").unwrap_or(""))?;
        insert_attachments(conn, thread_id, &merged, sequence, true)?;
        if active_given {
            conn.execute(
                "UPDATE projection_threads
             SET active_turn_id = ?, updated_at = ?, last_event_sequence = ? WHERE thread_id = ?",
                params![input["activeTurnId"].as_str(), now, sequence, thread_id],
            )?;
        } else {
            conn.execute("UPDATE projection_threads SET updated_at = ?, last_event_sequence = ? WHERE thread_id = ?", params![now, sequence, thread_id])?;
        }
        let turn = coalesce(merged.get("turnId"), input.get("activeTurnId")).cloned().unwrap_or(Value::Null);
        insert_activity(conn, text(input, "activityId").unwrap_or(""), thread_id, &turn, event_type, &detail, &created_at, sequence)?;
        Ok(json!({ "revision": sequence }))
    })?;
    Ok(revision_of(outcome))
}
