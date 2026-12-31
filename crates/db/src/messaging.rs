//! Messaging stores (`messaging/messaging-store.ts`, `messaging/messaging-history-store.ts`; tables
//! `projection_messaging_connections|threads|allowed_roles|allowed_senders|pings|history`), behind
//! `CODEBOT_RUST_DB_MESSAGING`.
//!
//! Split (same as the workflow stores): TypeScript decodes rows, owns ids and the clock and the platform logic; Rust runs
//! the SQL. Single statements are a named catalogue (`db:messaging.q`, input `{op, args}`; `args` are the positional
//! parameters the TypeScript code binds). What TypeScript ran as one transaction (`withTransaction`, `dispatch`) is one
//! endpoint each: `replaceAllowedRoles`, `savePings`, `ensureLink`, `deleteForAgent`, `historyTrimFiles`. `historyRecent`
//! is the paged read behind `MessagingHistoryStore.recent` (TypeScript stops reading when its filter says so).
//!
//! A Rust caller (the messaging crate) can call `messaging::call(db, "q", &json!({"op": "...", "args": [...]}))`.

use crate::area_sql::{Mode, delete_aggregate_history, delete_thread_attachments, flag, int, opt, query, run_catalogue, s};
use crate::line_json::parse_stored;
use crate::schema::{DbError, Result, now_iso, with_transaction};
use crate::store::{CodeBotDb, EventInput};
use rusqlite::{params, types::Value as Sql};
use serde_json::{Value, json};

pub const METHODS: &[&str] = &[
    "q",
    "replaceAllowedRoles",
    "savePings",
    "ensureLink",
    "deleteForAgent",
    "historyRecent",
    "historyTrimFiles",
];

const HISTORY_ENTRY: &str = "message_id, author_name, text, sent_at, files_json";

