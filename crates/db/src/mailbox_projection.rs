//! Thread tables, piece 7 (WIP): the mailbox projection. Port of `database/mailbox-projection.ts`.
//! TypeScript sends the state as JSON (key order kept), the time (`now`, for generated attachments and the file
//! deletion outbox) and one outbox id per file deletion (`outboxIds`).

use crate::line_json::parse_stored;
use crate::schema::{DbError, Result};
use crate::store::{CodeBotDb, DispatchOutcome, EventInput};
use crate::unreadable_messages::log_unreadable;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::{Value, json};

const MAILBOX_METADATA_ROW: &str = "__mailbox__";

fn err(text: impl Into<String>) -> DbError {
    DbError::Message(text.into())
}

/// `String(value)` for the JSON values the state carries.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

fn str_field(value: &Value, key: &str) -> String {
    js_string(value.get(key))
}

fn optional_string(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(String::from)
}

fn to_text(value: &Value) -> Result<String> {
    serde_json::to_string(value).map_err(|e| err(e.to_string()))
}

fn list<'a>(state: &'a Value, key: &str) -> &'a [Value] {
    state.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

type AttachmentRow = (String, &'static str, String, String, String, String, String);

fn message_attachment_rows(message: &Value) -> Result<Vec<AttachmentRow>> {
    let mut rows = Vec::new();
    for attachment in message.get("attachments").and_then(Value::as_array).into_iter().flatten() {
        rows.push((
            str_field(attachment, "id"),
            "mailbox-message",
            str_field(message, "id"),
            str_field(attachment, "name"),
            str_field(attachment, "path"),
            to_text(attachment)?,
            str_field(message, "createdAt"),
        ));
    }
    Ok(rows)
}

fn draft_attachment_row(draft: &Value) -> Result<AttachmentRow> {
    Ok((str_field(draft, "id"), "draft", str_field(draft, "id"), str_field(draft, "name"), str_field(draft, "path"), to_text(draft)?, str_field(draft, "createdAt")))
}

fn generated_attachment_row(attachment: &Value, now: &str) -> Result<AttachmentRow> {
    Ok((str_field(attachment, "id"), "generated", str_field(attachment, "id"), str_field(attachment, "name"), str_field(attachment, "path"), to_text(attachment)?, now.into()))
}

fn row_key(values: &[String]) -> String {
    serde_json::to_string(values).unwrap_or_default()
}

fn reaction_key(reaction: &Value) -> [String; 4] {
    let actor = reaction.get("actor");
    let kind = actor.and_then(|a| a.get("kind")).and_then(Value::as_str).unwrap_or("");
    let agent = if kind == "agent" { actor.map(|a| str_field(a, "agentId")).unwrap_or_default() } else { String::new() };
    [str_field(reaction, "agentId"), str_field(reaction, "messageId"), kind.to_string(), agent]
}

fn write_message(conn: &Connection, message: &Value, sequence: i64) -> Result<()> {
    let sender = message.get("sender").cloned().unwrap_or(Value::Null);
    conn.prepare_cached(
        "INSERT INTO projection_mailbox_messages
        (message_id, sender_kind, sender_agent_id, text, reply_to_message_id, created_at, message_json, last_event_sequence)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?)
      ON CONFLICT(message_id) DO UPDATE SET
        sender_kind = excluded.sender_kind,
        sender_agent_id = excluded.sender_agent_id,
        text = excluded.text,
        reply_to_message_id = excluded.reply_to_message_id,
        created_at = excluded.created_at,
        message_json = excluded.message_json,
        last_event_sequence = excluded.last_event_sequence
      WHERE projection_mailbox_messages.message_json IS NOT excluded.message_json",
    )?
    .execute(params![
        str_field(message, "id"),
        sender.get("kind").and_then(Value::as_str),
        sender.get("agentId").filter(|v| !v.is_null()).map(|v| js_string(Some(v))),
        str_field(message, "text"),
        optional_string(message.get("replyToMessageId")),
        str_field(message, "createdAt"),
        to_text(message)?,
        sequence
    ])?;
    Ok(())
}

