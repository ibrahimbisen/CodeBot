//! Thread tables, piece 2 (WIP, not routed from TypeScript yet): message order keys, pinned messages and
//! deleted messages. Ports of `database/thread-message-order.ts`, `pinned-thread-messages.ts` and
//! `deleted-thread-messages.ts`. They take a plain `Connection`; the caller owns the transaction (in the final
//! design the whole conversation-writer transaction is one Rust endpoint, so nothing here opens its own).
//!
//! Stored JSON is rewritten with `serde_json` (`preserve_order`), which keeps the key order `JSON.stringify` gave.

use crate::line_json::parse_stored;
use crate::schema::Result;
use crate::unreadable_messages::{StoredMessage, is_unreadable_line};
use rusqlite::{Connection, OptionalExtension, named_params, params};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

const ROLE_RANK_SQL: &str = "CASE
      WHEN author = 'user' THEN 0
      WHEN author = 'assistant' THEN CASE WHEN item_type IN ('commentary', 'plan') THEN 1 ELSE 3 END
      WHEN json_extract(message_json, '$.exchange.direction') = 'incoming' THEN 0
      ELSE 2
    END";

const STEERED_SQL: &str = "json_extract(message_json, '$.steered') IS 1";

fn refresh_order_sql(filter: &str) -> String {
    format!(
        "WITH ranked AS (
  SELECT message_id, created_at, ordinal, NULLIF(turn_id, '') AS turn, {ROLE_RANK_SQL} AS role_rank,
    {STEERED_SQL} AS steered, item_type = 'question_prompt' AS question
  FROM projection_thread_messages WHERE thread_id = $thread {filter}
), steers AS (
  SELECT *, role_rank = 0 AND created_at > CASE WHEN steered THEN MIN(created_at) OVER (PARTITION BY turn)
    ELSE MIN(CASE WHEN question THEN created_at END) OVER (PARTITION BY turn) END AS late_steer
  FROM ranked
), keyed AS (
  SELECT message_id,
    CASE WHEN turn IS NULL THEN created_at ELSE MIN(created_at) OVER turn_by_time END AS group_start,
    CASE WHEN turn IS NULL THEN ordinal ELSE FIRST_VALUE(ordinal) OVER turn_by_time END AS group_first,
    CASE WHEN turn IS NULL THEN 'message:' || message_id ELSE 'turn:' || turn END AS group_id,
    CASE WHEN turn IS NULL THEN 0
      WHEN SUM(role_rank = 0) OVER turn_by_time >= 2 OR SUM(late_steer) OVER turn_by_time >= 1 THEN 4
      ELSE role_rank END AS turn_rank
  FROM steers
  WINDOW turn_by_time AS (PARTITION BY turn ORDER BY created_at, ordinal)
)
UPDATE projection_thread_messages AS message
SET group_start = keyed.group_start, group_first = keyed.group_first,
  group_id = keyed.group_id, turn_rank = keyed.turn_rank
FROM keyed
WHERE message.thread_id = $thread AND message.message_id = keyed.message_id
  AND (message.group_start, message.group_first, message.group_id, message.turn_rank)
    IS NOT (keyed.group_start, keyed.group_first, keyed.group_id, keyed.turn_rank)"
    )
}

