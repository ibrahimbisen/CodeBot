//! `channel-store.ts` writes (`db:channels.*`): every multi-step write is one endpoint and one Rust transaction.
//! TypeScript validates and decodes, builds the exact event payloads and decides, from rows it read first, which
//! message edits change the model content (`flags`, aligned with `payload.messages`); Rust appends the events and
//! runs the projection. `rebuild` stays TypeScript (it replays events through decoders).
//!
//! Differences from the TS path: the stored-event rewrites of `deleteMessage` and `deleteHistory` accept a message
//! when it has a string `id`, string `channelId` and object `author` and `message` (the TS check is the full
//! `isChannelMessage`; stored rows were written through it).

use crate::line_json::parse_stored;
use crate::routines::delete_history;
use crate::schema::{DbError, Result};
use crate::store::{CodeBotDb, DispatchOutcome, EventInput};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

fn s<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or("")
}

fn done(outcome: DispatchOutcome<Value>) -> Value {
    match outcome {
        DispatchOutcome::Done(v) | DispatchOutcome::Replayed(v) => v,
    }
}

/// `at` is the clock TypeScript gave (`input.now`); empty means the Rust wall clock.
fn event(
    aggregate_type: &str,
    aggregate_id: &str,
    event_type: &str,
    payload: &Value,
    at: &str,
) -> EventInput {
    EventInput {
        aggregate_type: aggregate_type.into(),
        aggregate_id: aggregate_id.into(),
        event_type: event_type.into(),
        payload_json: payload.to_string(),
        occurred_at: if at.is_empty() {
            None
        } else {
            Some(at.to_string())
        },
    }
}

fn is_message(value: &Value) -> bool {
    value.get("id").is_some_and(Value::is_string)
        && value.get("channelId").is_some_and(Value::is_string)
        && value.get("author").is_some_and(Value::is_object)
        && value.get("message").is_some_and(Value::is_object)
}

fn is_deleted(value: &Value) -> bool {
    value.get("deleted") == Some(&Value::Bool(true))
}

/// `deletedChannelMessage`: keys in the TS order, absent keys stay absent.
fn deleted_message(entry: &Value) -> Value {
    let mut out = Map::new();
    for key in [
        "id",
        "channelId",
        "sequence",
        "author",
        "taskId",
        "superseded",
    ] {
        if let Some(v) = entry.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    out.insert("deleted".into(), Value::Bool(true));
    let inner = entry.get("message").cloned().unwrap_or(Value::Null);
    let mut message = Map::new();
    for key in ["id", "author"] {
        if let Some(v) = inner.get(key) {
            message.insert(key.into(), v.clone());
        }
    }
    message.insert("text".into(), json!(""));
    if let Some(v) = inner.get("createdAt") {
        message.insert("createdAt".into(), v.clone());
    }
    message.insert("status".into(), json!("completed"));
    out.insert("message".into(), Value::Object(message));
    Value::Object(out)
}

/// `ChannelStore.project`. `flags[i]` says message `i` changes the model content of an existing row.
fn project(conn: &Connection, change: &Value, flags: &[Value]) -> Result<()> {
    let channel = change.get("channel").cloned().unwrap_or(Value::Null);
    let channel_id = s(&channel, "id").to_string();
    conn.execute(
        "INSERT INTO projection_channels VALUES (?, ?) ON CONFLICT(channel_id) DO UPDATE SET channel_json = excluded.channel_json",
        params![channel_id, channel.to_string()],
    )?;
    let messages = change
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, message) in messages.iter().enumerate() {
        let message_id = s(message, "id");
        // `deleted` is whatever JSON holds there (TS only treats the number 1 as deleted).
        let existing: Option<(i64, rusqlite::types::Value)> = conn
            .query_row(
                "SELECT sequence, json_extract(message_json, '$.deleted') AS deleted FROM projection_channel_messages WHERE channel_id = ? AND message_id = ?",
                params![channel_id, message_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if matches!(&existing, Some((_, rusqlite::types::Value::Integer(1))))
            && !is_deleted(message)
        {
            continue;
        }
        let assigned = match existing {
            Some((sequence, _)) => sequence,
            None => conn.query_row(
                "SELECT COALESCE(MAX(sequence), 0) + 1 AS next FROM projection_channel_messages WHERE channel_id = ?",
                [&channel_id],
                |r| r.get(0),
            )?,
        };
        let mut stored = message.clone();
        stored["sequence"] = json!(assigned);
        conn.execute(
            "INSERT INTO projection_channel_messages VALUES (?, ?, ?, ?) ON CONFLICT(channel_id, message_id) DO UPDATE SET message_json = excluded.message_json",
            params![channel_id, message_id, assigned, stored.to_string()],
        )?;
        if existing.is_some() && flags.get(index) == Some(&Value::Bool(true)) {
            conn.execute(
                "UPDATE projection_channel_summaries SET version = version + 1, through_sequence = 0, text = '' WHERE channel_id = ? AND through_sequence >= ?",
                params![channel_id, assigned],
            )?;
            conn.execute(
                "UPDATE projection_channel_contexts SET through_sequence = 0, summary_version = 0 WHERE channel_id = ? AND through_sequence >= ?",
                params![channel_id, assigned],
            )?;
        }
    }
    for task in change
        .get("tasks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        conn.execute(
            "INSERT INTO projection_channel_tasks VALUES (?, ?, ?) ON CONFLICT(task_id) DO UPDATE SET task_json = excluded.task_json",
            params![s(task, "id"), channel_id, task.to_string()],
        )?;
    }
    for assignment in change
        .get("assignments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        conn.execute(
            "INSERT INTO projection_channel_assignments VALUES (?, ?, ?, ?, ?) ON CONFLICT(assignment_id) DO UPDATE SET delivery_id = excluded.delivery_id, assignment_json = excluded.assignment_json",
            params![s(assignment, "id"), channel_id, s(assignment, "taskId"), assignment.get("deliveryId").and_then(Value::as_str), assignment.to_string()],
        )?;
    }
    Ok(())
}