fn write_delivery(conn: &Connection, delivery: &Value, sequence: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO projection_deliveries
        (delivery_id, message_id, recipient_agent_id, status, turn_id, error, created_at, delivery_json, last_event_sequence)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
      ON CONFLICT(delivery_id) DO UPDATE SET
        message_id = excluded.message_id,
        recipient_agent_id = excluded.recipient_agent_id,
        status = excluded.status,
        turn_id = excluded.turn_id,
        error = excluded.error,
        created_at = excluded.created_at,
        delivery_json = excluded.delivery_json,
        last_event_sequence = excluded.last_event_sequence
      WHERE projection_deliveries.delivery_json IS NOT excluded.delivery_json",
    )?
    .execute(params![
        str_field(delivery, "id"),
        str_field(delivery, "messageId"),
        str_field(delivery, "recipientAgentId"),
        str_field(delivery, "status"),
        optional_string(delivery.get("turnId")),
        optional_string(delivery.get("error")),
        str_field(delivery, "createdAt"),
        to_text(delivery)?,
        sequence
    ])?;
    Ok(())
}

fn write_reaction(conn: &Connection, reaction: &Value, sequence: i64) -> Result<()> {
    let key = reaction_key(reaction);
    conn.prepare_cached(
        "INSERT INTO projection_reactions
        (agent_id, message_id, actor_kind, actor_agent_id, emoji, updated_at, last_event_sequence)
      VALUES (?, ?, ?, ?, ?, ?, ?)
      ON CONFLICT(agent_id, message_id, actor_kind, actor_agent_id) DO UPDATE SET
        emoji = excluded.emoji,
        updated_at = excluded.updated_at,
        last_event_sequence = excluded.last_event_sequence
      WHERE projection_reactions.emoji IS NOT excluded.emoji
        OR projection_reactions.updated_at IS NOT excluded.updated_at",
    )?
    .execute(params![key[0], key[1], key[2], key[3], str_field(reaction, "emoji"), str_field(reaction, "updatedAt"), sequence])?;
    Ok(())
}

fn upsert_attachment(conn: &Connection, row: &AttachmentRow, sequence: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO projection_attachments
        (attachment_id, owner_kind, owner_id, name, path, metadata_json, created_at, last_event_sequence)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?)
      ON CONFLICT(attachment_id) DO UPDATE SET
        owner_kind = excluded.owner_kind,
        owner_id = excluded.owner_id,
        name = excluded.name,
        path = excluded.path,
        metadata_json = excluded.metadata_json,
        created_at = excluded.created_at,
        last_event_sequence = excluded.last_event_sequence
      WHERE projection_attachments.owner_kind IS NOT excluded.owner_kind
        OR projection_attachments.owner_id IS NOT excluded.owner_id
        OR projection_attachments.name IS NOT excluded.name
        OR projection_attachments.path IS NOT excluded.path
        OR projection_attachments.metadata_json IS NOT excluded.metadata_json",
    )?
    .execute(params![row.0, row.1, row.2, row.3, row.4, row.5, row.6, sequence])?;
    Ok(())
}

fn delete_attachment(conn: &Connection, id: &str, kind: &str, owner: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM projection_attachments WHERE attachment_id = ? AND owner_kind = ? AND owner_id = ?")?.execute(params![id, kind, owner])?;
    Ok(())
}

fn delete_rows_not_in(conn: &Connection, table: &str, columns: &[&str], kept: &std::collections::HashSet<String>, filter: &str) -> Result<()> {
    let remove = format!("DELETE FROM {table} WHERE {}", columns.iter().map(|c| format!("{c} = ?")).collect::<Vec<_>>().join(" AND "));
    let mut select = conn.prepare(&format!("SELECT {} FROM {table} WHERE {filter}", columns.join(", ")))?;
    let rows: Vec<Vec<String>> = select
        .query_map([], |r| (0..columns.len()).map(|i| r.get::<_, String>(i)).collect::<std::result::Result<Vec<_>, _>>())?
        .collect::<std::result::Result<_, _>>()?;
    for key in rows {
        if !kept.contains(&row_key(&key)) {
            conn.execute(&remove, params_from_iter(key.iter()))?;
        }
    }
    Ok(())
}

/// Rows whose key is in `keys`, in state order; a repeated key keeps its first position and the last value.
fn changed_rows<'a>(rows: &'a [Value], keys: &[String], key_of: impl Fn(&Value) -> String) -> Vec<(String, &'a Value)> {
    let mut changed: Vec<(String, &Value)> = Vec::new();
    if keys.is_empty() {
        return changed;
    }
    for row in rows {
        let key = key_of(row);
        if !keys.contains(&key) {
            continue;
        }
        match changed.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = row,
            None => changed.push((key, row)),
        }
    }
    changed
}

fn strings(input: &Value, key: &str) -> Vec<String> {
    input.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
}