/// `refreshThreadOrder`.
pub fn refresh_thread_order(conn: &Connection, thread_id: &str) -> Result<()> {
    conn.prepare_cached(&refresh_order_sql(""))?.execute(named_params! { "$thread": thread_id })?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageOrderInputs {
    pub turn: Option<String>,
    pub inputs: String,
    pub keyed: bool,
}

/// `readOrderInputs`.
pub fn read_order_inputs(conn: &Connection, thread_id: &str, message_ids: &[String]) -> Result<HashMap<String, MessageOrderInputs>> {
    let mut read = conn.prepare_cached(&format!(
        "SELECT NULLIF(turn_id, '') AS turn,
       created_at || char(0) || ordinal || char(0) || ({ROLE_RANK_SQL}) || char(0) || ({STEERED_SQL}) AS inputs,
       group_id IS NOT NULL AS keyed
     FROM projection_thread_messages WHERE thread_id = ? AND message_id = ?"
    ))?;
    let mut result = HashMap::new();
    for id in message_ids.iter().collect::<BTreeSet<_>>() {
        let row = read
            .query_row(params![thread_id, id], |row| {
                Ok(MessageOrderInputs { turn: row.get(0)?, inputs: row.get(1)?, keyed: row.get::<_, i64>(2)? == 1 })
            })
            .optional()?;
        if let Some(row) = row {
            result.insert(id.clone(), row);
        }
    }
    Ok(result)
}

/// `refreshChangedOrder`: re-key only the turns and single messages whose order inputs changed.
pub fn refresh_changed_order(
    conn: &Connection,
    thread_id: &str,
    before: &HashMap<String, MessageOrderInputs>,
    message_ids: &[String],
) -> Result<()> {
    let after = read_order_inputs(conn, thread_id, message_ids)?;
    let mut turns: BTreeSet<String> = BTreeSet::new();
    let mut singles: BTreeSet<String> = BTreeSet::new();
    for id in message_ids.iter().collect::<BTreeSet<_>>() {
        let previous = before.get(id);
        let current = after.get(id);
        if let (Some(p), Some(c)) = (previous, current)
            && c.keyed
            && p.inputs == c.inputs
            && p.turn == c.turn
        {
            continue;
        }
        if let Some(turn) = previous.and_then(|p| p.turn.clone()) {
            turns.insert(turn);
        }
        match current {
            Some(c) if c.turn.is_some() => {
                turns.insert(c.turn.clone().unwrap_or_default());
            }
            Some(_) => {
                singles.insert(id.clone());
            }
            None => {}
        }
    }
    if !turns.is_empty() {
        let mut refresh = conn.prepare_cached(&refresh_order_sql("AND turn_id = $key"))?;
        for turn in &turns {
            refresh.execute(named_params! { "$thread": thread_id, "$key": turn })?;
        }
    }
    if !singles.is_empty() {
        let mut refresh = conn.prepare_cached(&refresh_order_sql("AND message_id = $key"))?;
        for id in &singles {
            refresh.execute(named_params! { "$thread": thread_id, "$key": id })?;
        }
    }
    Ok(())
}

// ---- stored message decoding (`database-rows.ts` decodeConversationMessageJson, `legacy-conversation-message.ts`)

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn is_identifier(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|s| !s.is_empty() && js_len(s) <= 128)
}

/// `isAttachmentSummary` (packages/contracts/src/ipc-attachments.ts).
pub fn is_conversation_attachment(value: &Value) -> bool {
    let Some(map) = value.as_object() else { return false };
    let bounded = |key: &str, max: usize| map.get(key).and_then(Value::as_str).is_some_and(|s| js_len(s) <= max);
    is_identifier(map.get("id"))
        && bounded("name", 255)
        && map.get("size").and_then(Value::as_f64).is_some_and(|n| n.is_finite() && n >= 0.0)
        && matches!(map.get("kind").and_then(Value::as_str), Some("image" | "file"))
        && bounded("mimeType", 255)
        && matches!(map.get("previewKind").and_then(Value::as_str), Some("image" | "pdf" | "text" | "none"))
        && map.get("previewUrl").is_some_and(|v| v.is_null() || v.as_str().is_some_and(|s| js_len(s) <= 2048))
}

/// `isConversationMessage`, fully ported in `validators.rs`.
fn is_conversation_message(value: &Value) -> bool {
    crate::validators::is_conversation_message(value)
}

fn legacy_key(key: &str) -> &str {
    match key {
        "botId" => "agentId",
        "recipientBotId" => "recipientAgentId",
        "recipientBotIds" => "recipientAgentIds",
        "senderBotId" => "senderAgentId",
        other => other,
    }
}

