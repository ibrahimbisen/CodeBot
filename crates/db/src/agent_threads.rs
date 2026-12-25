//! Agent thread records (`agent-threads/agent-thread-store.ts`, table `projection_agent_threads`), behind
//! `CODEBOT_RUST_DB_AGENTSTATE` (`db:agentstate.threads.*`). Row level: TypeScript keeps ids, the clock and the branch
//! copy (`copyBranchMessages`); Rust does the SQL, the event log writes and every multi-step write as one transaction.
//! Every record comes back as the TS `AgentThreadRecord`, keys in the TS order:
//! `taskId, agentId, threadId, origin, title, titleSource, outcome, error, createdAt, updatedAt, closedAt, branch,
//! routineId`. Stored values that TS refuses (unknown origin, title source or outcome, a half branch link, a column of
//! the wrong type) fail here with the TS message.
//!
//! Typed use from Rust:
//! ```ignore
//! let store = AgentThreadStore::new(&db);
//! store.task(task_id)? / task_for_thread(thread_id)? / thread_for_routine(agent, routine)? / list(agent, limit)?
//! store.archived_page(agent, last, limit)? / recent(agent, after, limit, last)? / open_task_ids(agent)? ...
//! store.create(&input, thread_id, command_id, now)? / branch(&input, now)? / rename(...)? / delete(task_id, command_id)?
//! ```

use crate::schema::{DbError, Result};
use crate::store::{CodeBotDb, DispatchOutcome, EventInput};
use crate::unreadable_messages::StoredMessage;
use rusqlite::types::ValueRef;
use rusqlite::{Row, params, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};

const SELECT_THREAD: &str =
    "SELECT *, COALESCE(legacy_task_id, thread_id) AS task_id FROM projection_agent_threads";
const BY_TASK_ID: &str = "(legacy_task_id = ? OR (legacy_task_id IS NULL AND thread_id = ?))";
const ORDER_KEY_DESC: &str = "group_start DESC, group_first DESC, group_id DESC, turn_rank DESC, created_at DESC, ordinal DESC, message_id DESC";

const ORIGINS: [&str; 2] = ["user", "agent"];
const TITLE_SOURCES: [&str; 3] = ["auto", "agent", "user"];
const OUTCOMES: [&str; 3] = ["completed", "failed", "interrupted"];

fn bad(name: &str) -> DbError {
    DbError::Message(format!("Invalid SQLite column {name}."))
}

fn required(row: &Row, name: &str) -> Result<String> {
    match row.get_ref(name).map_err(|_| bad(name))? {
        ValueRef::Text(text) => Ok(String::from_utf8_lossy(text).into_owned()),
        _ => Err(bad(name)),
    }
}

fn optional(row: &Row, name: &str) -> Result<Option<String>> {
    match row.get_ref(name).map_err(|_| bad(name))? {
        ValueRef::Null => Ok(None),
        ValueRef::Text(text) => Ok(Some(String::from_utf8_lossy(text).into_owned())),
        _ => Err(bad(name)),
    }
}