/// The statement catalogue: `(op, mode, sql)`.
pub fn statement(op: &str) -> Option<(Mode, String)> {
    let run = |sql: &str| Some((Mode::Run, sql.to_string()));
    let get = |sql: &str| Some((Mode::Get, sql.to_string()));
    let all = |sql: &str| Some((Mode::All, sql.to_string()));
    match op {
        // messaging-store.ts
        "connections" => all("SELECT * FROM projection_messaging_connections ORDER BY created_at"),
        "connectionForWorkspace" => get("SELECT * FROM projection_messaging_connections WHERE platform = ? AND workspace_id = ?"),
        "connection" => get("SELECT * FROM projection_messaging_connections WHERE connection_id = ?"),
        "insertConnection" => run(
            "INSERT INTO projection_messaging_connections
               (connection_id, platform, workspace_id, workspace_name, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, 0, ?, ?)",
        ),
        "updateConnection" => run(
            "UPDATE projection_messaging_connections
             SET enabled = ?, workspace_name = ?, bot_user_id = ?, app_id = ?, orchestrator_agent_id = ?,
                 last_error_code = ?, updated_at = ?
             WHERE connection_id = ?",
        ),
        "changeConnection" => run(
            "UPDATE projection_messaging_connections
             SET enabled = CASE WHEN ? THEN ? ELSE enabled END,
                 workspace_name = CASE WHEN ? THEN ? ELSE workspace_name END,
                 bot_user_id = CASE WHEN ? THEN ? ELSE bot_user_id END,
                 app_id = CASE WHEN ? THEN ? ELSE app_id END,
                 orchestrator_agent_id = CASE WHEN ? THEN ? ELSE orchestrator_agent_id END,
                 last_error_code = CASE WHEN ? THEN ? ELSE last_error_code END,
                 updated_at = ?
             WHERE connection_id = ?",
        ),
        "allowedRoles" => all(
            "SELECT role_id, role_name FROM projection_messaging_allowed_roles
             WHERE connection_id = ? ORDER BY created_at, role_name, role_id",
        ),
        "allowedSenders" => all(
            "SELECT sender_id, kind, name, mode FROM projection_messaging_allowed_senders
             WHERE connection_id = ? ORDER BY created_at, name, sender_id",
        ),
        "setSenderMode" => run("UPDATE projection_messaging_allowed_senders SET mode = ? WHERE connection_id = ? AND sender_id = ?"),
        "addSender" => run(
            "INSERT INTO projection_messaging_allowed_senders (connection_id, sender_id, kind, name, created_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(connection_id, sender_id) DO UPDATE SET name = excluded.name",
        ),
        "removeSender" => run("DELETE FROM projection_messaging_allowed_senders WHERE connection_id = ? AND sender_id = ?"),
        "pings" => all(
            "SELECT user_id, agent_id, text, created_at FROM projection_messaging_pings
             WHERE connection_id = ? AND platform_channel_id = ? AND thread_key = ?",
        ),
        "link" => get("SELECT * FROM projection_messaging_threads WHERE link_id = ?"),
        "linkByKey" => get(
            "SELECT * FROM projection_messaging_threads
             WHERE connection_id = ? AND platform_channel_id = ? AND thread_key = ?",
        ),
        "linkForThread" => get("SELECT * FROM projection_messaging_threads WHERE thread_id = ?"),
        "links" => all("SELECT * FROM projection_messaging_threads WHERE agent_id = ? ORDER BY updated_at DESC, link_id LIMIT ?"),
        "executionThreads" => all("SELECT agent_id, thread_id FROM projection_messaging_threads"),
        "touch" => run("UPDATE projection_messaging_threads SET updated_at = ? WHERE link_id = ?"),
        "touchCursor" => run("UPDATE projection_messaging_threads SET updated_at = ?, history_cursor = ? WHERE link_id = ?"),
        "threadIdsForAgent" => all("SELECT thread_id FROM projection_messaging_threads WHERE agent_id = ?"),
        // messaging-history-store.ts
        "hSave" => run(
            "INSERT INTO projection_messaging_history
               (connection_id, platform_channel_id, message_id, thread_key, author_id, author_name, text, sent_at,
                files_json, saved_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(connection_id, platform_channel_id, message_id) DO NOTHING",
        ),
        "hSeq" => get(
            "SELECT seq FROM projection_messaging_history
             WHERE connection_id = ? AND platform_channel_id = ? AND message_id = ? AND thread_key = ?",
        ),
        "hBetween" => all(&format!(
            "SELECT {HISTORY_ENTRY} FROM projection_messaging_history
             WHERE connection_id = ? AND platform_channel_id = ? AND thread_key = ? AND seq > ? AND seq < ?
             ORDER BY seq DESC LIMIT ?"
        )),
        "hLatest" => all(
            "SELECT message_id, thread_key, author_name, text, sent_at, files_json FROM projection_messaging_history
             WHERE connection_id = ? AND platform_channel_id = ? ORDER BY seq DESC LIMIT ?",
        ),
        "hFiles" => get(
            "SELECT files_json FROM projection_messaging_history
             WHERE connection_id = ? AND platform_channel_id = ? AND message_id = ?",
        ),
        "hSetFiles" => run(
            "UPDATE projection_messaging_history SET files_json = ?
             WHERE connection_id = ? AND platform_channel_id = ? AND message_id = ?",
        ),
        "hPrune" => all("DELETE FROM projection_messaging_history WHERE saved_at < ? RETURNING files_json"),
        "hForgetMessage" => all(
            "DELETE FROM projection_messaging_history
             WHERE connection_id = ? AND platform_channel_id = ? AND message_id = ? AND author_id = ?
             RETURNING files_json",
        ),
        "hEdit" => run(
            "UPDATE projection_messaging_history SET text = ?
             WHERE connection_id = ? AND platform_channel_id = ? AND message_id = ? AND author_id = ?",
        ),
        "hForget" => all("DELETE FROM projection_messaging_history WHERE connection_id = ? RETURNING files_json"),
        _ => None,
    }
}

fn texts(value: &Value, key: &str) -> Vec<String> {
    value.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
}

fn now_of(input: &Value) -> String {
    opt(input, "now").map_or_else(now_iso, str::to_string)
}

fn replace_allowed_roles(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let connection_id = s(input, "connectionId");
    let roles = input.get("roles").and_then(Value::as_array).cloned().unwrap_or_default();
    let now = now_of(input);
    with_transaction(conn, || {
        let kept: Vec<&str> = roles.iter().map(|role| s(role, "id")).collect();
        let current = query(
            conn,
            "SELECT role_id FROM projection_messaging_allowed_roles WHERE connection_id = ? ORDER BY created_at, role_name, role_id",
            vec![Sql::Text(connection_id.to_string())],
        )?;
        for row in current {
            let id = s(&row, "role_id");
            if !kept.contains(&id) {
                conn.execute("DELETE FROM projection_messaging_allowed_roles WHERE connection_id = ? AND role_id = ?", params![connection_id, id])?;
            }
        }
        for role in &roles {
            conn.execute(
                "INSERT INTO projection_messaging_allowed_roles (connection_id, role_id, role_name, created_at)
                 VALUES (?, ?, ?, ?)
                 ON CONFLICT(connection_id, role_id) DO UPDATE SET role_name = excluded.role_name",
                params![connection_id, s(role, "id"), s(role, "name"), now],
            )?;
        }
        Ok(Value::Null)
    })
}

fn save_pings(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let now = now_of(input);
    with_transaction(conn, || {
        for user_id in texts(input, "userIds") {
            conn.execute(
                "INSERT INTO projection_messaging_pings
                   (connection_id, platform_channel_id, thread_key, user_id, agent_id, text, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(connection_id, platform_channel_id, thread_key, user_id)
                 DO UPDATE SET agent_id = excluded.agent_id, text = excluded.text, created_at = excluded.created_at",
                params![s(input, "connectionId"), s(input, "platformChannelId"), s(input, "threadKey"), user_id, s(input, "agentId"), s(input, "text"), now],
            )?;
        }
        Ok(Value::Null)
    })
}

/// `ensureLink`'s `dispatch`: the `messaging.thread-created` event, the thread row of the agent and the link row.
fn ensure_link(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let now = now_of(input);
    let (link_id, thread_id, agent_id) = (s(input, "linkId"), s(input, "threadId"), s(input, "agentId"));
    let payload = json!({ "agentId": agent_id, "threadId": thread_id });
    let event = EventInput {
        aggregate_type: "messaging-thread".into(),
        aggregate_id: link_id.into(),
        event_type: "messaging.thread-created".into(),
        payload_json: payload.to_string(),
        occurred_at: Some(now.clone()),
    };
    db.dispatch(s(input, "commandId"), &[event], |db, sequences| {
        let conn = db.connection();
        conn.execute(
            "INSERT INTO projection_threads VALUES (?, ?, ?, NULL, ?, ?, ?)",
            params![thread_id, agent_id, s(input, "title"), now, now, sequences.first().copied().unwrap_or(0)],
        )?;
        conn.execute(
            "INSERT INTO projection_messaging_threads
               (link_id, connection_id, agent_id, platform_channel_id, thread_key, is_direct, thread_id, title,
                history_cursor, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?)",
            params![link_id, s(input, "connectionId"), agent_id, s(input, "platformChannelId"), s(input, "threadKey"), flag(input, "isDirect"), thread_id, s(input, "title"), now, now],
        )?;
        Ok(Value::Null)
    })?;
    Ok(Value::Null)
}

/// `deleteForAgent`: reads and the `messaging.agent-deleted` dispatch in one transaction. Returns the connection ids
/// the agent was orchestrator of.
fn delete_for_agent(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let agent_id = s(input, "agentId");
    with_transaction(conn, || {
        let orchestrator_of: Vec<String> = query(
            conn,
            "SELECT connection_id FROM projection_messaging_connections WHERE orchestrator_agent_id = ?",
            vec![Sql::Text(agent_id.to_string())],
        )?
        .iter()
        .map(|row| s(row, "connection_id").to_string())
        .collect();
        let links: Vec<(String, String)> = query(
            conn,
            "SELECT link_id, thread_id FROM projection_messaging_threads WHERE agent_id = ?",
            vec![Sql::Text(agent_id.to_string())],
        )?
        .iter()
        .map(|row| (s(row, "link_id").to_string(), s(row, "thread_id").to_string()))
        .collect();
        let thread_ids: Vec<&String> = links.iter().map(|(_, thread)| thread).collect();
        let event = EventInput {
            aggregate_type: "messaging-agent".into(),
            aggregate_id: agent_id.into(),
            event_type: "messaging.agent-deleted".into(),
            payload_json: json!({ "threadIds": thread_ids }).to_string(),
            occurred_at: Some(now_of(input)),
        };
        db.dispatch(s(input, "commandId"), &[event], |db, _| {
            let conn = db.connection();
            let link_ids: Vec<String> = links.iter().map(|(link, _)| link.clone()).collect();
            delete_aggregate_history(conn, "messaging-thread", &link_ids)?;
            for (_, thread_id) in &links {
                delete_aggregate_history(conn, "thread", std::slice::from_ref(thread_id))?;
                delete_thread_attachments(conn, thread_id)?;
            }
            conn.execute(
                "DELETE FROM projection_messaging_pings WHERE EXISTS (
                   SELECT 1 FROM projection_messaging_threads AS link WHERE link.agent_id = ?
                     AND link.connection_id = projection_messaging_pings.connection_id
                     AND link.platform_channel_id = projection_messaging_pings.platform_channel_id
                     AND link.thread_key = projection_messaging_pings.thread_key)",
                [agent_id],
            )?;
            conn.execute(
                "DELETE FROM projection_messaging_pings WHERE agent_id = ? AND NOT EXISTS (
                   SELECT 1 FROM projection_messaging_threads AS link
                   WHERE link.connection_id = projection_messaging_pings.connection_id
                     AND link.platform_channel_id = projection_messaging_pings.platform_channel_id
                     AND link.thread_key = projection_messaging_pings.thread_key)",
                [agent_id],
            )?;
            conn.execute("DELETE FROM projection_messaging_threads WHERE agent_id = ?", [agent_id])?;
            for (_, thread_id) in &links {
                conn.execute("DELETE FROM projection_threads WHERE thread_id = ?", [thread_id])?;
            }
            conn.execute(
                "UPDATE projection_messaging_connections SET orchestrator_agent_id = NULL WHERE orchestrator_agent_id = ?",
                [agent_id],
            )?;
            Ok(Value::Null)
        })?;
        Ok(json!(orchestrator_of))
    })
}