fn to_current_keys(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(to_current_keys).collect()),
        Value::Object(map) => {
            let mut result = Map::new();
            for (key, entry) in map {
                let current = legacy_key(key);
                if current != key && map.get(current).is_some() {
                    continue;
                }
                let converted = if key == "kind" && entry == "bot" { Value::String("agent".into()) } else { to_current_keys(entry) };
                result.insert(current.to_string(), converted);
            }
            Value::Object(result)
        }
        other => other.clone(),
    }
}

fn routine_name_in_limit(name: &str) -> String {
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() <= 80 {
        return name.to_string();
    }
    let mut cut = 80;
    if (0xd800..=0xdbff).contains(&units[cut - 1]) {
        cut -= 1;
    }
    String::from_utf16_lossy(&units[..cut])
}

/// `currentConversationMessage`: a valid current message, or the legacy-key conversion of a stored one.
pub fn current_conversation_message(value: &Value) -> Option<Value> {
    if value.as_object().is_some_and(|m| !m.contains_key("senderBotId")) && is_conversation_message(value) {
        return Some(value.clone());
    }
    let mut current = to_current_keys(value);
    if let Value::Object(map) = &mut current {
        if map.get("replyToMessageId").is_some_and(|v| v == "") {
            map.insert("replyToMessageId".into(), Value::Null);
        }
        if let Some(Value::Object(exchange)) = map.get_mut("exchange")
            && exchange.get("replyToMessageId").is_some_and(|v| v == "")
        {
            exchange.insert("replyToMessageId".into(), Value::Null);
        }
        if let Some(Value::Object(routine)) = map.get_mut("routine")
            && let Some(name) = routine.get("name").and_then(Value::as_str).map(routine_name_in_limit)
        {
            routine.insert("name".into(), Value::String(name));
        }
        if map.get("trace").is_some_and(|trace| !crate::validators::is_conversation_turn_trace(Some(trace))) {
            map.shift_remove("trace");
        }
    }
    is_conversation_message(&current).then_some(current)
}

// ---- pinned messages

pub fn pinned_thread_messages(conn: &Connection, thread_ids: &[String], limit: i64) -> Result<Vec<Value>> {
    if thread_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(thread_ids).map_err(|e| crate::schema::DbError::Message(e.to_string()))?;
    let mut statement = conn.prepare(&format!(
        "SELECT pins.pinned_at, pins.pinned_by_kind, pins.pinned_by_id, pins.pinned_by_name, {}
         FROM projection_pinned_thread_messages AS pins
         JOIN projection_thread_messages AS message
           ON message.thread_id = pins.thread_id AND message.message_id = pins.message_id
         WHERE pins.thread_id IN (SELECT value FROM json_each(?))
         ORDER BY pins.pinned_at DESC, pins.rowid DESC
         LIMIT ?",
        StoredMessage::COLUMNS
    ))?;
    let rows = statement.query_map(params![ids, limit], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            StoredMessage::from_columns(row, 4)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (pinned_at, kind, id, name, message) = row?;
        let mut item = Map::new();
        item.insert("threadId".into(), Value::String(message.thread_id.clone()));
        item.insert("message".into(), message.shown());
        item.insert("pinnedAt".into(), Value::String(pinned_at));
        item.insert("pinnedBy".into(), pinner(&kind, id, name));
        out.push(Value::Object(item));
    }
    Ok(out)
}

fn pinner(kind: &str, id: Option<String>, name: Option<String>) -> Value {
    if kind == "agent"
        && let Some(id) = &id
    {
        return serde_json::json!({ "kind": "agent", "agentId": id });
    }
    match (id, name) {
        (Some(id), Some(name)) => serde_json::json!({ "kind": "person", "sender": { "id": id, "name": name } }),
        _ => serde_json::json!({ "kind": "person", "sender": null }),
    }
}