/// `decodeThread`, same checks in the same order, same messages.
fn decode_thread(row: &Row) -> Result<Value> {
    let origin = required(row, "origin")?;
    let title_source = required(row, "title_source")?;
    let outcome = optional(row, "outcome")?;
    let source_thread = optional(row, "branch_source_thread_id")?;
    let source_message = optional(row, "branch_source_message_id")?;
    let through_message = optional(row, "branch_through_message_id")?;
    let linked = [&source_thread, &source_message, &through_message]
        .iter()
        .filter(|v| v.is_some())
        .count();
    if linked != 0 && linked != 3 {
        return Err(DbError::Message("Incomplete branch link.".into()));
    }
    if !ORIGINS.contains(&origin.as_str()) {
        return Err(DbError::Message(format!("Unknown thread origin: {origin}")));
    }
    if !TITLE_SOURCES.contains(&title_source.as_str()) {
        return Err(DbError::Message(format!(
            "Unknown title source: {title_source}"
        )));
    }
    if let Some(outcome) = &outcome
        && !OUTCOMES.contains(&outcome.as_str())
    {
        return Err(DbError::Message(format!(
            "Unknown thread outcome: {outcome}"
        )));
    }
    let task_id = required(row, "task_id")?;
    let agent_id = required(row, "agent_id")?;
    let thread_id = required(row, "thread_id")?;
    let title = required(row, "title")?;
    let error = optional(row, "error")?;
    let created_at = required(row, "created_at")?;
    let updated_at = required(row, "updated_at")?;
    let closed_at = optional(row, "archived_at")?;
    let routine_id = optional(row, "routine_id")?;
    let branch = match (source_thread, source_message, through_message) {
        (Some(source_thread), Some(source_message), Some(through)) => {
            json!({ "sourceThreadId": source_thread, "sourceMessageId": source_message, "throughMessageId": through })
        }
        _ => Value::Null,
    };
    Ok(json!({
        "taskId": task_id,
        "agentId": agent_id,
        "threadId": thread_id,
        "origin": origin,
        "title": title,
        "titleSource": title_source,
        "outcome": outcome,
        "error": error,
        "createdAt": created_at,
        "updatedAt": updated_at,
        "closedAt": closed_at,
        "branch": branch,
        "routineId": routine_id,
    }))
}

fn t(value: &str) -> Sql {
    Sql::Text(value.to_string())
}

fn s<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or("")
}

fn opt<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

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

pub struct AgentThreadStore<'a> {
    db: &'a CodeBotDb,
}

fn position(input: &Value, key: &str) -> Option<(String, String)> {
    let last = input.get(key).filter(|v| v.is_object())?;
    Some((
        s(last, "updatedAt").to_string(),
        s(last, "threadId").to_string(),
    ))
}

impl<'a> AgentThreadStore<'a> {
    pub fn new(db: &'a CodeBotDb) -> Self {
        Self { db }
    }