fn flags_of(input: &Value) -> Vec<Value> {
    input
        .get("flags")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// `commit` (and so `update` and `captureMessage`). `supersede.prefix` is the `written` callback of `captureMessage`.
fn commit(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let payload = input.get("payload").cloned().unwrap_or(Value::Null);
    let channel = payload.get("channel").cloned().unwrap_or(Value::Null);
    let flags = flags_of(input);
    let events = [event(
        "channel",
        s(&channel, "id"),
        "channel.changed",
        &payload,
        s(input, "now"),
    )];
    let outcome = db.dispatch(s(input, "commandId"), &events, |db, sequences| {
        let conn = db.connection();
        project(conn, &payload, &flags)?;
        if let (Some(prefix), Some(sequence)) = (input.get("supersede").and_then(|v| v.get("prefix")).and_then(Value::as_str), sequences.first()) {
            let high = format!("{prefix}\u{ffff}");
            let mut statement = conn.prepare(
                "DELETE FROM orchestration_events WHERE command_id > ?1 AND command_id < ?2 AND sequence < ?3
                   AND sequence > (SELECT MIN(sequence) FROM orchestration_events WHERE command_id > ?1 AND command_id < ?2)
                 RETURNING command_id",
            )?;
            let removed = statement.query_map(params![prefix, high, sequence], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
            drop(statement);
            crate::conversation_writer::delete_receipts_of(conn, &removed)?;
        }
        Ok(channel.clone())
    })?;
    Ok(done(outcome))
}

fn delete_message(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let payload = input.get("payload").cloned().unwrap_or(Value::Null);
    let channel = payload.get("channel").cloned().unwrap_or(Value::Null);
    let channel_id = s(&channel, "id").to_string();
    let entry_id = s(input, "entryId").to_string();
    let deleted = input.get("deleted").cloned().unwrap_or(Value::Null);
    let flags = flags_of(input);
    let events = [event(
        "channel",
        &channel_id,
        "channel.changed",
        &payload,
        s(input, "now"),
    )];
    let outcome = db.dispatch(s(input, "commandId"), &events, |db, _| {
        let conn = db.connection();
        project(conn, &payload, &flags)?;
        let rows = {
            let mut statement = conn.prepare(
                "SELECT sequence, payload_json FROM orchestration_events WHERE aggregate_type = 'channel' AND aggregate_id = ? AND event_type = 'channel.changed' AND instr(payload_json, ?) > 0",
            )?;
            statement
                .query_map(params![channel_id, serde_json::to_string(&entry_id).unwrap_or_default()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (sequence, text) in rows {
            let mut value = parse_stored(&text)?;
            let Some(items) = value.get("messages").and_then(Value::as_array).cloned() else { continue };
            let mut changed = false;
            let items: Vec<Value> = items
                .into_iter()
                .map(|item| {
                    if !is_message(&item) || s(&item, "id") != entry_id || is_deleted(&item) {
                        return item;
                    }
                    changed = true;
                    let mut replacement = deleted.clone();
                    // `{ ...deleted, sequence: item.sequence }`: an absent sequence is dropped by JSON.stringify.
                    match item.get("sequence") {
                        Some(sequence) => replacement["sequence"] = sequence.clone(),
                        None => {
                            if let Some(map) = replacement.as_object_mut() {
                                map.shift_remove("sequence");
                            }
                        }
                    }
                    replacement
                })
                .collect();
            if changed {
                value["messages"] = Value::Array(items);
                conn.execute("UPDATE orchestration_events SET payload_json = ? WHERE sequence = ?", params![value.to_string(), sequence])?;
            }
        }
        Ok(channel.clone())
    })?;
    Ok(done(outcome))
}

fn delete_history_of(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let payload = input.get("payload").cloned().unwrap_or(Value::Null);
    let summary = input.get("summary").cloned().unwrap_or(Value::Null);
    let channel = payload.get("channel").cloned().unwrap_or(Value::Null);
    let channel_id = s(&channel, "id").to_string();
    let events = [
        event(
            "channel",
            &channel_id,
            "channel.changed",
            &payload,
            s(input, "now"),
        ),
        event(
            "channel",
            &channel_id,
            "channel.summarized",
            &summary,
            s(input, "now"),
        ),
    ];
    let outcome = db.dispatch(s(input, "commandId"), &events, |db, sequences| {
        let conn = db.connection();
        project(conn, &payload, &[])?;
        let ids = {
            let mut statement = conn.prepare(
                "SELECT message_id FROM projection_channel_messages WHERE channel_id = ? AND (instr(message_json, '\"deleted\"') = 0 OR json_extract(message_json, '$.deleted') IS NOT 1)",
            )?;
            statement.query_map([&channel_id], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for id in ids {
            let text: Option<String> = conn
                .query_row("SELECT message_json FROM projection_channel_messages WHERE channel_id = ? AND message_id = ?", params![channel_id, id], |r| r.get(0))
                .optional()?;
            let Some(entry) = text.and_then(|t| parse_stored(&t).ok()) else { continue };
            if is_message(&entry) {
                conn.execute(
                    "UPDATE projection_channel_messages SET message_json = ? WHERE channel_id = ? AND message_id = ?",
                    params![deleted_message(&entry).to_string(), channel_id, id],
                )?;
            }
        }
        conn.execute(
            "INSERT INTO projection_channel_summaries VALUES (?, ?, ?, ?) ON CONFLICT(channel_id) DO UPDATE SET version = excluded.version, through_sequence = excluded.through_sequence, text = excluded.text",
            params![channel_id, summary.get("version"). and_then(Value::as_i64), summary.get("throughSequence").and_then(Value::as_i64), s(&summary, "text")],
        )?;
        let others = {
            let mut statement = conn.prepare(
                "SELECT sequence FROM orchestration_events WHERE aggregate_type = 'channel' AND aggregate_id = ? AND event_type IN ('channel.changed', 'channel.summarized')",
            )?;
            statement.query_map([&channel_id], |r| r.get::<_, i64>(0))?.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for sequence in others.into_iter().filter(|q| !sequences.contains(q)) {
            let row: Option<(String, String)> = conn
                .query_row("SELECT event_type, payload_json FROM orchestration_events WHERE sequence = ?", [sequence], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((kind, text)) = row else { continue };
            let Ok(mut value) = parse_stored(&text) else { continue };
            if !value.is_object() {
                continue;
            }
            if kind == "channel.summarized" {
                if value.get("text").and_then(Value::as_str).is_some_and(|t| !t.is_empty()) {
                    value["text"] = json!("");
                    conn.execute("UPDATE orchestration_events SET payload_json = ? WHERE sequence = ?", params![value.to_string(), sequence])?;
                }
                continue;
            }
            let Some(items) = value.get("messages").and_then(Value::as_array).cloned() else { continue };
            let mut changed = false;
            let items: Vec<Value> = items
                .into_iter()
                .map(|item| {
                    if !is_message(&item) || is_deleted(&item) {
                        return item;
                    }
                    changed = true;
                    deleted_message(&item)
                })
                .collect();
            if changed {
                value["messages"] = Value::Array(items);
                conn.execute("UPDATE orchestration_events SET payload_json = ? WHERE sequence = ?", params![value.to_string(), sequence])?;
            }
        }
        Ok(channel.clone())
    })?;
    Ok(done(outcome))
}

fn create_context(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let channel_id = s(input, "channelId");
    let agent_id = s(input, "agentId");
    let thread_id = s(input, "threadId");
    let now = s(input, "now");
    let events = [event(
        "channel",
        channel_id,
        "channel.context-created",
        &json!({ "agentId": agent_id, "threadId": thread_id }),
        now,
    )];
    let outcome = db.dispatch(s(input, "commandId"), &events, |db, sequences| {
        let conn = db.connection();
        let name: Option<String> = conn
            .query_row("SELECT json_extract(channel_json, '$.name') FROM projection_channels WHERE channel_id = ?", [channel_id], |r| r.get(0))
            .optional()?
            .flatten();
        let name = name.ok_or_else(|| DbError::Message("Channel not found.".into()))?;
        conn.execute(
            "INSERT INTO projection_threads VALUES (?, ?, ?, NULL, ?, ?, ?)",
            params![thread_id, agent_id, name, now, now, sequences.first().copied().unwrap_or(0)],
        )?;
        conn.execute("INSERT INTO projection_channel_contexts(channel_id, agent_id, thread_id) VALUES (?, ?, ?)", params![channel_id, agent_id, thread_id])?;
        Ok(json!({ "threadId": thread_id, "sessionId": null, "throughSequence": 0, "summaryVersion": 0 }))
    })?;
    Ok(done(outcome))
}

fn clear_agent_contexts(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let agent_id = s(input, "agentId");
    let now = s(input, "now");
    let thread_ids: Vec<String> = input
        .get("threadIds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let events = [event(
        "channel-agent",
        agent_id,
        "channel.agent-contexts-cleared",
        &json!({ "threadIds": thread_ids }),
        now,
    )];
    db.dispatch(s(input, "commandId"), &events, |db, sequences| {
        let conn = db.connection();
        for thread_id in &thread_ids {
            let channel: Option<String> = conn.query_row("SELECT channel_id FROM projection_channel_contexts WHERE thread_id = ?", [thread_id], |r| r.get(0)).optional()?;
            let thread: Option<(String, String)> = conn
                .query_row("SELECT title, created_at FROM projection_threads WHERE thread_id = ?", [thread_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let (Some(channel), Some((title, created))) = (channel, thread) else { continue };
            delete_history(conn, "thread", std::slice::from_ref(thread_id))?;
            conn.execute(
                "DELETE FROM projection_attachments WHERE owner_kind = 'thread-message' AND owner_id >= ? AND owner_id < ?",
                params![format!("{thread_id}:"), format!("{thread_id};")],
            )?;
            conn.execute("DELETE FROM projection_channel_contexts WHERE thread_id = ?", [thread_id])?;
            conn.execute("DELETE FROM projection_threads WHERE thread_id = ?", [thread_id])?;
            conn.execute(
                "INSERT INTO projection_threads VALUES (?, ?, ?, NULL, ?, ?, ?)",
                params![thread_id, agent_id, title, created, now, sequences.first().copied().unwrap_or(0)],
            )?;
            conn.execute("INSERT INTO projection_channel_contexts(channel_id, agent_id, thread_id) VALUES (?, ?, ?)", params![channel, agent_id, thread_id])?;
        }
        Ok(Value::Null)
    })?;
    Ok(Value::Null)
}

fn accept_context(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let channel_id = s(input, "channelId");
    let agent_id = s(input, "agentId");
    let session = s(input, "sessionId");
    let through = input
        .get("throughSequence")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let version = input
        .get("summaryVersion")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let payload = json!({ "agentId": agent_id, "sessionId": session, "throughSequence": through, "summaryVersion": version });
    let events = [event(
        "channel",
        channel_id,
        "channel.context-accepted",
        &payload,
        s(input, "now"),
    )];
    db.dispatch(s(input, "commandId"), &events, |db, _| {
        db.connection().execute(
            "UPDATE projection_channel_contexts SET session_id = ?, through_sequence = ?, summary_version = ? WHERE channel_id = ? AND agent_id = ?",
            params![session, through, version, channel_id, agent_id],
        )?;
        Ok(Value::Null)
    })?;
    Ok(Value::Null)
}

fn save_summary(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let channel_id = s(input, "channelId");
    let summary = input.get("summary").cloned().unwrap_or(Value::Null);
    let events = [event(
        "channel",
        channel_id,
        "channel.summarized",
        &summary,
        s(input, "now"),
    )];
    db.dispatch(s(input, "commandId"), &events, |db, _| {
        db.connection().execute(
            "INSERT INTO projection_channel_summaries VALUES (?, ?, ?, ?) ON CONFLICT(channel_id) DO UPDATE SET version = excluded.version, through_sequence = excluded.through_sequence, text = excluded.text",
            params![channel_id, summary.get("version").and_then(Value::as_i64), summary.get("throughSequence").and_then(Value::as_i64), s(&summary, "text")],
        )?;
        Ok(Value::Null)
    })?;
    Ok(Value::Null)
}

/// `markRead`: the reply is the stored channel JSON (TypeScript decodes it, as `get` does).
fn mark_read(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let channel_id = s(input, "channelId");
    let member = s(input, "memberId");
    let through = input
        .get("throughSequence")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let events = [event(
        "channel",
        channel_id,
        "channel.read",
        &json!({ "memberId": member, "throughSequence": through }),
        s(input, "now"),
    )];
    let outcome = db.dispatch(s(input, "commandId"), &events, |db, _| {
        let conn = db.connection();
        conn.execute(
            "INSERT INTO projection_channel_reads VALUES (?, ?, ?) ON CONFLICT(channel_id, member_id) DO UPDATE SET through_sequence = MAX(through_sequence, excluded.through_sequence)",
            params![channel_id, member, through],
        )?;
        let text: Option<String> = conn.query_row("SELECT channel_json FROM projection_channels WHERE channel_id = ?", [channel_id], |r| r.get(0)).optional()?;
        let text = text.ok_or_else(|| DbError::Message("Channel not found.".into()))?;
        // TS keeps `this.get(channelId)`, the decoded channel. This crate has no channel decoder, so a caller that
        // has one gives the decoded channel as `result`; without it the receipt keeps the stored channel.
        match input.get("result") {
            Some(result) if !result.is_null() => Ok(result.clone()),
            _ => parse_stored(&text),
        }
    })?;
    Ok(done(outcome))
}

pub fn call(db: &CodeBotDb, op: &str, input: &Value) -> Option<Result<Value>> {
    Some(match op {
        "commit" => commit(db, input),
        "deleteMessage" => delete_message(db, input),
        "deleteHistory" => delete_history_of(db, input),
        "createContext" => create_context(db, input),
        "clearAgentContexts" => clear_agent_contexts(db, input),
        "acceptContext" => accept_context(db, input),
        "saveSummary" => save_summary(db, input),
        "markRead" => mark_read(db, input),
        _ => return None,
    })
}

pub const METHODS: &[&str] = &[
    "commit",
    "deleteMessage",
    "deleteHistory",
    "createContext",
    "clearAgentContexts",
    "acceptContext",
    "saveSummary",
    "markRead",
];