/// One page of `recent`: `{connectionId, platformChannelId, threadKey?, before?, limit, offset}`.
fn history_recent(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let mut conditions = vec!["connection_id = ?", "platform_channel_id = ?"];
    let mut args = vec![Sql::Text(s(input, "connectionId").to_string()), Sql::Text(s(input, "platformChannelId").to_string())];
    if let Some(thread_key) = opt(input, "threadKey") {
        conditions.push("thread_key = ?");
        args.push(Sql::Text(thread_key.to_string()));
    }
    // TypeScript tests `filter.before` for truthiness: an empty string adds no condition.
    if let Some(before) = opt(input, "before").filter(|b| !b.is_empty()) {
        conditions.push("sent_at < ?");
        args.push(Sql::Text(before.to_string()));
    }
    args.push(Sql::Integer(int(input, "limit").unwrap_or(200)));
    args.push(Sql::Integer(int(input, "offset").unwrap_or(0)));
    let sql = format!(
        "SELECT {HISTORY_ENTRY} FROM projection_messaging_history WHERE {} ORDER BY sent_at DESC, seq DESC LIMIT ? OFFSET ?",
        conditions.join(" AND ")
    );
    Ok(Value::Array(query(db.connection(), &sql, args)?))
}

/// `decodeFiles`: the same filter and field order as TypeScript; an entry with a wrong type is dropped.
fn decode_files(json: &str) -> Vec<Value> {
    let Ok(Value::Array(items)) = parse_stored(json) else { return Vec::new() };
    items
        .into_iter()
        .filter_map(|item| {
            let object = item.as_object()?;
            let text = |key: &str| object.get(key).and_then(Value::as_str).map(String::from);
            let size = object.get("size").filter(|v| v.is_number())?.clone();
            let mut file = serde_json::Map::new();
            file.insert("id".into(), json!(text("id")?));
            file.insert("name".into(), json!(text("name")?));
            file.insert("mimeType".into(), json!(text("mimeType")?));
            file.insert("size".into(), size);
            file.insert("url".into(), json!(text("url")?));
            if let Some(path) = text("path") {
                file.insert("path".into(), json!(path));
            }
            Some(Value::Object(file))
        })
        .collect()
}