    fn records(&self, sql: &str, args: Vec<Sql>) -> Result<Vec<Value>> {
        let mut statement = self.db.connection().prepare(sql)?;
        let mut rows = statement.query(params_from_iter(args))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(decode_thread(row)?);
        }
        Ok(out)
    }

    fn one(&self, sql: &str, args: Vec<Sql>) -> Result<Option<Value>> {
        Ok(self.records(sql, args)?.into_iter().next())
    }

    fn column(&self, sql: &str, args: Vec<Sql>, name: &str) -> Result<Vec<String>> {
        let mut statement = self.db.connection().prepare(sql)?;
        let mut rows = statement.query(params_from_iter(args))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(required(row, name)?);
        }
        Ok(out)
    }

    pub fn task(&self, task_id: &str) -> Result<Option<Value>> {
        self.one(
            &format!("{SELECT_THREAD} WHERE {BY_TASK_ID}"),
            vec![t(task_id), t(task_id)],
        )
    }

    pub fn thread_for_routine(&self, agent_id: &str, routine_id: &str) -> Result<Option<Value>> {
        self.one(
            &format!("{SELECT_THREAD} WHERE agent_id = ? AND routine_id = ?"),
            vec![t(agent_id), t(routine_id)],
        )
    }

    pub fn task_for_thread(&self, thread_id: &str) -> Result<Option<Value>> {
        self.one(
            &format!("{SELECT_THREAD} WHERE thread_id = ?"),
            vec![t(thread_id)],
        )
    }

    pub fn list(&self, agent_id: &str, limit: i64) -> Result<Vec<Value>> {
        self.records(
            &format!("{SELECT_THREAD} WHERE agent_id = ? ORDER BY archived_at IS NOT NULL, updated_at DESC, thread_id LIMIT ?"),
            vec![t(agent_id), limit.into()],
        )
    }

    pub fn archived_page(
        &self,
        agent_id: &str,
        last: Option<(&str, &str)>,
        limit: i64,
    ) -> Result<Vec<Value>> {
        let updated: Sql = last.map_or(Sql::Null, |(at, _)| t(at));
        let thread: Sql = last.map_or(Sql::Null, |(_, id)| t(id));
        self.records(
            &format!(
                "{SELECT_THREAD} WHERE agent_id = ? AND archived_at IS NOT NULL
           AND (? IS NULL OR updated_at < ? OR (updated_at = ? AND thread_id > ?))
           ORDER BY updated_at DESC, thread_id LIMIT ?"
            ),
            vec![
                t(agent_id),
                updated.clone(),
                updated.clone(),
                updated,
                thread,
                limit.into(),
            ],
        )
    }

    pub fn recent(
        &self,
        agent_id: &str,
        after: Option<&str>,
        limit: i64,
        last: Option<(&str, &str)>,
    ) -> Result<Vec<Value>> {
        let after: Sql = after.map_or(Sql::Null, t);
        let updated: Sql = last.map_or(Sql::Null, |(at, _)| t(at));
        let thread: Sql = last.map_or(Sql::Null, |(_, id)| t(id));
        self.records(
            &format!(
                "{SELECT_THREAD} WHERE agent_id = ? AND (? IS NULL OR updated_at >= ?)
           AND (? IS NULL OR updated_at < ? OR (updated_at = ? AND thread_id > ?))
           ORDER BY updated_at DESC, thread_id LIMIT ?"
            ),
            vec![
                t(agent_id),
                after.clone(),
                after,
                updated.clone(),
                updated.clone(),
                updated,
                thread,
                limit.into(),
            ],
        )
    }

    fn pairs(&self, sql: &str) -> Result<Vec<Value>> {
        let mut statement = self.db.connection().prepare(sql)?;
        let mut rows = statement.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(json!({ "id": required(row, "agent_id")?, "threadId": required(row, "thread_id")? }));
        }
        Ok(out)
    }

    pub fn execution_threads(&self) -> Result<Vec<Value>> {
        self.pairs("SELECT agent_id, thread_id FROM projection_agent_threads")
    }

    pub fn open_execution_threads(&self) -> Result<Vec<Value>> {
        self.pairs("SELECT agent_id, thread_id FROM projection_agent_threads WHERE archived_at IS NULL ORDER BY updated_at DESC, thread_id")
    }

    pub fn open_task_ids(&self, agent_id: &str) -> Result<Vec<String>> {
        self.column(
            "SELECT COALESCE(legacy_task_id, thread_id) AS task_id FROM projection_agent_threads
           WHERE agent_id = ? AND archived_at IS NULL ORDER BY created_at, thread_id",
            vec![t(agent_id)],
            "task_id",
        )
    }

    pub fn task_ids_for_agent(&self, agent_id: &str) -> Result<Vec<String>> {
        self.column(
            "SELECT COALESCE(legacy_task_id, thread_id) AS task_id FROM projection_agent_threads WHERE agent_id = ?",
            vec![t(agent_id)],
            "task_id",
        )
    }

    pub fn thread_ids_for_agent(&self, agent_id: &str) -> Result<Vec<String>> {
        self.column(
            "SELECT thread_id FROM projection_agent_threads WHERE agent_id = ?",
            vec![t(agent_id)],
            "thread_id",
        )
    }

    pub fn titles(&self, agent_id: &str) -> Result<Vec<String>> {
        self.column(
            "SELECT title FROM projection_agent_threads WHERE agent_id = ?",
            vec![t(agent_id)],
            "title",
        )
    }

    fn branch_command(agent_id: &str, request_id: &str) -> String {
        format!("agent-thread-branch:{agent_id}:{request_id}")
    }

    /// The branch an earlier `branch` call with this request id made, if it is still there.
    pub fn branch_for(&self, agent_id: &str, request_id: &str) -> Result<Option<Value>> {
        let result = self
            .db
            .command_result(&Self::branch_command(agent_id, request_id))?;
        let Some(thread_id) = result
            .as_ref()
            .and_then(|r| r.get("threadId"))
            .and_then(Value::as_str)
        else {
            return Ok(None);
        };
        let thread = self.task_for_thread(thread_id)?;
        Ok(thread.filter(|t| t.get("agentId").and_then(Value::as_str) == Some(agent_id)))
    }

    /// The messages up to and including `message_id` (an assistant message that is done), or `None`.
    pub fn branch_source(&self, thread_id: &str, message_id: &str) -> Result<Option<Vec<Value>>> {
        let conn = self.db.connection();
        let chosen = conn
            .prepare(
                "SELECT 1 FROM projection_thread_messages
           WHERE thread_id = ? AND message_id = ? AND author = 'assistant' AND status != 'streaming'
             AND group_start IS NOT NULL",
            )?
            .exists(params![thread_id, message_id])?;
        if !chosen {
            return Ok(None);
        }
        let mut statement = conn.prepare(&format!(
            "SELECT {} FROM projection_thread_messages AS message
           JOIN projection_thread_messages AS chosen ON chosen.thread_id = message.thread_id AND chosen.message_id = ?
           WHERE message.thread_id = ?
             AND (message.group_start, message.group_first, message.group_id)
               <= (chosen.group_start, chosen.group_first, chosen.group_id)
           ORDER BY message.ordinal, message.message_id",
            StoredMessage::COLUMNS
        ))?;
        let rows = statement.query_map(params![message_id, thread_id], StoredMessage::from_row)?;
        let rows: Vec<StoredMessage> = rows.collect::<std::result::Result<_, _>>()?;
        Ok(Some(rows.iter().filter_map(StoredMessage::readable).collect()))
    }

    /// `branch`: input `agentId, requestId, threadId, title, sourceThreadId, sourceMessageId, messages`; `now` is the clock.
    pub fn branch(&self, input: &Value, now: &str) -> Result<Value> {
        let agent_id = s(input, "agentId");
        let thread_id = s(input, "threadId");
        let title = s(input, "title");
        let source_thread = s(input, "sourceThreadId");
        let source_message = s(input, "sourceMessageId");
        let messages = input
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let events = [
            event(
                "agent-thread",
                thread_id,
                "agent-thread.branched",
                &json!({ "agentId": agent_id, "origin": "user", "sourceThreadId": source_thread, "sourceMessageId": source_message }),
                now,
            ),
            event(
                "thread",
                thread_id,
                "thread.branched",
                &json!({
                    "detail": { "sourceThreadId": source_thread, "sourceMessageId": source_message },
                    "snapshot": { "agentId": agent_id, "threadId": thread_id, "activeTurnId": null, "revision": 0, "messages": messages },
                    "recovery": { "turnProviderSessionIds": {} },
                }),
                now,
            ),
        ];
        let outcome = self.db.dispatch(&Self::branch_command(agent_id, s(input, "requestId")), &events, |db, sequences| {
            let conn = db.connection();
            let thread_sequence = sequences.first().copied().unwrap_or(0);
            let conversation_sequence = sequences.get(1).copied().unwrap_or(thread_sequence);
            conn.execute(
                "INSERT INTO projection_threads VALUES (?, ?, ?, NULL, ?, ?, ?)",
                params![thread_id, agent_id, title, now, now, conversation_sequence],
            )?;
            for (ordinal, message) in messages.iter().enumerate() {
                conn.execute(
                    "INSERT INTO projection_thread_messages (
            thread_id, message_id, turn_id, author, status, item_type, created_at,
            ordinal, message_json, last_event_sequence
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        thread_id,
                        s(message, "id"),
                        opt(message, "turnId"),
                        s(message, "author"),
                        s(message, "status"),
                        opt(message, "itemType"),
                        s(message, "createdAt"),
                        ordinal as i64,
                        message.to_string(),
                        conversation_sequence
                    ],
                )?;
                for attachment in message.get("attachments").and_then(Value::as_array).into_iter().flatten() {
                    conn.execute(
                        "INSERT INTO projection_attachments
            (attachment_id, owner_kind, owner_id, name, path, metadata_json, created_at, last_event_sequence)
          VALUES (?, 'thread-message', ?, ?, '', ?, ?, ?)",
                        params![
                            format!("{thread_id}:{}:{}", s(message, "id"), s(attachment, "id")),
                            format!("{thread_id}:{}", s(message, "id")),
                            s(attachment, "name"),
                            attachment.to_string(),
                            s(message, "createdAt"),
                            conversation_sequence
                        ],
                    )?;
                }
            }
            crate::thread_messages::refresh_thread_order(conn, thread_id)?;
            let last: Option<String> = conn
                .prepare(&format!("SELECT message_id FROM projection_thread_messages WHERE thread_id = ? ORDER BY {ORDER_KEY_DESC} LIMIT 1"))?
                .query_map([thread_id], |r| r.get(0))?
                .next()
                .transpose()?;
            let last = last.ok_or_else(|| DbError::Message("A branch needs at least one message.".into()))?;
            conn.execute(
                "INSERT INTO projection_agent_threads
             (thread_id, agent_id, legacy_task_id, origin, title, title_source, outcome, error, created_at,
              updated_at, archived_at, last_event_sequence, branch_source_thread_id, branch_source_message_id,
              branch_through_message_id)
           VALUES (?, ?, NULL, 'user', ?, 'auto', NULL, NULL, ?, ?, NULL, ?, ?, ?, ?)",
                params![thread_id, agent_id, title, now, now, thread_sequence, source_thread, source_message, last],
            )?;
            Ok(json!({ "threadId": thread_id }))
        })?;
        let stored = match outcome {
            DispatchOutcome::Done(value) | DispatchOutcome::Replayed(value) => value,
        };
        let created_id = stored
            .get("threadId")
            .and_then(Value::as_str)
            .unwrap_or(thread_id)
            .to_string();
        self.task_for_thread(&created_id)?
            .ok_or_else(|| DbError::Message("The branch was not stored.".into()))
    }

    /// `create`: `thread_id` is `codebot-thread-<uuid>`, made by the caller; `input` has `agentId, origin, title,
    /// titleSource, routineId`.
    pub fn create(&self, input: &Value, thread_id: &str, now: &str) -> Result<Value> {
        let agent_id = s(input, "agentId");
        let events = [event(
            "agent-thread",
            thread_id,
            "agent-thread.created",
            &json!({ "agentId": agent_id, "origin": s(input, "origin") }),
            now,
        )];
        self.db.dispatch(&format!("agent-thread:{thread_id}"), &events, |db, sequences| {
            let conn = db.connection();
            let sequence = sequences.first().copied().unwrap_or(0);
            conn.execute(
                "INSERT INTO projection_threads VALUES (?, ?, ?, NULL, ?, ?, ?)",
                params![thread_id, agent_id, s(input, "title"), now, now, sequence],
            )?;
            conn.execute(
                "INSERT INTO projection_agent_threads
             (thread_id, agent_id, legacy_task_id, origin, title, title_source, outcome, error, created_at,
              updated_at, archived_at, last_event_sequence, routine_id)
           VALUES (?, ?, NULL, ?, ?, ?, NULL, NULL, ?, ?, NULL, ?, ?)",
                params![thread_id, agent_id, s(input, "origin"), s(input, "title"), s(input, "titleSource"), now, now, sequence, opt(input, "routineId")],
            )?;
            Ok(Value::Null)
        })?;
        self.task_for_thread(thread_id)?
            .ok_or_else(|| DbError::Message("The thread was not stored.".into()))
    }

    /// `rename` (the user, `user = true`: sets the title source to `user`) and `retitle` (an automatic title: only
    /// while the user has not named the thread).
    pub fn rename(
        &self,
        thread_id: &str,
        title: &str,
        command_id: &str,
        user: bool,
        now: &str,
    ) -> Result<()> {
        let events = [event(
            "agent-thread",
            thread_id,
            "agent-thread.renamed",
            &json!({}),
            now,
        )];
        self.db.dispatch(command_id, &events, |db, sequences| {
            let sequence = sequences.first().copied().unwrap_or(0);
            if user {
                db.connection().execute(
                    "UPDATE projection_agent_threads SET title = ?, title_source = 'user', last_event_sequence = ? WHERE thread_id = ?",
                    params![title, sequence, thread_id],
                )?;
            } else {
                db.connection().execute(
                    "UPDATE projection_agent_threads SET title = ?, last_event_sequence = ? WHERE thread_id = ? AND title_source <> 'user'",
                    params![title, sequence, thread_id],
                )?;
            }
            Ok(Value::Null)
        })?;
        Ok(())
    }

    fn update_by_task(
        &self,
        set: &str,
        mut args: Vec<Sql>,
        task_id: &str,
        guard: &str,
    ) -> Result<()> {
        args.push(t(task_id));
        args.push(t(task_id));
        self.db.connection().execute(
            &format!("UPDATE projection_agent_threads SET {set} WHERE {BY_TASK_ID}{guard}"),
            params_from_iter(args),
        )?;
        Ok(())
    }

    pub fn set_outcome(&self, task_id: &str, outcome: &str, now: &str) -> Result<()> {
        self.update_by_task(
            "outcome = ?, updated_at = ?",
            vec![t(outcome), t(now)],
            task_id,
            "",
        )
    }

    pub fn set_error(&self, task_id: &str, error: Option<&str>) -> Result<()> {
        self.update_by_task("error = ?", vec![error.map_or(Sql::Null, t)], task_id, "")
    }

    pub fn touch(&self, task_id: &str, now: &str) -> Result<()> {
        self.update_by_task("updated_at = ?", vec![t(now)], task_id, "")
    }

    pub fn close(&self, task_id: &str, now: &str) -> Result<()> {
        self.update_by_task(
            "archived_at = ?, updated_at = ?",
            vec![t(now), t(now)],
            task_id,
            " AND archived_at IS NULL",
        )
    }

    pub fn park(&self, task_id: &str, now: &str) -> Result<()> {
        self.update_by_task(
            "archived_at = ?",
            vec![t(now)],
            task_id,
            " AND archived_at IS NULL",
        )
    }

    pub fn reopen(&self, task_id: &str, now: &str) -> Result<()> {
        self.update_by_task(
            "archived_at = NULL, updated_at = ?",
            vec![t(now)],
            task_id,
            "",
        )
    }

    /// `deleteThreadRows` inside a transaction.
    fn delete_rows(conn: &rusqlite::Connection, threads: &[Value]) -> Result<()> {
        let task_ids: Vec<String> = threads
            .iter()
            .filter(|t| t["taskId"] != t["threadId"])
            .filter_map(|t| t["taskId"].as_str().map(String::from))
            .collect();
        let thread_ids: Vec<String> = threads
            .iter()
            .filter_map(|t| t["threadId"].as_str().map(String::from))
            .collect();
        crate::routines::delete_history(conn, "agent-task", &task_ids)?;
        crate::routines::delete_history(conn, "agent-thread", &thread_ids)?;
        for thread_id in &thread_ids {
            crate::routines::delete_history(conn, "thread", std::slice::from_ref(thread_id))?;
            conn.execute(
                "DELETE FROM projection_attachments WHERE owner_kind = 'thread-message' AND owner_id >= ? AND owner_id < ?",
                params![format!("{thread_id}:"), format!("{thread_id};")],
            )?;
            conn.execute(
                "DELETE FROM projection_threads WHERE thread_id = ?",
                [thread_id],
            )?;
        }
        Ok(())
    }

    /// `delete`: reads the thread first (like TS, outside the transaction); nothing happens for an unknown task.
    pub fn delete(&self, task_id: &str, command_id: &str, now: &str) -> Result<()> {
        let Some(thread) = self.task(task_id)? else {
            return Ok(());
        };
        let thread_id = thread["threadId"].as_str().unwrap_or("").to_string();
        let events = [event(
            "agent-threads",
            thread["agentId"].as_str().unwrap_or(""),
            "agent-thread.deleted",
            &json!({ "threadIds": [thread_id] }),
            now,
        )];
        self.db.dispatch(command_id, &events, |db, _| {
            Self::delete_rows(db.connection(), std::slice::from_ref(&thread))?;
            Ok(Value::Null)
        })?;
        Ok(())
    }

    pub fn delete_for_agent(&self, agent_id: &str, command_id: &str, now: &str) -> Result<()> {
        let threads = self.records(
            &format!("{SELECT_THREAD} WHERE agent_id = ?"),
            vec![t(agent_id)],
        )?;
        if threads.is_empty() {
            return Ok(());
        }
        let ids: Vec<&str> = threads
            .iter()
            .filter_map(|t| t["threadId"].as_str())
            .collect();
        let events = [event(
            "agent-threads",
            agent_id,
            "agent-thread.agent-deleted",
            &json!({ "threadIds": ids }),
            now,
        )];
        self.db.dispatch(command_id, &events, |db, _| {
            Self::delete_rows(db.connection(), &threads)?;
            Ok(Value::Null)
        })?;
        Ok(())
    }
}