fn write(db: &CodeBotDb, input: &Value, write_idempotency: bool, rows: impl FnOnce(&Connection, i64) -> Result<()>) -> Result<bool> {
    let state = input.get("state").cloned().unwrap_or(Value::Null);
    let command_id = input.get("commandId").and_then(Value::as_str).unwrap_or("");
    let event_type = input.get("eventType").and_then(Value::as_str).unwrap_or("");
    let now = input.get("now").and_then(Value::as_str).unwrap_or("");
    let outbox_ids = strings(input, "outboxIds");
    let deletions = strings(input, "fileDeletions");
    let paused = strings(&state, "pausedAgentIds");
    let payload = json!({ "messages": list(&state, "messages").len(), "deliveries": list(&state, "deliveries").len() });
    let outcome = db.dispatch(
        command_id,
        &[EventInput { aggregate_type: "mailbox".into(), aggregate_id: "mailbox".into(), event_type: event_type.into(), payload_json: to_text(&payload)?, occurred_at: None }],
        |db, sequences| {
            let conn = db.connection();
            let sequence = sequences.first().copied().unwrap_or(0);
            let mut older = conn.prepare(
                "DELETE FROM orchestration_events
       WHERE aggregate_type = 'mailbox' AND aggregate_id = 'mailbox' AND sequence < ?
       RETURNING command_id",
            )?;
            let command_ids: Vec<String> = older.query_map([sequence], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
            drop(older);
            crate::conversation_writer::delete_receipts_of(conn, &command_ids)?;
            rows(conn, sequence)?;
            let mut keep = vec![Value::String(MAILBOX_METADATA_ROW.into())];
            keep.extend(paused.iter().cloned().map(Value::String));
            conn.execute("DELETE FROM projection_queue_state WHERE agent_id NOT IN (SELECT value FROM json_each(?))", [to_text(&Value::Array(keep))?])?;
            let upsert = "INSERT INTO projection_queue_state
        (agent_id, paused, metadata_json, last_event_sequence) VALUES (?, ?, ?, ?)
      ON CONFLICT(agent_id) DO UPDATE SET
        paused = excluded.paused,
        metadata_json = excluded.metadata_json,
        last_event_sequence = excluded.last_event_sequence
      WHERE projection_queue_state.paused IS NOT excluded.paused
        OR projection_queue_state.metadata_json IS NOT excluded.metadata_json";
            if write_idempotency {
                let metadata = match state.get("idempotency") {
                    Some(idempotency) => json!({ "idempotency": idempotency }),
                    None => json!({}),
                };
                conn.prepare_cached(upsert)?.execute(params![MAILBOX_METADATA_ROW, 0, to_text(&metadata)?, sequence])?;
            }
            for agent in &paused {
                conn.prepare_cached(upsert)?.execute(params![agent, 1, "{}", sequence])?;
            }
            for (index, path) in deletions.iter().enumerate() {
                let id = outbox_ids.get(index).ok_or_else(|| err("Missing outbox id for a file deletion."))?;
                conn.execute(
                    "INSERT OR IGNORE INTO file_deletion_outbox
        (id, path, reason, created_at, attempts, last_error)
      VALUES (?, ?, ?, ?, 0, NULL)",
                    params![id, path, event_type, now],
                )?;
            }
            Ok(Value::Null)
        },
    )?;
    Ok(matches!(outcome, DispatchOutcome::Done(_)))
}

/// `replaceMailboxState`.
pub fn replace_mailbox_state(db: &CodeBotDb, input: &Value) -> Result<bool> {
    let state = input.get("state").cloned().unwrap_or(Value::Null);
    let now = input.get("now").and_then(Value::as_str).unwrap_or("").to_string();
    write(db, input, true, |conn, sequence| {
        let mut attachments: Vec<AttachmentRow> = Vec::new();
        for message in list(&state, "messages") {
            attachments.extend(message_attachment_rows(message)?);
        }
        for draft in list(&state, "drafts") {
            attachments.push(draft_attachment_row(draft)?);
        }
        for attachment in list(&state, "generatedAttachments") {
            attachments.push(generated_attachment_row(attachment, &now)?);
        }
        let keys = |rows: &[Value], f: &dyn Fn(&Value) -> Vec<String>| rows.iter().map(|r| row_key(&f(r))).collect::<std::collections::HashSet<_>>();
        delete_rows_not_in(conn, "projection_deliveries", &["delivery_id"], &keys(list(&state, "deliveries"), &|d| vec![str_field(d, "id")]), "1")?;
        delete_rows_not_in(conn, "projection_mailbox_messages", &["message_id"], &keys(list(&state, "messages"), &|m| vec![str_field(m, "id")]), "1")?;
        delete_rows_not_in(
            conn,
            "projection_reactions",
            &["agent_id", "message_id", "actor_kind", "actor_agent_id"],
            &keys(list(&state, "reactions"), &|r| reaction_key(r).to_vec()),
            "1",
        )?;
        let kept: std::collections::HashSet<String> = attachments.iter().map(|a| row_key(std::slice::from_ref(&a.0))).collect();
        delete_rows_not_in(conn, "projection_attachments", &["attachment_id"], &kept, "owner_kind IN ('mailbox-message', 'draft', 'generated')")?;
        for message in list(&state, "messages") {
            write_message(conn, message, sequence)?;
        }
        for delivery in list(&state, "deliveries") {
            write_delivery(conn, delivery, sequence)?;
        }
        for reaction in list(&state, "reactions") {
            write_reaction(conn, reaction, sequence)?;
        }
        for attachment in &attachments {
            upsert_attachment(conn, attachment, sequence)?;
        }
        Ok(())
    })
}

fn stored_attachment_ids(conn: &Connection, message_id: &str) -> Result<Vec<String>> {
    let json: Option<String> = conn.query_row("SELECT message_json FROM projection_mailbox_messages WHERE message_id = ?", [message_id], |r| r.get(0)).optional()?;
    let Some(json) = json else { return Ok(Vec::new()) };
    let message = parse_stored(&json)?;
    Ok(message.get("attachments").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.get("id").and_then(Value::as_str).map(String::from)).collect()).unwrap_or_default())
}