fn path_of(file: &Value) -> Option<&str> {
    file.get("path").and_then(Value::as_str).filter(|p| !p.is_empty())
}

fn saved_bytes(files: &[Value]) -> f64 {
    files.iter().filter(|file| path_of(file).is_some()).map(|file| file.get("size").and_then(Value::as_f64).unwrap_or(0.0)).sum()
}

fn history_trim_files(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let max_bytes = input.get("maxBytes").and_then(Value::as_f64).unwrap_or(0.0);
    with_transaction(conn, || {
        let rows = query(
            conn,
            "SELECT seq, files_json FROM projection_messaging_history
             WHERE connection_id = ? AND files_json LIKE '%\"path\":%' ORDER BY seq",
            vec![Sql::Text(s(input, "connectionId").to_string())],
        )?;
        let rows: Vec<(i64, Vec<Value>)> = rows.iter().map(|row| (int(row, "seq").unwrap_or(0), decode_files(s(row, "files_json")))).collect();
        let mut total: f64 = rows.iter().map(|(_, files)| saved_bytes(files)).sum();
        let mut removed: Vec<String> = Vec::new();
        for (seq, files) in &rows {
            if total <= max_bytes {
                break;
            }
            total -= saved_bytes(files);
            removed.extend(files.iter().filter_map(path_of).map(String::from));
            let kept: Vec<Value> = files
                .iter()
                .map(|file| {
                    let mut file = file.clone();
                    if let Some(object) = file.as_object_mut() {
                        object.shift_remove("path");
                    }
                    file
                })
                .collect();
            let text = serde_json::to_string(&kept).map_err(|e| DbError::Message(e.to_string()))?;
            conn.execute("UPDATE projection_messaging_history SET files_json = ? WHERE seq = ?", params![text, seq])?;
        }
        Ok(json!(removed))
    })
}

pub fn call(db: &CodeBotDb, op: &str, input: &Value) -> Result<Value> {
    match op {
        "q" => run_catalogue(db.connection(), statement, input),
        "replaceAllowedRoles" => replace_allowed_roles(db, input),
        "savePings" => save_pings(db, input),
        "ensureLink" => ensure_link(db, input),
        "deleteForAgent" => delete_for_agent(db, input),
        "historyRecent" => history_recent(db, input),
        "historyTrimFiles" => history_trim_files(db, input),
        other => Err(DbError::Message(format!("Unknown method db:messaging.{other}"))),
    }
}
