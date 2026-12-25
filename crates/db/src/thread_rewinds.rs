use crate::conversation_writer::{event, insert_activity, insert_attachments, object, text, upsert_message};
use crate::line_json::parse_stored;
use crate::schema::{DbError, Result};
use crate::store::{CodeBotDb, DispatchOutcome};
use crate::thread_messages as tm;
use crate::unreadable_messages::{StoredMessage, readable_message};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub const REWOUND_EVENT: &str = "conversation.rewound";
pub const REWIND_UNDONE_EVENT: &str = "conversation.rewind-undone";

const ORDER_KEY: &str = "group_start, group_first, group_id, turn_rank, created_at, ordinal, message_id";

fn failure(text: &str) -> DbError {
    DbError::Message(text.into())
}

fn number(outcome: DispatchOutcome<Value>) -> i64 {
    match outcome {
        DispatchOutcome::Done(value) | DispatchOutcome::Replayed(value) => value.as_i64().unwrap_or(0),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RewindRow {
    pub message: Value,
    pub removed: bool,
    pub provider_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rewind {
    pub id: String,
    pub thread_id: String,
    pub agent_id: String,
    pub target_message_id: String,
    pub state: String,
    pub message_count: i64,
    pub detail: Value,
    pub created_at: String,
}

const REWIND_COLUMNS: &str = "rewind_id, thread_id, agent_id, target_message_id, state, message_count, detail_json, created_at";

fn rewind_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<(Rewind, String)> {
    Ok((
        Rewind {
            id: row.get(0)?,
            thread_id: row.get(1)?,
            agent_id: row.get(2)?,
            target_message_id: row.get(3)?,
            state: row.get(4)?,
            message_count: row.get(5)?,
            detail: Value::Null,
            created_at: row.get(7)?,
        },
        row.get(6)?,
    ))
}

fn with_detail((mut rewind, detail): (Rewind, String)) -> Result<Rewind> {
    rewind.detail = parse_stored(&detail)?;
    Ok(rewind)
}

pub fn messages_around(conn: &Connection, thread_id: &str, target_message_id: &str) -> Result<Vec<RewindRow>> {
    let mut statement = conn.prepare(&format!(
        "SELECT ({ORDER_KEY}) >= (SELECT {ORDER_KEY} FROM projection_thread_messages WHERE thread_id = ?1 AND message_id = ?2) AS removed,
           (SELECT provider_session_id FROM projection_turns turn
             WHERE turn.thread_id = ?1 AND turn.turn_id = json_extract(message.message_json, '$.turnId')), {}
         FROM projection_thread_messages message
         WHERE thread_id = ?1 AND EXISTS (SELECT 1 FROM projection_thread_messages WHERE thread_id = ?1 AND message_id = ?2)
         ORDER BY {ORDER_KEY}",
        StoredMessage::COLUMNS
    ))?;
    let rows = statement.query_map(params![thread_id, target_message_id], |row| {
        Ok(RewindRow { removed: row.get(0)?, provider_session_id: row.get(1)?, message: StoredMessage::from_columns(row, 2)?.shown() })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub fn newest_open(conn: &Connection, thread_id: &str) -> Result<Option<Rewind>> {
    conn.query_row(
        &format!("SELECT {REWIND_COLUMNS} FROM projection_thread_rewinds WHERE thread_id = ? AND state = 'open' ORDER BY rowid DESC LIMIT 1"),
        [thread_id],
        rewind_of,
    )
    .optional()?
    .map(with_detail)
    .transpose()
}

pub fn open_rewinds(conn: &Connection) -> Result<Vec<Rewind>> {
    let mut statement = conn.prepare(&format!("SELECT {REWIND_COLUMNS} FROM projection_thread_rewinds WHERE state = 'open' ORDER BY rowid"))?;
    let rows = statement.query_map([], rewind_of)?.collect::<std::result::Result<Vec<_>, _>>()?;
    rows.into_iter().map(with_detail).collect()
}

fn rows_as_json(conn: &Connection, sql: &str, thread_id: &str) -> Result<Vec<Value>> {
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map([thread_id], |row| row.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
    rows.iter().map(|row| parse_stored(row)).collect()
}

fn marks_of(conn: &Connection, thread_id: &str) -> Result<Value> {
    Ok(json!({
        "reads": rows_as_json(conn, "SELECT json_object('member', member_id, 'through', through_message_id) FROM projection_thread_reads WHERE thread_id = ?", thread_id)?,
        "baselines": rows_as_json(conn, "SELECT json_object('through', through_message_id) FROM projection_thread_read_baselines WHERE thread_id = ?", thread_id)?,
        "pins": rows_as_json(
            conn,
            "SELECT json_object('message', message_id, 'at', pinned_at, 'kind', pinned_by_kind, 'id', pinned_by_id, 'name', pinned_by_name)
             FROM projection_pinned_thread_messages WHERE thread_id = ?",
            thread_id,
        )?,
    }))
}

fn removes(removed: &[String], value: &Value, key: &str) -> bool {
    value[key].as_str().is_some_and(|id| removed.iter().any(|one| one == id))
}

fn move_marks(conn: &Connection, thread_id: &str, marks: &Value, removed: &[String], last_kept: Option<&str>) -> Result<Value> {
    let within = |key: &str, field: &str| -> Vec<Value> {
        marks[key].as_array().into_iter().flatten().filter(|mark| removes(removed, mark, field)).cloned().collect()
    };
    let (reads, baselines, pins) = (within("reads", "through"), within("baselines", "through"), within("pins", "message"));
    for read in &reads {
        conn.execute(
            "UPDATE projection_thread_reads SET through_message_id = ? WHERE thread_id = ? AND member_id = ?",
            params![last_kept, thread_id, read["member"].as_str()],
        )?;
    }
    if !baselines.is_empty() {
        conn.execute("UPDATE projection_thread_read_baselines SET through_message_id = ? WHERE thread_id = ?", params![last_kept, thread_id])?;
    }
    for pin in &pins {
        tm::unpin_thread_message(conn, thread_id, pin["message"].as_str().unwrap_or(""))?;
    }
    Ok(json!({ "reads": reads, "baselines": baselines, "pins": pins, "lastKept": last_kept }))
}

fn restore_marks(conn: &Connection, thread_id: &str, marks: &Value) -> Result<()> {
    let last_kept = marks["lastKept"].as_str();
    for read in marks["reads"].as_array().into_iter().flatten() {
        conn.execute(
            "UPDATE projection_thread_reads SET through_message_id = ? WHERE thread_id = ? AND member_id = ? AND through_message_id IS ?",
            params![read["through"].as_str(), thread_id, read["member"].as_str(), last_kept],
        )?;
    }
    for baseline in marks["baselines"].as_array().into_iter().flatten() {
        conn.execute(
            "UPDATE projection_thread_read_baselines SET through_message_id = ? WHERE thread_id = ? AND through_message_id IS ?",
            params![baseline["through"].as_str(), thread_id, last_kept],
        )?;
    }
    for pin in marks["pins"].as_array().into_iter().flatten() {
        conn.execute(
            "INSERT OR IGNORE INTO projection_pinned_thread_messages
               (thread_id, message_id, pinned_at, pinned_by_kind, pinned_by_id, pinned_by_name) VALUES (?, ?, ?, ?, ?, ?)",
            params![thread_id, pin["message"].as_str(), pin["at"].as_str(), pin["kind"].as_str(), pin["id"].as_str(), pin["name"].as_str()],
        )?;
    }
    Ok(())
}

fn owned(conn: &Connection, thread_id: &str, agent_id: &str) -> Result<()> {
    let owner: Option<String> =
        conn.query_row("SELECT agent_id FROM projection_threads WHERE thread_id = ?", [thread_id], |row| row.get(0)).optional()?;
    if owner.as_deref() == Some(agent_id) { Ok(()) } else { Err(failure("Unknown agent for a chat rewind.")) }
}

fn set_state(conn: &Connection, rewind_id: &str, from: &str, to: &str, now: &str) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE projection_thread_rewinds SET state = ?, updated_at = ? WHERE rewind_id = ? AND state = ?",
        params![to, now, rewind_id, from],
    )?;
    Ok(changed == 1)
}

pub struct NewRewind<'a> {
    pub id: &'a str,
    pub agent_id: &'a str,
    pub thread_id: &'a str,
    pub target_message_id: &'a str,
    pub message_ids: &'a [String],
    pub detail: Value,
    pub now: &'a str,
}

pub fn rewind(db: &CodeBotDb, new: &NewRewind<'_>) -> Result<i64> {
    let (thread_id, now) = (new.thread_id, new.now);
    let change = json!({ "rewindId": new.id, "messageId": new.target_message_id });
    let body = object(vec![
        ("detail", change.clone()),
        ("changedMessages", json!([])),
        ("removedMessageIds", json!(new.message_ids)),
        ("activeTurnId", Value::Null),
    ]);
    let outcome = db.dispatch(&format!("conversation:rewind:{}", new.id), &[event(thread_id, REWOUND_EVENT, &body, Some(now.into()))?], |db, sequences| {
        let conn = db.connection();
        let sequence = sequences.first().copied().unwrap_or(0);
        owned(conn, thread_id, new.agent_id)?;
        let previous = newest_open(conn, thread_id)?;
        if let Some(previous) = &previous {
            set_state(conn, &previous.id, "open", "superseded", now)?;
        }
        let last_kept = messages_around(conn, thread_id, new.target_message_id)?
            .iter()
            .filter(|row| !row.removed)
            .filter_map(|row| text(&row.message, "id").map(str::to_string))
            .next_back();
        let marks = move_marks(conn, thread_id, &marks_of(conn, thread_id)?, new.message_ids, last_kept.as_deref())?;
        let sessions: Vec<String> = {
            let mut statement = conn.prepare("SELECT id FROM projection_provider_sessions WHERE thread_id = ? AND state = 'active'")?;
            statement.query_map([thread_id], |row| row.get(0))?.collect::<std::result::Result<_, _>>()?
        };
        let mut detail = new.detail.clone();
        detail["marks"] = marks;
        detail["sessions"] = json!(sessions);
        detail["previousRewindId"] = json!(previous.map(|previous| previous.id));
        conn.execute(
            "INSERT INTO projection_thread_rewinds
               (rewind_id, thread_id, agent_id, target_message_id, state, message_count, detail_json, created_at, updated_at)
             VALUES (?, ?, ?, ?, 'open', ?, ?, ?, ?)",
            params![new.id, thread_id, new.agent_id, new.target_message_id, new.message_ids.len() as i64, detail.to_string(), now, now],
        )?;
        for id in new.message_ids {
            conn.execute(
                "INSERT INTO projection_rewound_messages (rewind_id, message_id, ordinal, message_json)
                 SELECT ?, message_id, ordinal, message_json FROM projection_thread_messages WHERE thread_id = ? AND message_id = ?",
                params![new.id, thread_id, id],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO projection_deleted_thread_messages (thread_id, message_id, deleted_at) VALUES (?, ?, ?)",
                params![thread_id, id, now],
            )?;
            conn.execute("DELETE FROM projection_attachments WHERE owner_kind = 'thread-message' AND owner_id = ?", [format!("{thread_id}:{id}")])?;
            conn.execute("DELETE FROM projection_thread_messages WHERE thread_id = ? AND message_id = ?", params![thread_id, id])?;
        }
        tm::refresh_thread_order(conn, thread_id)?;
        conn.execute(
            "UPDATE projection_provider_sessions SET state = 'inactive', updated_at = ?, last_event_sequence = ? WHERE thread_id = ? AND state = 'active'",
            params![now, sequence, thread_id],
        )?;
        conn.execute(
            "UPDATE projection_threads SET active_turn_id = NULL, updated_at = ?, last_event_sequence = ? WHERE thread_id = ?",
            params![now, sequence, thread_id],
        )?;
        insert_activity(conn, &format!("rewind:{}", new.id), thread_id, &Value::Null, REWOUND_EVENT, &change, now, sequence)?;
        Ok(json!(sequence))
    })?;
    Ok(number(outcome))
}

/// A message that this version cannot read goes back as it is.
fn restore_unreadable(conn: &Connection, rewind: &Rewind, message_id: &str, now: &str, sequence: i64) -> Result<()> {
    let field = |name: &str| format!("CASE json_type(message_json, '$.{name}') WHEN 'text' THEN json_extract(message_json, '$.{name}') END");
    let sql = format!(
        "INSERT OR REPLACE INTO projection_thread_messages
           (thread_id, message_id, turn_id, author, status, item_type, created_at, ordinal, message_json, last_event_sequence)
         SELECT ?1, message_id, {}, COALESCE({}, 'system'), COALESCE({}, 'completed'), {}, COALESCE({}, ?2), ordinal, message_json, ?3
         FROM projection_rewound_messages WHERE rewind_id = ?4 AND message_id = ?5",
        field("turnId"),
        field("author"),
        field("status"),
        field("itemType"),
        field("createdAt"),
    );
    conn.execute(&sql, params![rewind.thread_id, now, sequence, rewind.id, message_id])?;
    Ok(())
}

pub fn undo(db: &CodeBotDb, rewind: &Rewind, now: &str) -> Result<(i64, Vec<Value>)> {
    let conn = db.connection();
    let thread_id = rewind.thread_id.as_str();
    let rows: Vec<(i64, String, Option<Value>)> = {
        let mut statement =
            conn.prepare("SELECT ordinal, message_id, message_json FROM projection_rewound_messages WHERE rewind_id = ? ORDER BY ordinal, message_id")?;
        let rows = statement.query_map([&rewind.id], |row| {
            let id: String = row.get(1)?;
            let message = readable_message(thread_id, &id, &row.get::<_, String>(2)?);
            Ok((row.get(0)?, id, message))
        })?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    let messages: Vec<Value> = rows.iter().filter_map(|(_, _, message)| message.clone()).collect();
    let change = json!({ "rewindId": rewind.id });
    let body = object(vec![
        ("detail", change.clone()),
        ("changedMessages", json!(messages)),
        ("removedMessageIds", json!([])),
        ("activeTurnId", Value::Null),
    ]);
    let outcome = db.dispatch(&format!("conversation:rewind-undo:{}", rewind.id), &[event(thread_id, REWIND_UNDONE_EVENT, &body, Some(now.into()))?], |db, sequences| {
        let conn = db.connection();
        let sequence = sequences.first().copied().unwrap_or(0);
        owned(conn, thread_id, &rewind.agent_id)?;
        if !set_state(conn, &rewind.id, "open", "undone", now)? {
            return Err(failure("This rewind is not open."));
        }
        for (ordinal, id, message) in &rows {
            conn.execute("DELETE FROM projection_deleted_thread_messages WHERE thread_id = ? AND message_id = ?", params![thread_id, id])?;
            let Some(message) = message else {
                restore_unreadable(conn, rewind, id, now, sequence)?;
                continue;
            };
            upsert_message(conn, thread_id, message, *ordinal, sequence)?;
            insert_attachments(conn, thread_id, message, sequence, true)?;
        }
        tm::refresh_thread_order(conn, thread_id)?;
        restore_marks(conn, thread_id, &rewind.detail["marks"])?;
        for session in rewind.detail["sessions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            conn.execute(
                "UPDATE projection_provider_sessions SET state = 'active', updated_at = ?, last_event_sequence = ? WHERE id = ? AND thread_id = ?",
                params![now, sequence, session, thread_id],
            )?;
        }
        if let Some(previous) = rewind.detail["previousRewindId"].as_str() {
            set_state(conn, previous, "superseded", "open", now)?;
        }
        conn.execute(
            "UPDATE projection_threads SET updated_at = ?, last_event_sequence = ? WHERE thread_id = ?",
            params![now, sequence, thread_id],
        )?;
        insert_activity(conn, &format!("rewind-undo:{}", rewind.id), thread_id, &Value::Null, REWIND_UNDONE_EVENT, &change, now, sequence)?;
        Ok(json!(sequence))
    })?;
    Ok((number(outcome), messages))
}

pub fn rewound_messages(conn: &Connection, rewind_id: &str) -> Result<Vec<Value>> {
    rows_as_json(conn, "SELECT message_json FROM projection_rewound_messages WHERE rewind_id = ? ORDER BY ordinal, message_id", rewind_id)
}

pub fn mark_used(conn: &Connection, rewind_id: &str, now: &str) -> Result<()> {
    set_state(conn, rewind_id, "open", "used", now)?;
    Ok(())
}

pub fn close_open(conn: &Connection, thread_id: &str, now: &str) -> Result<()> {
    conn.execute(
        "UPDATE projection_thread_rewinds SET state = 'used', updated_at = ? WHERE thread_id = ? AND state IN ('open', 'superseded')",
        params![now, thread_id],
    )?;
    Ok(())
}

pub fn delete_of_thread(conn: &Connection, thread_id: &str) -> Result<()> {
    conn.execute("DELETE FROM projection_thread_rewinds WHERE thread_id = ?", [thread_id])?;
    Ok(())
}

pub fn has_newer_request(conn: &Connection, rewind: &Rewind) -> Result<bool> {
    let found = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM projection_thread_messages
           WHERE thread_id = ? AND created_at > ? AND json_extract(message_json, '$.author') NOT IN ('assistant', 'system'))",
        params![rewind.thread_id, rewind.created_at],
        |row| row.get(0),
    )?;
    Ok(found)
}