/// `applyMailboxChanges`.
pub fn apply_mailbox_changes(db: &CodeBotDb, input: &Value) -> Result<bool> {
    let state = input.get("state").cloned().unwrap_or(Value::Null);
    let changes = input.get("changes").cloned().unwrap_or(Value::Null);
    let now = input.get("now").and_then(Value::as_str).unwrap_or("").to_string();
    let write_idempotency = input.get("writeIdempotency").and_then(Value::as_bool).unwrap_or(true);
    write(db, input, write_idempotency, |conn, sequence| {
        let message_ids = strings(&changes, "messageIds");
        let delivery_ids = strings(&changes, "deliveryIds");
        let draft_ids = strings(&changes, "draftIds");
        let generated_ids = strings(&changes, "generatedAttachmentIds");
        let reaction_keys = strings(&changes, "reactionKeys");
        let messages = changed_rows(list(&state, "messages"), &message_ids, |m| str_field(m, "id"));
        let deliveries = changed_rows(list(&state, "deliveries"), &delivery_ids, |d| str_field(d, "id"));
        let reactions = changed_rows(list(&state, "reactions"), &reaction_keys, |r| row_key(&reaction_key(r)));
        let drafts = changed_rows(list(&state, "drafts"), &draft_ids, |d| str_field(d, "id"));
        let generated = changed_rows(list(&state, "generatedAttachments"), &generated_ids, |a| str_field(a, "id"));
        let absent = |keys: &[String], present: &[(String, &Value)]| keys.iter().filter(|k| !present.iter().any(|(p, _)| p == *k)).cloned().collect::<Vec<_>>();

        for id in absent(&delivery_ids, &deliveries) {
            conn.execute("DELETE FROM projection_deliveries WHERE delivery_id = ?", [id])?;
        }
        for id in &message_ids {
            let kept = messages.iter().find(|(k, _)| k == id).map(|(_, m)| *m);
            let kept_ids: Vec<String> = kept.map(|m| m.get("attachments").and_then(Value::as_array).into_iter().flatten().map(|a| str_field(a, "id")).collect()).unwrap_or_default();
            for attachment_id in stored_attachment_ids(conn, id)? {
                if !kept_ids.contains(&attachment_id) {
                    delete_attachment(conn, &attachment_id, "mailbox-message", id)?;
                }
            }
            if kept.is_none() {
                conn.execute("DELETE FROM projection_mailbox_messages WHERE message_id = ?", [id])?;
            }
        }
        for key in absent(&reaction_keys, &reactions) {
            let parts: Value = serde_json::from_str(&key).unwrap_or(Value::Null);
            let parts: Vec<&str> = parts.as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>()).unwrap_or_default();
            if parts.len() != 4 {
                return Err(err("Invalid mailbox reaction key."));
            }
            conn.execute(
                "DELETE FROM projection_reactions
       WHERE agent_id = ? AND message_id = ? AND actor_kind = ? AND actor_agent_id = ?",
                params![parts[0], parts[1], parts[2], parts[3]],
            )?;
        }
        for id in absent(&draft_ids, &drafts) {
            delete_attachment(conn, &id, "draft", &id)?;
        }
        for id in absent(&generated_ids, &generated) {
            delete_attachment(conn, &id, "generated", &id)?;
        }
        for (_, message) in &messages {
            write_message(conn, message, sequence)?;
        }
        for (_, delivery) in &deliveries {
            write_delivery(conn, delivery, sequence)?;
        }
        for (_, reaction) in &reactions {
            write_reaction(conn, reaction, sequence)?;
        }
        let mut attachments: Vec<AttachmentRow> = Vec::new();
        for (_, message) in &messages {
            attachments.extend(message_attachment_rows(message)?);
        }
        for (_, draft) in &drafts {
            attachments.push(draft_attachment_row(draft)?);
        }
        for (_, attachment) in &generated {
            attachments.push(generated_attachment_row(attachment, &now)?);
        }
        for attachment in &attachments {
            upsert_attachment(conn, attachment, sequence)?;
        }
        Ok(())
    })
}