pub fn pinned_thread_message_count(conn: &Connection, thread_id: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) AS pins
         FROM projection_pinned_thread_messages AS pins
         JOIN projection_thread_messages AS messages
           ON messages.thread_id = pins.thread_id AND messages.message_id = pins.message_id
         WHERE pins.thread_id = ?",
        [thread_id],
        |row| row.get(0),
    )?)
}

pub fn thread_message_pinner(conn: &Connection, thread_id: &str, message_id: &str) -> Result<Option<Value>> {
    Ok(conn
        .query_row(
            "SELECT pinned_by_kind, pinned_by_id, pinned_by_name FROM projection_pinned_thread_messages
         WHERE thread_id = ? AND message_id = ?",
            params![thread_id, message_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?)),
        )
        .optional()?
        .map(|(kind, id, name)| pinner(&kind, id, name)))
}

/// `pinThreadMessage`; `pinned_by` is `{kind:"agent",agentId}` or `{kind:"person",sender:{id,name}|null}`.
pub fn pin_thread_message(conn: &Connection, thread_id: &str, message_id: &str, pinned_at: &str, pinned_by: &Value) -> Result<()> {
    let kind = pinned_by.get("kind").and_then(Value::as_str).unwrap_or("person");
    let (id, name): (Option<String>, Option<String>) = if kind == "agent" {
        (pinned_by.get("agentId").and_then(Value::as_str).map(str::to_string), None)
    } else {
        let sender = pinned_by.get("sender").filter(|s| s.is_object());
        (
            sender.and_then(|s| s.get("id")).and_then(Value::as_str).map(str::to_string),
            sender.and_then(|s| s.get("name")).and_then(Value::as_str).map(str::to_string),
        )
    };
    conn.execute(
        "INSERT OR IGNORE INTO projection_pinned_thread_messages
       (thread_id, message_id, pinned_at, pinned_by_kind, pinned_by_id, pinned_by_name)
     VALUES (?, ?, ?, ?, ?, ?)",
        params![thread_id, message_id, pinned_at, kind, id, name],
    )?;
    Ok(())
}

pub fn unpin_thread_message(conn: &Connection, thread_id: &str, message_id: &str) -> Result<()> {
    conn.execute("DELETE FROM projection_pinned_thread_messages WHERE thread_id = ? AND message_id = ?", params![thread_id, message_id])?;
    Ok(())
}

pub fn unpin_thread_history(conn: &Connection, thread_id: &str) -> Result<()> {
    conn.execute("DELETE FROM projection_pinned_thread_messages WHERE thread_id = ?", [thread_id])?;
    Ok(())
}

pub fn thread_messages_containing(conn: &Connection, thread_id: &str, quote: &str, limit: i64) -> Result<Vec<Value>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {} FROM projection_thread_messages AS message
         WHERE thread_id = ? AND instr(lower(json_extract(message_json, '$.text')), lower(?)) > 0
         ORDER BY ordinal DESC LIMIT ?",
        StoredMessage::COLUMNS
    ))?;
    let rows = statement.query_map(params![thread_id, quote, limit], StoredMessage::from_row)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?.iter().filter_map(StoredMessage::readable).collect())
}

// ---- deleted messages

