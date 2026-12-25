//! Thread tables, piece 3 (WIP, not routed from TypeScript yet): provider sessions, storage usage queries and
//! the agent history read. Ports of `database/provider-sessions.ts`, `storage-usage-queries.ts` and
//! `agent-history-queries.ts`. Ids and times come from the TypeScript caller (as for thread summaries) so the
//! stored rows can be compared byte for byte.

use crate::schema::{DbError, Result};
use crate::store::{CodeBotDb, EventInput};
use crate::unreadable_messages::readable_message;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::{Map, Value, json};

const AGENT_PROVIDERS: [&str; 18] = [
    "codex", "claude", "grok", "opencode", "antigravity", "cursor", "cline", "pi", "muse", "inception", "deepseek", "openrouter",
    "hermes", "acp", "kimi", "devin", "copilot", "mistral",
];

pub(crate) fn is_agent_provider(value: &str) -> bool {
    AGENT_PROVIDERS.contains(&value)
}

fn msg(text: impl Into<String>) -> DbError {
    DbError::Message(text.into())
}

const SESSION_COLUMNS: &str = "id, thread_id, provider, external_session_id, model, effort, state, created_at, updated_at, resume_cursor";

fn session_json(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let get = |i: usize| row.get::<_, String>(i);
    Ok(json!({
        "id": get(0)?,
        "threadId": get(1)?,
        "provider": get(2)?,
        "externalSessionId": get(3)?,
        "model": get(4)?,
        "effort": get(5)?,
        "state": get(6)?,
        "createdAt": get(7)?,
        "updatedAt": get(8)?,
        "resumeCursor": row.get::<_, Option<String>>(9)?,
    }))
}

fn checked_state(value: &Value) -> Result<()> {
    match value["state"].as_str() {
        Some("active" | "inactive" | "failed") => Ok(()),
        _ => Err(msg("Invalid provider session state column.")),
    }
}

pub struct ProviderSessions<'a> {
    db: &'a CodeBotDb,
}

impl<'a> ProviderSessions<'a> {
    pub fn new(db: &'a CodeBotDb) -> Self {
        Self { db }
    }

    fn conn(&self) -> &Connection {
        self.db.connection()
    }

    pub fn active(&self, thread_id: &str, provider: &str) -> Result<Option<Value>> {
        let row = self
            .conn()
            .query_row(
                &format!(
                    "SELECT {SESSION_COLUMNS} FROM projection_provider_sessions
           WHERE thread_id = ? AND provider = ? AND state = 'active'
           ORDER BY created_at DESC, last_event_sequence DESC LIMIT 1"
                ),
                params![thread_id, provider],
                session_json,
            )
            .optional()?;
        if let Some(session) = &row {
            if !is_agent_provider(session["provider"].as_str().unwrap_or("")) {
                return Err(msg("Invalid provider column."));
            }
            checked_state(session)?;
        }
        Ok(row)
    }