pub fn pending_file_deletions(conn: &Connection) -> Result<Value> {
    let mut statement = conn.prepare("SELECT id, path FROM file_deletion_outbox ORDER BY created_at")?;
    let rows = statement.query_map([], |r| Ok(json!({ "id": r.get::<_, String>(0)?, "path": r.get::<_, String>(1)? })))?;
    Ok(Value::Array(rows.collect::<std::result::Result<_, _>>()?))
}

pub fn complete_file_deletion(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM file_deletion_outbox WHERE id = ?", [id])?;
    Ok(())
}

pub fn fail_file_deletion(conn: &Connection, id: &str, error: &str) -> Result<()> {
    let cut = String::from_utf16_lossy(&error.encode_utf16().take(2000).collect::<Vec<u16>>());
    conn.execute(
        "UPDATE file_deletion_outbox
         SET attempts = attempts + 1, last_error = ? WHERE id = ?",
        params![cut, id],
    )?;
    Ok(())
}

/// The JSON of each row. A row that cannot be parsed is `null`, which its reader leaves out like other damaged rows.
fn json_rows(conn: &Connection, sql: &str) -> Result<Vec<Value>> {
    let mut statement = conn.prepare(sql)?;
    let texts: Vec<String> = statement.query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
    Ok(texts.iter().map(|text| parse_stored(text).unwrap_or_default()).collect())
}

/// `readMailboxState`: null when there is no mailbox marker row.
pub fn read_mailbox_state(conn: &Connection) -> Result<Value> {
    let marker: Option<String> = conn.query_row("SELECT metadata_json FROM projection_queue_state WHERE agent_id = ?", [MAILBOX_METADATA_ROW], |r| r.get(0)).optional()?;
    let Some(marker) = marker else { return Ok(Value::Null) };
    let idempotency = match parse_stored(&marker) {
        Ok(Value::Object(mut metadata)) => metadata.shift_remove("idempotency").unwrap_or_else(|| json!({})),
        _ => Value::Null,
    };
    let idempotency = if idempotency.is_object() {
        idempotency
    } else {
        log_unreadable("mailbox metadata", "mailbox", "idempotency");
        json!({})
    };
    let messages = json_rows(conn, "SELECT message_json FROM projection_mailbox_messages ORDER BY created_at, message_id")?;
    let deliveries = json_rows(conn, "SELECT delivery_json FROM projection_deliveries ORDER BY created_at, delivery_id")?;
    let drafts = json_rows(conn, "SELECT metadata_json FROM projection_attachments WHERE owner_kind = 'draft'")?;
    let generated = json_rows(conn, "SELECT metadata_json FROM projection_attachments WHERE owner_kind = 'generated'")?;
    let mut paused_statement = conn.prepare("SELECT agent_id FROM projection_queue_state WHERE paused = 1")?;
    let paused: Vec<String> = paused_statement.query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
    let mut reaction_statement = conn.prepare("SELECT agent_id, message_id, emoji, actor_kind, actor_agent_id, updated_at FROM projection_reactions")?;
    let reactions: Vec<Value> = reaction_statement
        .query_map([], |r| {
            let kind: String = r.get(3)?;
            let actor = if kind == "agent" { json!({ "kind": "agent", "agentId": r.get::<_, String>(4)? }) } else { json!({ "kind": "user" }) };
            Ok(json!({ "agentId": r.get::<_, String>(0)?, "messageId": r.get::<_, String>(1)?, "emoji": r.get::<_, String>(2)?, "actor": actor, "updatedAt": r.get::<_, String>(5)? }))
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(json!({
        "version": 3, "messages": messages, "deliveries": deliveries, "drafts": drafts, "generatedAttachments": generated,
        "pausedAgentIds": paused, "idempotency": idempotency, "reactions": reactions,
    }))
}