pub fn deleted_thread_message_ids(conn: &Connection, thread_id: &str) -> Result<Vec<String>> {
    let mut statement = conn.prepare("SELECT message_id FROM projection_deleted_thread_messages WHERE thread_id = ?")?;
    let rows = statement.query_map([thread_id], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub fn thread_message_ids(conn: &Connection, thread_id: &str) -> Result<Vec<String>> {
    let mut statement = conn.prepare("SELECT message_id FROM projection_thread_messages WHERE thread_id = ?")?;
    let rows = statement.query_map([thread_id], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub fn is_deleted_thread_message(conn: &Connection, thread_id: &str, message_id: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 AS deleted FROM projection_deleted_thread_messages WHERE thread_id = ? AND message_id = ?")?
        .query_row(params![thread_id, message_id], |_| Ok(()))
        .optional()?
        .is_some())
}

/// `withoutDeletedMessages` over messages given as JSON values (each has an `id`), and without the lines of unreadable
/// messages.
pub fn without_deleted_messages(conn: &Connection, thread_id: &str, messages: &[Value]) -> Result<Vec<Value>> {
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    let deleted: BTreeSet<String> = deleted_thread_message_ids(conn, thread_id)?.into_iter().collect();
    Ok(messages
        .iter()
        .filter(|m| !is_unreadable_line(m) && !m.get("id").and_then(Value::as_str).is_some_and(|id| deleted.contains(id)))
        .cloned()
        .collect())
}

const ORDERED_THREAD_MESSAGES: &str = "WITH ordered AS (
  SELECT created_at, ordinal, message_id, author, item_type, group_start, group_first, group_id, turn_rank
  FROM projection_thread_messages WHERE thread_id = ?
)";
const ORDER_KEY_COLUMNS: &str = "group_start, group_first, group_id, turn_rank, created_at, ordinal, message_id";
const ORDER_KEY_DESC: &str = "group_start DESC, group_first DESC, group_id DESC, turn_rank DESC, created_at DESC, ordinal DESC, message_id DESC";

fn previous_shown_message_id(conn: &Connection, thread_id: &str, message_id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            &format!(
                "{ORDERED_THREAD_MESSAGES}
         SELECT message_id FROM ordered
         WHERE ({ORDER_KEY_COLUMNS}) < (SELECT {ORDER_KEY_COLUMNS} FROM ordered WHERE message_id = ?)
         ORDER BY {ORDER_KEY_DESC} LIMIT 1"
            ),
            params![thread_id, message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?)
}

/// `recordDeletedThreadMessage`.
pub fn record_deleted_thread_message(conn: &Connection, thread_id: &str, message_id: &str, deleted_at: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO projection_deleted_thread_messages (thread_id, message_id, deleted_at) VALUES (?, ?, ?)",
        params![thread_id, message_id, deleted_at],
    )?;
    unpin_thread_message(conn, thread_id, message_id)?;
    let previous = previous_shown_message_id(conn, thread_id, message_id)?;
    conn.execute(
        "UPDATE projection_thread_reads SET through_message_id = ? WHERE thread_id = ? AND through_message_id = ?",
        params![previous, thread_id, message_id],
    )?;
    conn.execute(
        "UPDATE projection_thread_read_baselines SET through_message_id = ? WHERE thread_id = ? AND through_message_id = ?",
        params![previous, thread_id, message_id],
    )?;
    scrub_deleted_message_events(conn, thread_id, message_id)
}

fn scrub_deleted_message_events(conn: &Connection, thread_id: &str, message_id: &str) -> Result<()> {
    let quoted = serde_json::to_string(message_id).map_err(|e| crate::schema::DbError::Message(e.to_string()))?;
    let needle = &quoted[1..quoted.len() - 1];
    let rows: Vec<(i64, String)> = {
        let mut statement = conn.prepare(
            "SELECT sequence, payload_json FROM orchestration_events
         WHERE aggregate_type = 'thread' AND aggregate_id = ? AND instr(payload_json, ?) > 0",
        )?;
        statement.query_map(params![thread_id, needle], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<std::result::Result<_, _>>()?
    };
    let is_deleted = |value: &Value| value.as_object().and_then(|m| m.get("id")).and_then(Value::as_str) == Some(message_id);
    for (sequence, payload_json) in rows {
        let payload = parse_stored(&payload_json)?;
        if let Some(scrubbed) = scrubbed_payload(&payload, &is_deleted) {
            let text = serde_json::to_string(&scrubbed).map_err(|e| crate::schema::DbError::Message(e.to_string()))?;
            conn.execute("UPDATE orchestration_events SET payload_json = ? WHERE sequence = ?", params![text, sequence])?;
        }
    }
    Ok(())
}

/// `recordDeletedThreadHistory`.
pub fn record_deleted_thread_history(conn: &Connection, thread_id: &str, deleted_at: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO projection_deleted_thread_messages (thread_id, message_id, deleted_at)
     SELECT thread_id, message_id, ? FROM projection_thread_messages WHERE thread_id = ?",
        params![deleted_at, thread_id],
    )?;
    unpin_thread_history(conn, thread_id)?;
    conn.execute("UPDATE projection_thread_reads SET through_message_id = NULL WHERE thread_id = ?", [thread_id])?;
    conn.execute("UPDATE projection_thread_read_baselines SET through_message_id = NULL WHERE thread_id = ?", [thread_id])?;
    scrub_all_messages(conn, "orchestration_events", "aggregate_type = 'thread' AND aggregate_id = ?", thread_id)?;
    scrub_all_messages(conn, "projection_thread_activities", "thread_id = ?", thread_id)
}

fn scrub_all_messages(conn: &Connection, table: &str, filter: &str, thread_id: &str) -> Result<()> {
    let row_ids: Vec<i64> = {
        let mut statement = conn.prepare(&format!(
            "SELECT rowid AS row_key FROM {table}
         WHERE {filter} AND (instr(payload_json, 'Message') > 0 OR instr(payload_json, '\"snapshot\"') > 0)"
        ))?;
        statement.query_map([thread_id], |row| row.get(0))?.collect::<std::result::Result<_, _>>()?
    };
    let is_message = |value: &Value| value.as_object().and_then(|m| m.get("id")).is_some_and(Value::is_string);
    for row_key in row_ids {
        let text: Option<String> = conn.query_row(&format!("SELECT payload_json FROM {table} WHERE rowid = ?"), [row_key], |row| row.get(0)).optional()?;
        let Some(text) = text else { continue };
        let payload = parse_stored(&text)?;
        if let Some(scrubbed) = scrubbed_payload(&payload, &is_message) {
            let out = serde_json::to_string(&scrubbed).map_err(|e| crate::schema::DbError::Message(e.to_string()))?;
            conn.execute(&format!("UPDATE {table} SET payload_json = ? WHERE rowid = ?"), params![out, row_key])?;
        }
    }
    Ok(())
}

/// `scrubbedPayload`: `None` when nothing changed. Key positions follow the JS spreads.
fn scrubbed_payload(payload: &Value, is_deleted: &dyn Fn(&Value) -> bool) -> Option<Value> {
    let source = payload.as_object()?;
    let without = |messages: &[Value]| -> Vec<Value> { messages.iter().filter(|m| !is_deleted(m)).cloned().collect() };
    let mut next = source.clone();
    let mut changed = false;
    if let Some(Value::Object(snapshot)) = source.get("snapshot")
        && let Some(Value::Array(messages)) = snapshot.get("messages")
        && messages.iter().any(is_deleted)
    {
        let mut replaced = snapshot.clone();
        replaced.insert("messages".into(), Value::Array(without(messages)));
        next.insert("snapshot".into(), Value::Object(replaced));
        changed = true;
    }
    if let Some(Value::Array(messages)) = source.get("changedMessages")
        && messages.iter().any(is_deleted)
    {
        next.insert("changedMessages".into(), Value::Array(without(messages)));
        changed = true;
    }
    for key in ["appendedMessage", "streamedMessage", "importedMessage"] {
        if !source.get(key).is_some_and(is_deleted) {
            continue;
        }
        next.shift_remove(key);
        if !matches!(next.get("changedMessages"), Some(Value::Array(_))) {
            next.insert("changedMessages".into(), Value::Array(Vec::new()));
        }
        changed = true;
    }
    changed.then_some(Value::Object(next))
}