fn list_value(values: Vec<Value>) -> Value {
    Value::Array(values)
}

fn strings(values: Vec<String>) -> Value {
    Value::Array(values.into_iter().map(Value::String).collect())
}

/// `db:agentstate.threads.<op>`.
pub fn call(db: &CodeBotDb, op: &str, input: &Value) -> Result<Value> {
    let store = AgentThreadStore::new(db);
    let limit = input
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX);
    let now = s(input, "now");
    let last = position(input, "last");
    let last = last.as_ref().map(|(a, b)| (a.as_str(), b.as_str()));
    Ok(match op {
        "task" => store.task(s(input, "taskId"))?.unwrap_or(Value::Null),
        "threadForRoutine" => store
            .thread_for_routine(s(input, "agentId"), s(input, "routineId"))?
            .unwrap_or(Value::Null),
        "taskForThread" => store
            .task_for_thread(s(input, "threadId"))?
            .unwrap_or(Value::Null),
        "list" => list_value(store.list(s(input, "agentId"), limit)?),
        "archivedPage" => list_value(store.archived_page(s(input, "agentId"), last, limit)?),
        "recent" => {
            list_value(store.recent(s(input, "agentId"), opt(input, "after"), limit, last)?)
        }
        "executionThreads" => list_value(store.execution_threads()?),
        "openExecutionThreads" => list_value(store.open_execution_threads()?),
        "openTaskIds" => strings(store.open_task_ids(s(input, "agentId"))?),
        "taskIdsForAgent" => strings(store.task_ids_for_agent(s(input, "agentId"))?),
        "threadIdsForAgent" => strings(store.thread_ids_for_agent(s(input, "agentId"))?),
        "titles" => strings(store.titles(s(input, "agentId"))?),
        "branchFor" => store
            .branch_for(s(input, "agentId"), s(input, "requestId"))?
            .unwrap_or(Value::Null),
        "branchSource" => store
            .branch_source(s(input, "threadId"), s(input, "messageId"))?
            .map_or(Value::Null, Value::Array),
        "branch" => store.branch(input, now)?,
        "create" => store.create(input, s(input, "threadId"), now)?,
        "rename" => {
            store.rename(
                s(input, "threadId"),
                s(input, "title"),
                s(input, "commandId"),
                input.get("user").and_then(Value::as_bool).unwrap_or(false),
                now,
            )?;
            Value::Null
        }
        "setOutcome" => {
            store.set_outcome(s(input, "taskId"), s(input, "outcome"), now)?;
            Value::Null
        }
        "setError" => {
            store.set_error(s(input, "taskId"), opt(input, "error"))?;
            Value::Null
        }
        "touch" => {
            store.touch(s(input, "taskId"), now)?;
            Value::Null
        }
        "close" => {
            store.close(s(input, "taskId"), now)?;
            Value::Null
        }
        "park" => {
            store.park(s(input, "taskId"), now)?;
            Value::Null
        }
        "reopen" => {
            store.reopen(s(input, "taskId"), now)?;
            Value::Null
        }
        "delete" => {
            store.delete(s(input, "taskId"), s(input, "commandId"), now)?;
            Value::Null
        }
        "deleteForAgent" => {
            store.delete_for_agent(s(input, "agentId"), s(input, "commandId"), now)?;
            Value::Null
        }
        other => {
            return Err(DbError::Message(format!(
                "Unknown method db:agentstate.threads.{other}"
            )));
        }
    })
}

pub const METHODS: &[&str] = &[
    "task",
    "threadForRoutine",
    "taskForThread",
    "list",
    "archivedPage",
    "recent",
    "executionThreads",
    "openExecutionThreads",
    "openTaskIds",
    "taskIdsForAgent",
    "threadIdsForAgent",
    "titles",
    "branchFor",
    "branchSource",
    "branch",
    "create",
    "rename",
    "setOutcome",
    "setError",
    "touch",
    "close",
    "park",
    "reopen",
    "delete",
    "deleteForAgent",
];