    /// Sessions of an unknown provider are skipped (TypeScript logs one warning per id).
    pub fn list(&self, thread_id: &str) -> Result<Vec<Value>> {
        let mut statement = self.conn().prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM projection_provider_sessions
           WHERE thread_id = ? ORDER BY created_at, last_event_sequence"
        ))?;
        let rows = statement.query_map([thread_id], session_json)?;
        let mut out = Vec::new();
        for row in rows {
            let session = row?;
            if !is_agent_provider(session["provider"].as_str().unwrap_or("")) {
                continue;
            }
            checked_state(&session)?;
            out.push(session);
        }
        Ok(out)
    }

    pub fn ids(&self, external_session_id: Option<&str>) -> Result<Vec<String>> {
        let mut statement = self.conn().prepare("SELECT id FROM projection_provider_sessions WHERE ? IS NULL OR external_session_id = ?")?;
        let rows = statement.query_map(params![external_session_id, external_session_id], |row| row.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn external_ids(&self) -> Result<Vec<String>> {
        let mut statement = self.conn().prepare("SELECT DISTINCT external_session_id FROM projection_provider_sessions")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn active_threads(&self, agent_id: &str) -> Result<Vec<String>> {
        let mut statement = self.conn().prepare(
            "SELECT DISTINCT session.thread_id
           FROM projection_provider_sessions session
           JOIN projection_threads thread ON thread.thread_id = session.thread_id
           WHERE thread.agent_id = ? AND session.state = 'active'",
        )?;
        let rows = statement.query_map([agent_id], |row| row.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// `bindProviderSession`. `session` is the object TypeScript made (id, times, resume cursor);
    /// `payload_json` is `JSON.stringify(session)`.
    pub fn bind(&self, session: &Value, payload_json: &str) -> Result<Value> {
        let text = |key: &str| session[key].as_str().map(str::to_string);
        let provider = text("provider").unwrap_or_default();
        if !is_agent_provider(&provider) {
            return Err(msg("Unknown provider for a provider session."));
        }
        let (thread_id, external, now) = (text("threadId").unwrap_or_default(), text("externalSessionId").unwrap_or_default(), text("createdAt").unwrap_or_default());
        let outcome = self.db.dispatch(
            &format!("provider-session:bind:{thread_id}:{provider}:{external}"),
            &[EventInput {
                aggregate_type: "thread".into(),
                aggregate_id: thread_id.clone(),
                event_type: "provider-session.bound".into(),
                payload_json: payload_json.into(),
                // TypeScript uses the same clock reading for the event as for the session time.
                occurred_at: Some(now.clone()),
            }],
            |db, sequences| {
                db.connection().execute(
                    "UPDATE projection_provider_sessions SET state = 'inactive', updated_at = ?
           WHERE thread_id = ? AND state = 'active'",
                    params![now, thread_id],
                )?;
                db.connection().execute(
                    "INSERT INTO projection_provider_sessions (
            id, thread_id, provider, external_session_id, model, effort, state,
            created_at, updated_at, resume_cursor, last_event_sequence
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        text("id"),
                        thread_id,
                        provider,
                        external,
                        text("model"),
                        text("effort"),
                        text("state"),
                        text("createdAt"),
                        text("updatedAt"),
                        text("resumeCursor"),
                        sequences.first().copied().unwrap_or(0)
                    ],
                )?;
                Ok(session.clone())
            },
        )?;
        Ok(match outcome {
            crate::store::DispatchOutcome::Done(value) | crate::store::DispatchOutcome::Replayed(value) => value,
        })
    }

    /// `deactivateProviderSessions`: `command_id` and `now` come from TypeScript.
    pub fn deactivate(&self, thread_id: &str, command_id: &str, now: &str) -> Result<()> {
        let active: Vec<String> =
            self.list(thread_id)?.iter().filter(|s| s["state"] == "active").filter_map(|s| s["id"].as_str().map(str::to_string)).collect();
        if active.is_empty() {
            return Ok(());
        }
        self.db.dispatch(
            command_id,
            &[EventInput {
                aggregate_type: "thread".into(),
                aggregate_id: thread_id.into(),
                event_type: "provider-session.deactivated".into(),
                payload_json: json!({ "sessionIds": active }).to_string(),
                occurred_at: None,
            }],
            |db, sequences| {
                db.connection().execute(
                    "UPDATE projection_provider_sessions
           SET state = 'inactive', updated_at = ?, last_event_sequence = ?
           WHERE thread_id = ? AND state = 'active'",
                    params![now, sequences.first().copied().unwrap_or(0), thread_id],
                )?;
                Ok(Value::Null)
            },
        )?;
        Ok(())
    }

    pub fn update_config(&self, session_id: &str, thread_id: &str, model: &str, effort: &str, now: &str) -> Result<()> {
        self.db.dispatch(
            &format!("provider-session:config:{session_id}:{model}:{effort}"),
            &[EventInput {
                aggregate_type: "thread".into(),
                aggregate_id: thread_id.into(),
                event_type: "provider-session.config-updated".into(),
                payload_json: json!({ "sessionId": session_id, "model": model, "effort": effort }).to_string(),
                occurred_at: None,
            }],
            |db, sequences| {
                db.connection().execute(
                    "UPDATE projection_provider_sessions
           SET model = ?, effort = ?, updated_at = ?, last_event_sequence = ? WHERE id = ?",
                    params![model, effort, now, sequences.first().copied().unwrap_or(0), session_id],
                )?;
                Ok(Value::Null)
            },
        )?;
        Ok(())
    }
}

// ---- storage usage queries

pub fn storage_threads(conn: &Connection, agent_id: Option<&str>) -> Result<Vec<Value>> {
    let filter = if agent_id.is_some() { "AND agent_id = ?" } else { "" };
    let mut statement = conn.prepare(&format!(
        "SELECT thread_id, agent_id, title FROM projection_threads
     WHERE thread_id NOT IN (SELECT thread_id FROM projection_channel_contexts) {filter}
     ORDER BY thread_id"
    ))?;
    let map = |row: &rusqlite::Row<'_>| Ok(json!({ "threadId": row.get::<_, String>(0)?, "agentId": row.get::<_, String>(1)?, "title": row.get::<_, String>(2)? }));
    let rows = match agent_id {
        Some(id) => statement.query_map([id], map)?.collect::<std::result::Result<Vec<_>, _>>()?,
        None => statement.query_map([], map)?.collect::<std::result::Result<Vec<_>, _>>()?,
    };
    Ok(rows)
}

pub fn storage_thread_size(conn: &Connection, thread_id: &str) -> Result<Value> {
    let (count, bytes): (i64, i64) = conn.query_row(
        "SELECT COUNT(*) AS message_count, COALESCE(SUM(length(CAST(message_json AS BLOB))), 0) AS bytes
         FROM projection_thread_messages WHERE thread_id = ?",
        [thread_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(json!({ "messageCount": count, "bytes": bytes }))
}

pub fn storage_placement_page(conn: &Connection, after_id: &str, limit: i64) -> Result<Value> {
    let mut statement = conn.prepare(
        "SELECT attachment_id, owner_id, created_at FROM projection_attachments
         WHERE owner_kind = 'thread-message' AND attachment_id > ?
         ORDER BY attachment_id LIMIT ?",
    )?;
    let rows: Vec<(String, String, String)> =
        statement.query_map(params![after_id, limit], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<std::result::Result<_, _>>()?;
    let mut placements = Vec::new();
    for (row_id, owner_id, created_at) in &rows {
        let units: Vec<u16> = owner_id.encode_utf16().collect();
        let Some(separator) = units.iter().position(|u| *u == u16::from(b':')) else { continue };
        if separator == 0 || !row_id.starts_with(&format!("{owner_id}:")) {
            continue;
        }
        let attachment_id = &row_id[owner_id.len() + 1..];
        let message_id = String::from_utf16_lossy(&units[separator + 1..]);
        if attachment_id.is_empty() || message_id.is_empty() {
            continue;
        }
        placements.push(json!({
            "attachmentId": attachment_id,
            "threadId": String::from_utf16_lossy(&units[..separator]),
            "messageId": message_id,
            "createdAt": created_at,
        }));
    }
    let next = match rows.last() {
        Some(last) if rows.len() as i64 >= limit => Value::String(last.0.clone()),
        _ => Value::Null,
    };
    Ok(json!({ "placements": placements, "nextId": next }))
}

// ---- agent history

const ORDERED_THREAD_MESSAGES: &str = "WITH ordered AS (
  SELECT created_at, ordinal, message_id, author, item_type, group_start, group_first, group_id, turn_rank
  FROM projection_thread_messages WHERE thread_id = ?
)";
const ORDER_KEY_COLUMNS: &str = "group_start, group_first, group_id, turn_rank, created_at, ordinal, message_id";
const ORDER_KEY_DESC: &str = "group_start DESC, group_first DESC, group_id DESC, turn_rank DESC, created_at DESC, ordinal DESC, message_id DESC";

/// `AgentHistoryQueries.read`. `selection`: `{before?, messageId?, author?, outgoing?, acrossResets?, limit}`.
pub fn read_agent_history(conn: &Connection, agent_id: &str, thread_id: &str, selection: &Value) -> Result<Value> {
    let owner: Option<i64> = conn
        .query_row("SELECT 1 FROM projection_threads WHERE thread_id = ? AND agent_id = ?", params![thread_id, agent_id], |r| r.get(0))
        .optional()?;
    if owner.is_none() {
        return Err(msg("History is unavailable in this conversation."));
    }
    let cte = format!(
        "{ORDERED_THREAD_MESSAGES}, visible AS (
      SELECT ordered.*, message.message_json FROM ordered
      JOIN projection_thread_messages message ON message.thread_id = ? AND message.message_id = ordered.message_id
    ), boundary AS (
      SELECT * FROM visible WHERE item_type = ? AND author = 'system'
      AND json_extract(message_json, '$.source') = 'system' AND json_extract(message_json, '$.status') = 'completed'
      ORDER BY {ORDER_KEY_DESC} LIMIT 1
    ), allowed AS (
      SELECT * FROM visible WHERE ? OR NOT EXISTS (SELECT 1 FROM boundary)
      OR ({ORDER_KEY_COLUMNS}) > (SELECT {ORDER_KEY_COLUMNS} FROM boundary)
    )"
    );
    let text = |key: &str| selection.get(key).and_then(Value::as_str).map(str::to_string);
    let flag = |key: &str| i64::from(selection.get(key).and_then(Value::as_bool).unwrap_or(false));
    let bindings: Vec<Sql> =
        vec![Sql::Text(thread_id.into()), Sql::Text(thread_id.into()), Sql::Text("context-reset".into()), Sql::Integer(flag("acrossResets"))];
    let with = |extra: Vec<Sql>| params_from_iter(bindings.iter().cloned().chain(extra));

    let reset: Option<String> =
        conn.query_row(&format!("{cte} SELECT message_id FROM boundary"), with(vec![]), |row| row.get(0)).optional()?;
    let before_arg = text("before");
    let message_arg = text("messageId");
    let anchor_id = message_arg.clone().or_else(|| before_arg.clone());
    let anchor: Option<String> = match &anchor_id {
        None => None,
        Some(id) => {
            let direct: Option<String> = conn
                .query_row(&format!("{cte} SELECT message_id FROM allowed WHERE message_id = ?"), with(vec![Sql::Text(id.clone())]), |row| row.get(0))
                .optional()?;
            match direct {
                Some(found) => Some(found),
                None => conn
                    .query_row(
                        &format!(
                            "{cte} SELECT message_id FROM allowed WHERE json_extract(message_json, '$.exchange.messageId') = ?
              ORDER BY {ORDER_KEY_DESC} LIMIT 1"
                        ),
                        with(vec![Sql::Text(id.clone())]),
                        |row| row.get(0),
                    )
                    .optional()?,
            }
        }
    };
    if anchor_id.is_some() && anchor.is_none() {
        return Err(msg("History reference is unavailable. Read recent history again."));
    }
    let opt = |value: Option<String>| value.map_or(Sql::Null, Sql::Text);
    let message_id = if message_arg.is_some() { anchor.clone() } else { None };
    let before = if before_arg.is_some() { anchor.clone() } else { None };
    let author = text("author");
    let limit = selection.get("limit").and_then(Value::as_i64).unwrap_or(0);
    let sql = format!(
        "{cte}
      SELECT message_id, message_json,
        COALESCE(({ORDER_KEY_COLUMNS}) < (SELECT {ORDER_KEY_COLUMNS} FROM boundary), 0) AS before_reset,
        (SELECT provider_session_id FROM projection_turns WHERE thread_id = ? AND turn_id = json_extract(allowed.message_json, '$.turnId')) AS provider_session_id
      FROM allowed WHERE (author IN ('user', 'assistant', 'agent') OR (? AND author = 'system'
          AND item_type = 'agent-exchange' AND json_extract(message_json, '$.exchange.direction') = 'outgoing'))
        AND COALESCE(item_type, '') NOT IN ('commentary', 'agent_welcome', 'channel_resume')
        AND COALESCE(json_extract(message_json, '$.delivery.status'), 'completed') IN ('completed', 'failed', 'interrupted')
        AND (? IS NULL OR author = ?)
        AND (? IS NULL OR message_id = ?)
        AND (? IS NULL OR ({ORDER_KEY_COLUMNS}) < (SELECT {ORDER_KEY_COLUMNS} FROM allowed WHERE message_id = ?))
      ORDER BY {ORDER_KEY_DESC} LIMIT ?"
    );
    let extra = vec![
        Sql::Text(thread_id.into()),
        Sql::Integer(flag("outgoing")),
        opt(author.clone()),
        opt(author),
        opt(message_id.clone()),
        opt(message_id),
        opt(before.clone()),
        opt(before),
        Sql::Integer(limit),
    ];
    let mut statement = conn.prepare(&sql)?;
    let rows: Vec<(String, String, i64, Option<String>)> =
        statement.query_map(with(extra), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect::<std::result::Result<_, _>>()?;
    let mut messages = Vec::new();
    for (message_id, message_json, before_reset, provider_session_id) in rows {
        let Some(message) = readable_message(thread_id, &message_id, &message_json) else { continue };
        let mut item = Map::new();
        item.insert("message".into(), message);
        item.insert("providerSessionId".into(), provider_session_id.map_or(Value::Null, Value::String));
        item.insert("beforeReset".into(), Value::Bool(before_reset == 1));
        messages.push(Value::Object(item));
    }
    Ok(json!({ "resetMessageId": reset, "messages": messages }))
}

/// `AgentHistoryQueries.turnTrace`: the stored trace when it passes `isConversationTurnTrace`.
pub fn turn_trace(conn: &Connection, thread_id: &str, turn_id: &str) -> Result<Option<Value>> {
    let text: Option<Option<String>> = conn
        .query_row(
            "SELECT json_extract(message_json, '$.trace') AS trace FROM projection_thread_messages
          WHERE thread_id = ? AND turn_id = ? AND json_type(message_json, '$.trace') = 'object' LIMIT 1",
            params![thread_id, turn_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(Some(text)) = text else { return Ok(None) };
    let trace = crate::line_json::parse_stored(&text)?;
    Ok(crate::validators::is_conversation_turn_trace(Some(&trace)).then_some(trace))
}
