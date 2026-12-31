//! Routine storage (`routine-store.ts`, `agent-routine-store.ts`): routine, trigger, webhook and run tables of the
//! agent kind (`projection_agent_routines` ...) and the channel kind (`projection_channel_routines` ...).
//!
//! The typed API `RoutineStore` is what the in-process routine timer and scheduler call (`due`, `next_due_at`,
//! `create_run`, `complete_trigger`, `advance_trigger`, `skip_occurrences`, `update_run_status`, `attach_handle`, ...);
//! the `db:routines.*` endpoints are the same calls with JSON in and out, for the TypeScript store
//! (`CODEBOT_RUST_DB_ROUTINES`). Values are the owner-neutral TS shapes (`OwnedRoutine`, `OwnedRoutineRun`: `ownerId`,
//! `handleId`); the TS classes (and the timer's `Routine` JSON) map them to `agentId` / `deliveryId`.
//!
//! TypeScript still validates user input (names, limits, schedule texts with their i18n messages) and supplies the clock
//! and every id; Rust computes schedule math (next occurrence, missed counts) with `codebot-workflows`.
//! Not ported here (still TS): `saveRecord` and `receiveWebhook` (webhook routes), `importRuns`, `skipMissed`
//! (decision code is in `codebot_workflows::routines`), `duplicate`, `pauseForAgentsHiddenBeforeWork`.

use crate::line_json::parse_stored;
use crate::schema::{DbError, Result};
use crate::store::{CodeBotDb, DispatchOutcome, EventInput};
use crate::unreadable_messages::log_unreadable;
use codebot_workflows::{events as flows_events, routines as flows, schedule};
use rusqlite::{OptionalExtension, Row, params_from_iter, types::Value as Sql};
use serde_json::{Map, Value, json};

fn err(text: impl Into<String>) -> DbError {
    DbError::Message(text.into())
}

/// Marks an error message as BAD INPUT (a caller mistake: unknown owner kind, bad time or schedule, a routine that is gone),
/// as opposed to a storage failure. The same prefix `crates/runtime/src/routine_tools.rs` strips as `INPUT_ERROR`; it
/// is kept in `DbError::Message` and in the `db:routines.*` endpoint error message, and the TS bridge strips it.
pub const INPUT_ERROR: &str = "\u{1}input\u{1}";

fn input_err(text: impl Into<String>) -> DbError {
    DbError::Message(format!("{INPUT_ERROR}{}", text.into()))
}

/// A schedule that came in with the call (create/update) is bad input when it does not parse.
fn sched_input(e: schedule::ScheduleError) -> DbError {
    input_err(e.message())
}

fn sched(e: schedule::ScheduleError) -> DbError {
    DbError::Message(e.message())
}

/// `ROUTINE_TABLES` entry.
pub struct Tables {
    pub owner_kind: &'static str,
    pub routine_table: &'static str,
    pub trigger_table: &'static str,
    pub webhook_table: &'static str,
    pub run_table: &'static str,
    pub owner_column: &'static str,
    pub handle_column: &'static str,
    pub routine_aggregate: &'static str,
    pub run_aggregate: &'static str,
    pub command_prefix: &'static str,
    pub event_prefix: &'static str,
    pub run_in_column: bool,
}

pub const AGENT: Tables = Tables {
    owner_kind: "agent",
    routine_table: "projection_agent_routines",
    trigger_table: "projection_routine_triggers",
    webhook_table: "projection_routine_webhooks",
    run_table: "projection_routine_runs",
    owner_column: "agent_id",
    handle_column: "delivery_id",
    routine_aggregate: "agent-routine",
    run_aggregate: "routine-run",
    command_prefix: "routine",
    event_prefix: "routine",
    run_in_column: true,
};

pub const CHANNEL: Tables = Tables {
    owner_kind: "channel",
    routine_table: "projection_channel_routines",
    trigger_table: "projection_channel_routine_triggers",
    webhook_table: "projection_channel_routine_webhooks",
    run_table: "projection_channel_routine_runs",
    owner_column: "channel_id",
    handle_column: "request_message_id",
    routine_aggregate: "channel-routine",
    run_aggregate: "channel-routine-run",
    command_prefix: "channel-routine",
    event_prefix: "channel-routine",
    run_in_column: false,
};

pub fn tables_for(kind: &str) -> Result<&'static Tables> {
    match kind {
        "agent" => Ok(&AGENT),
        "channel" => Ok(&CHANNEL),
        other => Err(input_err(format!("Unknown routine owner kind: {other}"))),
    }
}

const SKIPPED_ROWS_LIMIT: i64 = 20;
/// `ROUTINE_MISSED_COUNT_LIMIT + 1`.
const MISSED_WALK_LIMIT: i64 = 1000;
/// `INPUT_LIMITS.routineRunsPage`.
const RUNS_PAGE: i64 = 100;
/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;

fn ms(text: &str) -> Result<i64> {
    schedule::parse_js_date(text).ok_or_else(|| input_err("Invalid time value"))
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn opt_s(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(String::from)
}

pub struct RoutineStore<'a> {
    db: &'a CodeBotDb,
    t: &'static Tables,
}

fn done(outcome: DispatchOutcome<Value>) -> Value {
    match outcome {
        DispatchOutcome::Done(v) | DispatchOutcome::Replayed(v) => v,
    }
}

fn event_of(aggregate_type: &str, aggregate_id: &str, event_type: String, payload: &Value) -> EventInput {
    EventInput {
        aggregate_type: aggregate_type.into(),
        aggregate_id: aggregate_id.into(),
        event_type,
        payload_json: payload.to_string(),
        occurred_at: None,
    }
}

impl<'a> RoutineStore<'a> {
    pub fn new(db: &'a CodeBotDb, kind: &str) -> Result<Self> {
        Ok(Self { db, t: tables_for(kind)? })
    }

    pub fn for_tables(db: &'a CodeBotDb, t: &'static Tables) -> Self {
        Self { db, t }
    }

    fn routine_columns(&self) -> String {
        let t = self.t;
        format!(
            "routine_id, {oc}, name, instruction, active, timezone, limit_policy, missed_policy, {run_in}created_at, updated_at,
             (SELECT payload_json FROM orchestration_events
              WHERE sequence = {rt}.last_event_sequence AND event_type = '{ep}.paused-by-run') AS paused_by_run",
            oc = t.owner_column,
            run_in = if t.run_in_column { "run_in, " } else { "" },
            rt = t.routine_table,
            ep = t.event_prefix
        )
    }

    fn run_columns(&self) -> String {
        format!(
            "run_id, routine_id, {}, trigger_id, run_kind, scheduled_for, routine_name,
             instruction, {}, status, error, missed_count, missed_until, run_source, created_at, updated_at",
            self.t.owner_column, self.t.handle_column
        )
    }

    fn has_schedule(&self) -> String {
        format!("EXISTS (SELECT 1 FROM {} WHERE routine_id = {}.routine_id)", self.t.trigger_table, self.t.routine_table)
    }

    fn has_trigger(&self) -> String {
        format!(
            "({} OR EXISTS (SELECT 1 FROM {} WHERE routine_id = {}.routine_id))",
            self.has_schedule(),
            self.t.webhook_table,
            self.t.routine_table
        )
    }

    // ---- row decoding -------------------------------------------------------------------------------------

    fn fields(&self, row: &Row) -> Result<Map<String, Value>> {
        let t = self.t;
        let limit: String = row.get("limit_policy")?;
        if !matches!(limit.as_str(), "wait" | "skip") {
            return Err(err("The stored routine limit policy is invalid."));
        }
        let missed: String = row.get("missed_policy")?;
        if !matches!(missed.as_str(), "skip" | "run-once") {
            return Err(err("The stored routine missed-run policy is invalid."));
        }
        let active = row.get::<_, i64>("active")? == 1;
        let mut out = Map::new();
        out.insert("id".into(), Value::String(row.get("routine_id")?));
        out.insert("ownerId".into(), Value::String(row.get(t.owner_column)?));
        out.insert("name".into(), Value::String(row.get("name")?));
        out.insert("instruction".into(), Value::String(row.get("instruction")?));
        out.insert("active".into(), Value::Bool(active));
        out.insert("timezone".into(), Value::String(row.get("timezone")?));
        out.insert("limitPolicy".into(), Value::String(limit));
        out.insert("missedPolicy".into(), Value::String(missed));
        if t.run_in_column {
            let run_in: String = row.get("run_in")?;
            if !matches!(run_in.as_str(), "chat" | "thread") {
                return Err(err("The stored routine run place is invalid."));
            }
            out.insert("runIn".into(), Value::String(run_in));
        }
        if !active
            && let Some(payload) = row.get::<_, Option<String>>("paused_by_run")?
            && let Ok(value) = parse_stored(&payload)
            && let Some(at) = value.get("scheduledFor").and_then(Value::as_str)
        {
            out.insert("pausedByRun".into(), json!({ "scheduledFor": at }));
        }
        out.insert("createdAt".into(), Value::String(row.get("created_at")?));
        out.insert("updatedAt".into(), Value::String(row.get("updated_at")?));
        Ok(out)
    }

    fn schedule_trigger(&self, routine_id: &str) -> Result<Value> {
        let sql = format!(
            "SELECT trigger_id, schedule_json, next_run_at, created_at, updated_at FROM {} WHERE routine_id = ?",
            self.t.trigger_table
        );
        let row = self
            .db
            .connection()
            .query_row(&sql, [routine_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
            })
            .optional()?;
        let Some((id, schedule_json, next, created, updated)) = row else {
            return Err(err("The routine trigger projection could not be read."));
        };
        Ok(json!({
            "id": id, "routineId": routine_id, "schedule": stored_schedule(&schedule_json)?,
            "nextRunAt": next, "createdAt": created, "updatedAt": updated
        }))
    }

    fn routine(&self, row: &Row) -> Result<Value> {
        let mut fields = self.fields(row)?;
        let id = fields["id"].as_str().unwrap_or("").to_string();
        fields.insert("trigger".into(), self.schedule_trigger(&id)?);
        Ok(Value::Object(fields))
    }

    fn record(&self, row: &Row) -> Result<Value> {
        let mut fields = self.fields(row)?;
        let id = fields["id"].as_str().unwrap_or("").to_string();
        let sql = format!(
            "SELECT route_id, url, event_type, filters_json, created_at, updated_at FROM {} WHERE routine_id = ?",
            self.t.webhook_table
        );
        let webhook = self
            .db
            .connection()
            .query_row(&sql, [&id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .optional()?;
        let trigger = match webhook {
            None => {
                let mut trigger = self.schedule_trigger(&id)?;
                let mut with_kind = Map::new();
                with_kind.insert("kind".into(), Value::String("schedule".into()));
                if let Value::Object(map) = trigger.take() {
                    with_kind.extend(map);
                }
                Value::Object(with_kind)
            }
            Some((route_id, url, event_type, filters, created, updated)) => json!({
                "kind": "webhook", "routeId": route_id, "url": url, "eventType": event_type,
                "filters": parse_event_filters(&filters)?,
                "createdAt": created, "updatedAt": updated
            }),
        };
        fields.insert("trigger".into(), trigger);
        Ok(Value::Object(fields))
    }

    fn run(&self, row: &Row) -> Result<Value> {
        let t = self.t;
        let status: String = row.get("status")?;
        if !matches!(status.as_str(), "queued" | "running" | "needs-attention" | "succeeded" | "failed" | "interrupted" | "cancelled") {
            return Err(err("The stored routine run status is invalid."));
        }
        let kind: String = row.get("run_kind")?;
        if kind != "scheduled" && kind != "manual" {
            return Err(err("The stored routine run kind is invalid."));
        }
        let source: Option<String> = row.get("run_source")?;
        if let Some(source) = &source
            && !matches!(source.as_str(), "test" | "script" | "webhook")
        {
            return Err(err("The stored routine run source is invalid."));
        }
        let missed: Option<i64> = row.get("missed_count")?;
        let mut out = Map::new();
        out.insert("id".into(), Value::String(row.get("run_id")?));
        out.insert("routineId".into(), Value::String(row.get("routine_id")?));
        out.insert("ownerId".into(), Value::String(row.get(t.owner_column)?));
        out.insert("triggerId".into(), json!(row.get::<_, Option<String>>("trigger_id")?));
        out.insert("kind".into(), Value::String(kind));
        if let Some(source) = source {
            out.insert("source".into(), Value::String(source));
        }
        out.insert("scheduledFor".into(), Value::String(row.get("scheduled_for")?));
        out.insert("routineName".into(), Value::String(row.get("routine_name")?));
        out.insert("instruction".into(), Value::String(row.get("instruction")?));
        out.insert("handleId".into(), json!(row.get::<_, Option<String>>(t.handle_column)?));
        out.insert("status".into(), Value::String(status));
        out.insert("error".into(), json!(row.get::<_, Option<String>>("error")?));
        if let Some(count) = missed {
            out.insert("missed".into(), json!({ "count": count, "until": row.get::<_, Option<String>>("missed_until")? }));
        }
        out.insert("createdAt".into(), Value::String(row.get("created_at")?));
        out.insert("updatedAt".into(), Value::String(row.get("updated_at")?));
        Ok(Value::Object(out))
    }

    fn query_routines(&self, sql: &str, args: Vec<Sql>, record: bool) -> Result<Vec<Value>> {
        // Collect the ids first: decoding a routine runs more queries on the same connection.
        let ids: Vec<String> = {
            let mut statement = self.db.connection().prepare(sql)?;
            let rows = statement.query_map(params_from_iter(args), |r| r.get::<_, String>("routine_id"))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let load = format!("SELECT {} FROM {} WHERE routine_id = ?", self.routine_columns(), self.t.routine_table);
        let mut out = Vec::new();
        for id in &ids {
            let routine = self.db.connection().query_row(&load, [id], |r| Ok(if record { self.record(r) } else { self.routine(r) }))?;
            out.extend(self.readable(id, routine)?);
        }
        Ok(out)
    }

    /// A row that cannot be read is left out, so that it does not stop the others. The log names it.
    fn readable<T>(&self, id: &str, value: Result<T>) -> Result<Option<T>> {
        match value {
            Err(DbError::Message(_)) => {
                log_unreadable("routine", self.t.routine_table, id);
                Ok(None)
            }
            value => value.map(Some),
        }
    }

    fn query_runs(&self, sql: &str, args: Vec<Sql>) -> Result<Vec<Value>> {
        let mut statement = self.db.connection().prepare(sql)?;
        let mut rows = statement.query(params_from_iter(args))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.extend(self.readable(&row.get::<_, String>("run_id")?, self.run(row))?);
        }
        Ok(out)
    }

    // ---- reads ----------------------------------------------------------------------------------------------

    /// `listRoutines` (schedule routines of one owner).
    pub fn list(&self, owner_id: &str) -> Result<Vec<Value>> {
        let sql = format!(
            "SELECT {} FROM {} WHERE {} = ? AND {} ORDER BY updated_at DESC, routine_id",
            self.routine_columns(),
            self.t.routine_table,
            self.t.owner_column,
            self.has_schedule()
        );
        self.query_routines(&sql, vec![Sql::Text(owner_id.into())], false)
    }

    /// `listRecords` (schedule and webhook routines of one owner).
    pub fn list_records(&self, owner_id: &str) -> Result<Vec<Value>> {
        let sql = format!(
            "SELECT {} FROM {} WHERE {} = ? AND {} ORDER BY updated_at DESC, routine_id",
            self.routine_columns(),
            self.t.routine_table,
            self.t.owner_column,
            self.has_trigger()
        );
        self.query_routines(&sql, vec![Sql::Text(owner_id.into())], true)
    }

    pub fn get(&self, owner_id: &str, routine_id: &str) -> Result<Option<Value>> {
        let sql = format!(
            "SELECT {} FROM {} WHERE routine_id = ? AND {} = ? AND {}",
            self.routine_columns(),
            self.t.routine_table,
            self.t.owner_column,
            self.has_schedule()
        );
        let rows = self.query_routines(&sql, vec![Sql::Text(routine_id.into()), Sql::Text(owner_id.into())], false)?;
        Ok(rows.into_iter().next())
    }

    pub fn get_record(&self, owner_id: &str, routine_id: &str) -> Result<Option<Value>> {
        let sql = format!(
            "SELECT {} FROM {} WHERE routine_id = ? AND {} = ? AND {}",
            self.routine_columns(),
            self.t.routine_table,
            self.t.owner_column,
            self.has_trigger()
        );
        let rows = self.query_routines(&sql, vec![Sql::Text(routine_id.into()), Sql::Text(owner_id.into())], true)?;
        Ok(rows.into_iter().next())
    }

    pub fn run_by_id(&self, run_id: &str) -> Result<Option<Value>> {
        let sql = format!("SELECT {} FROM {} WHERE run_id = ?", self.run_columns(), self.t.run_table);
        Ok(self.query_runs(&sql, vec![Sql::Text(run_id.into())])?.into_iter().next())
    }

    pub fn run_for_handle(&self, handle_id: &str) -> Result<Option<Value>> {
        let sql = format!("SELECT {} FROM {} WHERE {} = ?", self.run_columns(), self.t.run_table, self.t.handle_column);
        Ok(self.query_runs(&sql, vec![Sql::Text(handle_id.into())])?.into_iter().next())
    }

    fn require_run(&self, run_id: &str) -> Result<Value> {
        self.run_by_id(run_id)?.ok_or_else(|| err("The routine run no longer exists."))
    }

    pub fn list_runs(&self, owner_id: &str, routine_id: &str, limit: i64, with_skipped: bool) -> Result<Vec<Value>> {
        let safe = limit.clamp(1, RUNS_PAGE);
        let sql = format!(
            "SELECT {} FROM {} WHERE routine_id = ? AND {} = ?{} ORDER BY created_at DESC, run_id DESC LIMIT ?",
            self.run_columns(),
            self.t.run_table,
            self.t.owner_column,
            if with_skipped { "" } else { " AND missed_count IS NULL" }
        );
        self.query_runs(&sql, vec![Sql::Text(routine_id.into()), Sql::Text(owner_id.into()), Sql::Integer(safe)])
    }

    pub fn active_runs(&self, owner_id: &str, routine_id: &str) -> Result<Vec<Value>> {
        let sql = format!(
            "SELECT {} FROM {} WHERE routine_id = ? AND {} = ? AND status IN ('queued', 'running', 'needs-attention')
             ORDER BY created_at, run_id",
            self.run_columns(),
            self.t.run_table,
            self.t.owner_column
        );
        self.query_runs(&sql, vec![Sql::Text(routine_id.into()), Sql::Text(owner_id.into())])
    }

    pub fn pending_runs(&self) -> Result<Vec<Value>> {
        let sql = format!(
            "SELECT {} FROM {} WHERE status = 'queued' AND {} IS NULL ORDER BY created_at, run_id",
            self.run_columns(),
            self.t.run_table,
            self.t.handle_column
        );
        self.query_runs(&sql, vec![])
    }

    /// `queuedRunRows`.
    pub fn queued_runs(&self) -> Result<Vec<Value>> {
        let sql = format!("SELECT {} FROM {} WHERE status = 'queued' ORDER BY created_at, run_id", self.run_columns(), self.t.run_table);
        self.query_runs(&sql, vec![])
    }

    /// `openRunRows`.
    pub fn open_runs(&self, owner_id: &str) -> Result<Vec<Value>> {
        let sql = format!(
            "SELECT {} FROM {} WHERE {} = ? AND status IN ('queued', 'running', 'needs-attention') ORDER BY created_at, run_id",
            self.run_columns(),
            self.t.run_table,
            self.t.owner_column
        );
        self.query_runs(&sql, vec![Sql::Text(owner_id.into())])
    }

    /// `failedRunRowsForHandles`.
    pub fn failed_runs_for_handles(&self, owner_id: &str, handles: &[String]) -> Result<Vec<Value>> {
        if handles.is_empty() {
            return Ok(vec![]);
        }
        let marks = vec!["?"; handles.len()].join(", ");
        let sql = format!(
            "SELECT {} FROM {} WHERE {} = ? AND status = 'failed' AND {} IN ({marks}) ORDER BY created_at, run_id",
            self.run_columns(),
            self.t.run_table,
            self.t.owner_column,
            self.t.handle_column
        );
        let mut args = vec![Sql::Text(owner_id.into())];
        args.extend(handles.iter().map(|h| Sql::Text(h.clone())));
        self.query_runs(&sql, args)
    }

    /// `ownersWithOpenRuns`.
    pub fn owners_with_open_runs(&self) -> Result<Vec<String>> {
        let sql = format!(
            "SELECT DISTINCT {} FROM {} WHERE status IN ('queued', 'running', 'needs-attention')",
            self.t.owner_column, self.t.run_table
        );
        let mut statement = self.db.connection().prepare(&sql)?;
        let mut rows = statement.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
        // The SQL has no ORDER BY (TS order is the scan order); sorted so callers and fixtures are deterministic.
        rows.sort();
        Ok(rows)
    }

    /// `pauseForAgentsHiddenBeforeWork` (agent kind): once ever, deactivates the active routines of the agents.
    pub fn pause_hidden_agents(&self, agent_ids: &[String], now: &str) -> Result<Vec<String>> {
        const COMMAND: &str = "routine:hidden-agent-pause:v1";
        if self.db.command_result(COMMAND)?.is_some() {
            return Ok(vec![]);
        }
        let mut routine_ids = Vec::new();
        for agent in agent_ids {
            for routine in self.list_records(agent)? {
                if routine.get("active").and_then(Value::as_bool).unwrap_or(false) {
                    routine_ids.push(s(&routine, "id").to_string());
                }
            }
        }
        let events = [event_of(
            "agent-hidden-routine-pause",
            COMMAND,
            "routine.hidden-agents-paused".into(),
            &json!({ "agentIds": agent_ids, "routineIds": routine_ids }),
        )];
        let table = self.t.routine_table;
        self.db.dispatch(COMMAND, &events, |db, seq| {
            for routine_id in &routine_ids {
                db.connection().execute(
                    &format!("UPDATE {table} SET active = 0, updated_at = ?, last_event_sequence = ? WHERE routine_id = ? AND active = 1"),
                    rusqlite::params![now, seq.first().copied().unwrap_or(0), routine_id],
                )?;
            }
            Ok(Value::Null)
        })?;
        Ok(routine_ids)
    }

    /// `skippedRowsBefore`.
    pub fn skipped_before(&self, owner_id: &str, routine_id: &str, run_id: &str, created_at: &str) -> Result<Value> {
        let sql = format!(
            "SELECT missed_count, error FROM {} WHERE routine_id = ? AND {} = ? AND run_kind = 'scheduled' AND run_source IS NULL
             AND (created_at < ? OR (created_at = ? AND run_id < ?)) ORDER BY created_at DESC, run_id DESC LIMIT ?",
            self.t.run_table, self.t.owner_column
        );
        let mut statement = self.db.connection().prepare(&sql)?;
        let rows: Vec<(Option<i64>, Option<String>)> = statement
            .query_map(
                rusqlite::params![routine_id, owner_id, created_at, created_at, run_id, SKIPPED_ROWS_LIMIT],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<std::result::Result<_, _>>()?;
        let end = rows.iter().position(|(count, _)| count.is_none());
        let take = end.unwrap_or(rows.len());
        let list: Vec<Value> = rows[..take].iter().map(|(c, e)| json!({ "count": c, "error": e })).collect();
        Ok(json!({ "rows": list, "complete": end.is_some() || (rows.len() as i64) < SKIPPED_ROWS_LIMIT }))
    }

    /// `dueRoutines`: active triggers with `next_run_at <= now`, owners in `excluded` left out.
    pub fn due(&self, now_iso: &str, excluded: &[String]) -> Result<Vec<Value>> {
        let t = self.t;
        let sql = format!(
            "SELECT trigger.trigger_id AS trigger_id, trigger.next_run_at AS next_run_at, trigger.schedule_json AS schedule_json,
                    routine.routine_id AS routine_id, routine.{oc} AS {oc}, routine.name AS name,
                    routine.instruction AS instruction, routine.active AS active, routine.timezone AS timezone,
                    routine.limit_policy AS limit_policy, routine.missed_policy AS missed_policy, {run_in}
                    routine.created_at AS created_at, routine.updated_at AS updated_at, NULL AS paused_by_run
             FROM {tt} trigger JOIN {rt} routine ON routine.routine_id = trigger.routine_id
             WHERE routine.active = 1 AND trigger.next_run_at <= ?
             ORDER BY trigger.next_run_at, trigger.trigger_id",
            oc = t.owner_column,
            run_in = if t.run_in_column { "routine.run_in AS run_in, " } else { "" },
            tt = t.trigger_table,
            rt = t.routine_table
        );
        let mut statement = self.db.connection().prepare(&sql)?;
        let mut rows = statement.query([now_iso])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let fields = self.fields(row)?;
            let owner = fields["ownerId"].as_str().unwrap_or("");
            if excluded.iter().any(|e| e == owner) {
                continue;
            }
            let schedule = stored_schedule(&row.get::<_, String>("schedule_json")?);
            let Some(schedule) = self.readable(fields["id"].as_str().unwrap_or(""), schedule)? else { continue };
            let next: String = row.get("next_run_at")?;
            let trigger_id: String = row.get("trigger_id")?;
            let mut routine = fields;
            let id = routine["id"].as_str().unwrap_or("").to_string();
            routine.insert("trigger".into(), self.schedule_trigger(&id)?);
            out.push(json!({ "routine": Value::Object(routine), "triggerId": trigger_id, "nextRunAt": next, "schedule": schedule }));
        }
        Ok(out)
    }

    /// `nextDueAt`: the earliest `next_run_at` of active triggers of non-excluded owners.
    pub fn next_due_at(&self, excluded: &[String]) -> Result<Option<String>> {
        let t = self.t;
        let sql = format!(
            "SELECT trigger.next_run_at, routine.{}, trigger.schedule_json FROM {} trigger JOIN {} routine ON routine.routine_id = trigger.routine_id
             WHERE routine.active = 1 ORDER BY trigger.next_run_at, trigger.trigger_id",
            t.owner_column, t.trigger_table, t.routine_table
        );
        let mut statement = self.db.connection().prepare(&sql)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let owner: String = row.get(1)?;
            if !excluded.contains(&owner) && stored_schedule(&row.get::<_, String>(2)?).is_ok() {
                return Ok(Some(row.get(0)?));
            }
        }
        Ok(None)
    }

    // ---- writes ---------------------------------------------------------------------------------------------

    /// `createRoutine` after TS validated the input. `schedule` is the normalized schedule; the first `next_run_at`
    /// is computed here (`once` uses its instant).
    #[allow(clippy::too_many_arguments)]
    pub fn create(&self, input: &Value) -> Result<Value> {
        let t = self.t;
        let owner_id = s(input, "ownerId");
        let routine_id = s(input, "routineId");
        let now = s(input, "now");
        let timezone = s(input, "timezone");
        let schedule_value = &input["schedule"];
        let sequence_events = [event_of(
            t.routine_aggregate,
            routine_id,
            format!("{}.created", t.event_prefix),
            &input["payload"],
        )];
        let outcome = self.db.dispatch(&format!("{}:create:{routine_id}", t.command_prefix), &sequence_events, |db, seq| {
            let sequence = seq.first().copied().unwrap_or(0);
            db.connection().execute(
                &format!(
                    "INSERT INTO {} (routine_id, {}, name, instruction, active, timezone, limit_policy, missed_policy, created_at,
                       updated_at, last_event_sequence) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    t.routine_table, t.owner_column
                ),
                rusqlite::params![
                    routine_id,
                    owner_id,
                    s(input, "name").trim(),
                    s(input, "instruction").trim(),
                    i64::from(input["active"].as_bool().unwrap_or(false)),
                    timezone,
                    s(input, "limitPolicy"),
                    s(input, "missedPolicy"),
                    now,
                    now,
                    sequence
                ],
            )?;
            if t.run_in_column {
                db.connection().execute(
                    &format!("UPDATE {} SET run_in = ? WHERE routine_id = ?", t.routine_table),
                    rusqlite::params![input.get("runIn").and_then(Value::as_str).unwrap_or("chat"), routine_id],
                )?;
            }
            self.insert_trigger(s(input, "triggerId"), routine_id, timezone, schedule_value, now, sequence)?;
            let created = self.get(owner_id, routine_id)?.ok_or_else(|| err("The routine projection could not be read."))?;
            Ok(created)
        })?;
        Ok(done(outcome))
    }

    fn insert_trigger(&self, trigger_id: &str, routine_id: &str, timezone: &str, schedule_value: &Value, now: &str, sequence: i64) -> Result<()> {
        let now_ms = ms(now)?;
        let next = if schedule_value.get("kind").and_then(Value::as_str) == Some("once") {
            once_instant(schedule_value, timezone)?
        } else {
            schedule::next_occurrence(schedule_value, timezone, now_ms).map_err(sched_input)?
        };
        self.db.connection().execute(
            &format!(
                "INSERT INTO {} (trigger_id, routine_id, schedule_json, next_run_at, created_at, updated_at, last_event_sequence)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                self.t.trigger_table
            ),
            rusqlite::params![trigger_id, routine_id, schedule_value.to_string(), schedule::to_iso(next), now, now, sequence],
        )?;
        Ok(())
    }

    /// `updateRoutine` after TS validated and merged the input (`fields` has the final name, instruction, active,
    /// limitPolicy and missedPolicy; `schedule` is set only when the schedule changed; `reactivating` when it was
    /// paused and is now active).
    pub fn update(&self, input: &Value) -> Result<Value> {
        let t = self.t;
        let owner_id = s(input, "ownerId");
        let routine_id = s(input, "routineId");
        let now = s(input, "now");
        let current = self.get(owner_id, routine_id)?.ok_or_else(|| input_err("This routine no longer exists."))?;
        let timezone = current["timezone"].as_str().unwrap_or("").to_string();
        let events = [event_of(t.routine_aggregate, routine_id, format!("{}.updated", t.event_prefix), &input["payload"])];
        let command = format!("{}:update:{routine_id}:{}", t.command_prefix, s(input, "commandSuffix"));
        let outcome = self.db.dispatch(&command, &events, |db, seq| {
            let sequence = seq.first().copied().unwrap_or(0);
            let conn = db.connection();
            conn.execute(
                &format!(
                    "UPDATE {} SET name = ?, instruction = ?, active = ?, limit_policy = ?, missed_policy = ?, updated_at = ?,
                       last_event_sequence = ? WHERE routine_id = ? AND {} = ?",
                    t.routine_table, t.owner_column
                ),
                rusqlite::params![
                    s(input, "name").trim(),
                    s(input, "instruction").trim(),
                    i64::from(input["active"].as_bool().unwrap_or(false)),
                    s(input, "limitPolicy"),
                    s(input, "missedPolicy"),
                    now,
                    sequence,
                    routine_id,
                    owner_id
                ],
            )?;
            if t.run_in_column
                && let Some(run_in) = input.get("runIn").and_then(Value::as_str)
            {
                conn.execute(&format!("UPDATE {} SET run_in = ? WHERE routine_id = ?", t.routine_table), rusqlite::params![run_in, routine_id])?;
            }
            let schedule_value = &input["schedule"];
            if schedule_value.is_object() {
                conn.execute(&format!("DELETE FROM {} WHERE routine_id = ?", t.trigger_table), [routine_id])?;
                self.insert_trigger(s(input, "triggerId"), routine_id, &timezone, schedule_value, now, sequence)?;
            } else if input.get("reactivating").and_then(Value::as_bool).unwrap_or(false) {
                let stored = &current["trigger"]["schedule"];
                let next = schedule::next_occurrence(stored, &timezone, ms(now)?).map_err(sched)?;
                conn.execute(
                    &format!(
                        "UPDATE {} SET next_run_at = ?, updated_at = ?, last_event_sequence = ? WHERE trigger_id = ? AND routine_id = ?",
                        t.trigger_table
                    ),
                    rusqlite::params![schedule::to_iso(next), now, sequence, current["trigger"]["id"].as_str().unwrap_or(""), routine_id],
                )?;
            }
            self.get(owner_id, routine_id)?.ok_or_else(|| err("The routine projection could not be read."))
        })?;
        Ok(done(outcome))
    }

    /// `delete`: removes the routine, revokes and forgets its webhook routes and receipts.
    pub fn delete(&self, owner_id: &str, routine_id: &str, command_suffix: &str, now: &str) -> Result<()> {
        let t = self.t;
        if self.get_record(owner_id, routine_id)?.is_none() {
            return Err(input_err("This routine no longer exists."));
        }
        let events = [event_of(t.routine_aggregate, routine_id, format!("{}.deleted", t.event_prefix), &json!({ "ownerId": owner_id }))];
        self.db.dispatch(&format!("{}:delete:{routine_id}:{command_suffix}", t.command_prefix), &events, |db, _| {
            let conn = db.connection();
            // Checked again inside the write transaction: a second delete of the same routine that passed the check
            // above while the first one was running finds it gone and fails (nothing is written, the event rolls back).
            if self.get_record(owner_id, routine_id)?.is_none() {
                return Err(input_err("This routine no longer exists."));
            }
            self.revoke_webhooks(&[routine_id.to_string()], true, now)?;
            conn.execute(
                &format!("DELETE FROM {} WHERE routine_id = ? AND {} = ?", t.routine_table, t.owner_column),
                rusqlite::params![routine_id, owner_id],
            )?;
            Ok(Value::Null)
        })?;
        Ok(())
    }

    /// `advanceTrigger`.
    pub fn advance_trigger(&self, routine_id: &str, trigger_id: &str, next_run_at: &str, now: &str) -> Result<()> {
        let t = self.t;
        let current: Option<(String, i64)> = self
            .db
            .connection()
            .query_row(
                &format!("SELECT next_run_at, last_event_sequence FROM {} WHERE trigger_id = ? AND routine_id = ?", t.trigger_table),
                [trigger_id, routine_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((stored, last)) = current else { return Ok(()) };
        if stored == next_run_at {
            return Ok(());
        }
        let events = [event_of(
            t.routine_aggregate,
            routine_id,
            format!("{}.trigger-advanced", t.event_prefix),
            &json!({ "triggerId": trigger_id, "nextRunAt": next_run_at }),
        )];
        self.db.dispatch(&format!("{}-trigger:advance:{trigger_id}:{last}:{next_run_at}", t.command_prefix), &events, |db, seq| {
            db.connection().execute(
                &format!("UPDATE {} SET next_run_at = ?, updated_at = ?, last_event_sequence = ? WHERE trigger_id = ? AND routine_id = ?", t.trigger_table),
                rusqlite::params![next_run_at, now, seq.first().copied().unwrap_or(0), trigger_id, routine_id],
            )?;
            Ok(Value::Null)
        })?;
        Ok(())
    }

    /// `completeTrigger`: the routine becomes inactive.
    pub fn complete_trigger(&self, routine_id: &str, trigger_id: &str, now: &str) -> Result<()> {
        let t = self.t;
        let events = [event_of(t.routine_aggregate, routine_id, format!("{}.trigger-completed", t.event_prefix), &json!({ "triggerId": trigger_id }))];
        self.db.dispatch(&format!("{}-trigger:complete:{trigger_id}", t.command_prefix), &events, |db, seq| {
            db.connection().execute(
                &format!("UPDATE {} SET active = 0, updated_at = ?, last_event_sequence = ? WHERE routine_id = ?", t.routine_table),
                rusqlite::params![now, seq.first().copied().unwrap_or(0), routine_id],
            )?;
            Ok(Value::Null)
        })?;
        Ok(())
    }

    /// `markPausedByRun`.
    pub fn mark_paused_by_run(&self, routine_id: &str, scheduled_for: &str, command_suffix: &str) -> Result<()> {
        let t = self.t;
        let events = [event_of(t.routine_aggregate, routine_id, format!("{}.paused-by-run", t.event_prefix), &json!({ "scheduledFor": scheduled_for }))];
        self.db.dispatch(&format!("{}:paused-by-run:{routine_id}:{command_suffix}", t.command_prefix), &events, |db, seq| {
            db.connection().execute(
                &format!("UPDATE {} SET last_event_sequence = ? WHERE routine_id = ? AND active = 0", t.routine_table),
                rusqlite::params![seq.first().copied().unwrap_or(0), routine_id],
            )?;
            Ok(Value::Null)
        })?;
        Ok(())
    }

    pub fn note_askers(&self, routine_id: &str, askers: &[String], command_suffix: &str) -> Result<()> {
        let t = self.t;
        let events = [event_of(t.routine_aggregate, routine_id, format!("{}.asked-by", t.event_prefix), &json!({ "requesterIds": askers }))];
        self.db.dispatch(&format!("{}:asked-by:{routine_id}:{command_suffix}", t.command_prefix), &events, |_, _| Ok(Value::Null))?;
        Ok(())
    }

    pub fn askers(&self, routine_id: &str) -> Result<Vec<String>> {
        let stored: Option<String> = self
            .db
            .connection()
            .query_row(
                "SELECT json_extract(payload_json, '$.requesterIds') FROM orchestration_events
                 WHERE aggregate_type = ? AND aggregate_id = ? AND json_type(payload_json, '$.requesterIds') = 'array'
                 ORDER BY sequence DESC LIMIT 1",
                [self.t.routine_aggregate, routine_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(stored) = stored else { return Ok(Vec::new()) };
        let ids = parse_stored(&stored)?;
        Ok(ids.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect())
    }

    /// `createRunRow`. `start` is `"scheduled"` or a manual source.
    #[allow(clippy::too_many_arguments)]
    pub fn create_run(&self, routine: &Value, trigger_id: Option<&str>, start: &str, scheduled_for: &str, run_id: &str, command_suffix: &str, now: &str) -> Result<Value> {
        let t = self.t;
        let routine_id = s(routine, "id");
        let command = match trigger_id {
            Some(trigger) => format!("{}-run:scheduled:{trigger}:{scheduled_for}", t.command_prefix),
            None => format!("{}-run:manual:{routine_id}:{command_suffix}", t.command_prefix),
        };
        let (kind, source) = if start == "scheduled" { ("scheduled", None) } else { ("manual", Some(start)) };
        let mut payload = Map::new();
        payload.insert("runId".into(), json!(run_id));
        payload.insert("triggerId".into(), json!(trigger_id));
        payload.insert("kind".into(), json!(kind));
        if let Some(source) = source {
            payload.insert("source".into(), json!(source));
        }
        payload.insert("scheduledFor".into(), json!(scheduled_for));
        let events = [event_of(t.run_aggregate, routine_id, format!("{}.run-created", t.event_prefix), &Value::Object(payload))];
        let outcome = self.db.dispatch(&command, &events, |_, seq| {
            self.insert_run(run_id, routine, trigger_id, kind, source, scheduled_for, now, seq.first().copied().unwrap_or(0))?;
            self.require_run(run_id)
        })?;
        Ok(done(outcome))
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_run(&self, run_id: &str, routine: &Value, trigger_id: Option<&str>, kind: &str, source: Option<&str>, scheduled_for: &str, now: &str, sequence: i64) -> Result<()> {
        let t = self.t;
        self.db.connection().execute(
            &format!(
                "INSERT INTO {} (run_id, routine_id, {}, trigger_id, run_kind, run_source, scheduled_for, routine_name,
                   instruction, {}, status, error, created_at, updated_at, last_event_sequence)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, 'queued', NULL, ?, ?, ?)",
                t.run_table, t.owner_column, t.handle_column
            ),
            rusqlite::params![
                run_id, s(routine, "id"), s(routine, "ownerId"), trigger_id, kind, source, scheduled_for,
                s(routine, "name"), s(routine, "instruction"), now, now, sequence
            ],
        )?;
        Ok(())
    }

    /// `revokeRoutineWebhooks`: remember the route ids as revoked, delete the routes, and with `forget` the receipts.
    fn revoke_webhooks(&self, routine_ids: &[String], forget: bool, now: &str) -> Result<()> {
        let t = self.t;
        let conn = self.db.connection();
        for routine_id in routine_ids {
            conn.execute(
                &format!("INSERT OR IGNORE INTO projection_webhook_route_revocations (route_id, created_at) SELECT route_id, ? FROM {} WHERE routine_id = ?", t.webhook_table),
                rusqlite::params![now, routine_id],
            )?;
            conn.execute(&format!("DELETE FROM {} WHERE routine_id = ?", t.webhook_table), [routine_id])?;
        }
        if forget {
            for routine_id in routine_ids {
                conn.execute(
                    "DELETE FROM projection_webhook_receipts WHERE owner_kind = ? AND routine_id = ?",
                    rusqlite::params![t.owner_kind, routine_id],
                )?;
            }
        }
        Ok(())
    }

    /// `hasWebhookReceipt`.
    fn has_receipt(&self, routine_id: &str, delivery_id: &str, received_at: &str) -> Result<bool> {
        let cutoff = codebot_workflows::receipts::receipt_cutoff(received_at).map_err(err)?;
        Ok(self.db.connection().query_row(
            "SELECT 1 FROM projection_webhook_receipts WHERE owner_kind = ? AND routine_id = ? AND delivery_id = ? AND received_at >= ?",
            rusqlite::params![self.t.owner_kind, routine_id, delivery_id, cutoff],
            |_| Ok(()),
        ).optional()?.is_some())
    }

    /// `insertWebhookReceipt`: drops receipts older than the retention, then adds this one.
    #[allow(clippy::too_many_arguments)]
    fn insert_receipt(&self, receipt_id: &str, routine_id: &str, delivery_id: &str, event_type: &str, status: &str, reason: Option<&str>, run_id: Option<&str>, received_at: &str) -> Result<()> {
        let cutoff = codebot_workflows::receipts::receipt_cutoff(received_at).map_err(err)?;
        let conn = self.db.connection();
        conn.execute("DELETE FROM projection_webhook_receipts WHERE received_at < ?", [&cutoff])?;
        conn.execute(
            "INSERT INTO projection_webhook_receipts (receipt_id, owner_kind, routine_id, delivery_id, event_type, status, reason, run_id, received_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![receipt_id, self.t.owner_kind, routine_id, delivery_id, event_type, status, reason, run_id, received_at],
        )?;
        Ok(())
    }

    /// `receiveWebhookRow`: gone / duplicate / ignored (receipt kept) / too-large / started (receipt, event and run).
    pub fn receive_webhook(&self, input: &Value) -> Result<Value> {
        let t = self.t;
        let (owner_id, routine_id) = (s(input, "ownerId"), s(input, "routineId"));
        let event = &input["event"];
        let Some(routine) = self.get_record(owner_id, routine_id)? else { return Ok(json!({ "kind": "gone" })) };
        if routine["trigger"]["kind"].as_str() != Some("webhook") {
            return Ok(json!({ "kind": "gone" }));
        }
        let (delivery_id, event_type, received_at) = (s(event, "deliveryId"), s(event, "eventType"), s(event, "receivedAt"));
        if self.has_receipt(routine_id, delivery_id, received_at)? {
            return Ok(json!({ "kind": "duplicate" }));
        }
        let trigger = &routine["trigger"];
        let filters: Vec<(String, Value)> = trigger["filters"]
            .as_array()
            .map(|list| list.iter().map(|f| (s(f, "pointer").to_string(), f.get("value").cloned().unwrap_or(Value::Null))).collect())
            .unwrap_or_default();
        let mismatch = if routine["active"].as_bool().unwrap_or(false) {
            flows_events::webhook_mismatch(trigger["eventType"].as_str(), &filters, event_type, &event["data"])
        } else {
            Some("inactive")
        };
        let receipt_id = s(input, "receiptId");
        if let Some(reason) = mismatch {
            self.insert_receipt(receipt_id, routine_id, delivery_id, event_type, "ignored", Some(reason), None, received_at)?;
            return Ok(json!({ "kind": "ignored", "reason": reason }));
        }
        let run_id = s(input, "runId");
        let envelope = json!({
            "version": 1, "id": delivery_id, "routineId": routine_id, "type": event_type,
            "occurredAt": s(event, "occurredAt"), "receivedAt": received_at, "data": event["data"]
        });
        let instruction = flows_events::webhook_run_instruction(s(&routine, "instruction"), &envelope.to_string());
        if instruction.encode_utf16().count() > MESSAGE_TEXT_LIMIT {
            return Ok(json!({ "kind": "too-large" }));
        }
        let events = [event_of(t.run_aggregate, routine_id, format!("{}.run-created", t.event_prefix),
            &json!({ "runId": run_id, "triggerId": null, "kind": "manual", "source": "webhook", "scheduledFor": received_at }))];
        let command = format!("{}-run:webhook:{routine_id}:{}", t.command_prefix, s(input, "commandSuffix"));
        let outcome = self.db.dispatch(&command, &events, |_, seq| {
            self.insert_receipt(receipt_id, routine_id, delivery_id, event_type, "started", None, Some(run_id), received_at)?;
            let mut with_instruction = routine.clone();
            with_instruction["instruction"] = json!(instruction);
            self.insert_run(run_id, &with_instruction, None, "manual", Some("webhook"), received_at, s(input, "now"), seq.first().copied().unwrap_or(0))?;
            Ok(json!({ "kind": "started", "run": self.require_run(run_id)? }))
        })?;
        Ok(done(outcome))
    }

    /// `saveRecord` after TS validated and normalized the input: schedule or webhook trigger, route and secret,
    /// revocation when a webhook routine becomes a schedule routine.
    pub fn save(&self, input: &Value) -> Result<Value> {
        let t = self.t;
        let owner_id = s(input, "ownerId");
        let id = s(input, "routineId");
        let now = s(input, "now");
        let current = self.get_record(owner_id, id)?;
        let trigger = &input["trigger"];
        let command = format!("{}:{}:{id}:{}", t.command_prefix, if current.is_some() { "update" } else { "create" }, s(input, "commandSuffix"));
        let events = [event_of(
            t.routine_aggregate,
            id,
            format!("{}.{}", t.event_prefix, if current.is_some() { "updated" } else { "created" }),
            &input["payload"],
        )];
        let outcome = self.db.dispatch(&command, &events, |db, seq| {
            let sequence = seq.first().copied().unwrap_or(0);
            let conn = db.connection();
            let created_at = current.as_ref().and_then(|c| c["createdAt"].as_str()).unwrap_or(now);
            conn.execute(
                &format!(
                    "INSERT INTO {} (routine_id, {}, name, instruction, active, timezone, limit_policy, missed_policy, created_at, updated_at, last_event_sequence)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT(routine_id) DO UPDATE SET name = excluded.name, instruction = excluded.instruction, active = excluded.active,
                       timezone = excluded.timezone, limit_policy = excluded.limit_policy, missed_policy = excluded.missed_policy,
                       updated_at = excluded.updated_at, last_event_sequence = excluded.last_event_sequence",
                    t.routine_table, t.owner_column
                ),
                rusqlite::params![
                    id, owner_id, s(input, "name").trim(), s(input, "instruction").trim(),
                    i64::from(input["active"].as_bool().unwrap_or(false)), s(input, "timezone"),
                    s(input, "limitPolicy"), s(input, "missedPolicy"), created_at, now, sequence
                ],
            )?;
            if t.run_in_column
                && let Some(run_in) = input.get("runIn").and_then(Value::as_str)
            {
                conn.execute(&format!("UPDATE {} SET run_in = ? WHERE routine_id = ?", t.routine_table), rusqlite::params![run_in, id])?;
            }
            let was_webhook = current.as_ref().is_some_and(|c| c["trigger"]["kind"].as_str() == Some("webhook"));
            if trigger["kind"].as_str() == Some("schedule") {
                let schedule_value = &trigger["schedule"];
                if was_webhook {
                    self.revoke_webhooks(&[id.to_string()], false, now)?;
                }
                // The JSON texts are compared (as TS compares `JSON.stringify` output), not the values.
                #[allow(clippy::cmp_owned)]
                let unchanged = current.as_ref().is_some_and(|c| {
                    c["trigger"]["kind"].as_str() == Some("schedule")
                        && c["timezone"].as_str() == input["timezone"].as_str()
                        && c["trigger"]["schedule"].to_string() == schedule_value.to_string()
                });
                let timezone = s(input, "timezone");
                if unchanged && !current.as_ref().is_some_and(|c| c["active"].as_bool().unwrap_or(false)) && input["active"].as_bool().unwrap_or(false) {
                    let next = schedule::next_occurrence(schedule_value, timezone, ms(now)?).map_err(sched)?;
                    conn.execute(
                        &format!("UPDATE {} SET next_run_at = ?, updated_at = ?, last_event_sequence = ? WHERE routine_id = ?", t.trigger_table),
                        rusqlite::params![schedule::to_iso(next), now, sequence, id],
                    )?;
                } else if !unchanged {
                    conn.execute(&format!("DELETE FROM {} WHERE routine_id = ?", t.trigger_table), [id])?;
                    self.insert_trigger(s(input, "triggerId"), id, timezone, schedule_value, now, sequence)?;
                }
            } else if trigger["kind"].as_str() == Some("webhook") {
                let filters = trigger["filters"].to_string();
                let event_type = trigger.get("eventType").and_then(Value::as_str);
                let secret = trigger.get("secretCiphertext").and_then(Value::as_str);
                if was_webhook {
                    conn.execute(
                        &format!(
                            "UPDATE {} SET event_type = ?, filters_json = ?, secret_ciphertext = COALESCE(?, secret_ciphertext), updated_at = ?, last_event_sequence = ? WHERE routine_id = ?",
                            t.webhook_table
                        ),
                        rusqlite::params![event_type, filters, secret, now, sequence, id],
                    )?;
                } else {
                    conn.execute(&format!("DELETE FROM {} WHERE routine_id = ?", t.trigger_table), [id])?;
                    conn.execute(
                        &format!(
                            "INSERT INTO {} (routine_id, route_id, event_type, filters_json, secret_ciphertext, url, created_at, updated_at, last_event_sequence)
                             VALUES (?, ?, ?, ?, ?, NULL, ?, ?, ?)",
                            t.webhook_table
                        ),
                        rusqlite::params![id, s(input, "routeId"), event_type, filters, secret, now, now, sequence],
                    )?;
                }
            }
            self.get_record(owner_id, id)?.ok_or_else(|| err("The routine projection could not be read."))
        })?;
        Ok(done(outcome))
    }

    /// `importRunRows`: imported (historic) run rows, one event each, in one command.
    pub fn import_runs(&self, input: &Value) -> Result<Value> {
        let t = self.t;
        let (owner_id, routine_id) = (s(input, "ownerId"), s(input, "routineId"));
        let runs = input.get("runs").and_then(Value::as_array).cloned().unwrap_or_default();
        if runs.is_empty() {
            return Ok(json!([]));
        }
        let ids: Vec<String> = input.get("runIds").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
        let events: Vec<EventInput> = runs
            .iter()
            .enumerate()
            .map(|(i, run)| {
                event_of(
                    t.run_aggregate,
                    routine_id,
                    format!("{}.run-imported", t.event_prefix),
                    &json!({ "runId": ids.get(i).cloned().unwrap_or_default(), "status": run["status"], "scheduledFor": run["scheduledFor"] }),
                )
            })
            .collect();
        let command = format!("{}-run:import:{routine_id}:{}", t.command_prefix, s(input, "commandSuffix"));
        let outcome = self.db.dispatch(&command, &events, |db, seq| {
            for (i, run) in runs.iter().enumerate() {
                db.connection().execute(
                    &format!(
                        "INSERT INTO {} (run_id, routine_id, {}, trigger_id, run_kind, run_source, scheduled_for, routine_name,
                           instruction, status, error, missed_count, missed_until, created_at, updated_at, last_event_sequence)
                         VALUES (?, ?, ?, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                        t.run_table, t.owner_column
                    ),
                    rusqlite::params![
                        ids.get(i).cloned().unwrap_or_default(), routine_id, owner_id, s(run, "kind"), opt_s(run, "source"),
                        s(run, "scheduledFor"), s(run, "routineName"), s(run, "instruction"), s(run, "status"), opt_s(run, "error"),
                        run["missed"].get("count").and_then(Value::as_i64), run["missed"].get("until").and_then(Value::as_str),
                        s(run, "createdAt"), s(run, "updatedAt"), seq.get(i).copied().unwrap_or(0)
                    ],
                )?;
            }
            Ok(json!(ids))
        })?;
        Ok(done(outcome))
    }

    fn latest_scheduled_run(&self, trigger_id: &str, from: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .connection()
            .query_row(
                &format!("SELECT MAX(scheduled_for) FROM {} WHERE trigger_id = ? AND run_kind = 'scheduled' AND scheduled_for >= ?", self.t.run_table),
                [trigger_id, from],
                |r| r.get::<_, Option<String>>(0),
            )?)
    }

    /// `skipMissed`: at start-up, runs that are overdue are recorded as skipped (or the last one kept, `run-once`) and
    /// the triggers move to the next future occurrence. `held` is a window of due times that is left alone. `run_ids`
    /// are the ids for the skipped-run rows, used in order.
    pub fn skip_missed(&self, now: &str, held: Option<(&str, &str)>, run_ids: &[String]) -> Result<()> {
        let t = self.t;
        let now_ms = ms(now)?;
        let held = held.map(|(a, b)| Ok::<_, DbError>((ms(a)?, ms(b)?))).transpose()?;
        let sql = format!("SELECT {} FROM {} WHERE active = 1 AND {}", self.routine_columns(), t.routine_table, self.has_schedule());
        let routines = self.query_routines(&sql, vec![], false)?;
        let mut ids = run_ids.iter();
        let mut next_id = || ids.next().cloned().unwrap_or_else(|| "unused".to_string());
        for routine in routines {
            if let Err(error) = self.skip_missed_of(&routine, now, now_ms, held, &mut next_id) {
                tracing::warn!(routine_id = s(&routine, "id"), cause = %error, "The missed runs of a routine could not be recorded.");
            }
        }
        Ok(())
    }

    fn skip_missed_of(
        &self,
        routine: &Value,
        now: &str,
        now_ms: i64,
        held: Option<(i64, i64)>,
        next_id: &mut dyn FnMut() -> String,
    ) -> Result<()> {
        let trigger = &routine["trigger"];
        let schedule_value = &trigger["schedule"];
        let (routine_id, trigger_id) = (s(routine, "id"), s(trigger, "id"));
        let timezone = s(routine, "timezone");
        let due = ms(s(trigger, "nextRunAt"))?;
        if let Some((since, until)) = held && due >= since && due <= until {
            return Ok(());
        }
        let missed_policy = s(routine, "missedPolicy");
        if schedule_value["kind"].as_str() == Some("once") {
            if due <= now_ms {
                if self.latest_scheduled_run(trigger_id, s(trigger, "nextRunAt"))?.is_some() {
                    self.complete_trigger(routine_id, trigger_id, now)?;
                } else if missed_policy != "run-once" {
                    let at = s(trigger, "nextRunAt");
                    self.record_missed(routine, at, at, 1, None, None, &next_id(), now)?;
                }
            }
            return Ok(());
        }
        if due > now_ms {
            let next = schedule::next_occurrence(schedule_value, timezone, now_ms).map_err(sched)?;
            self.advance_trigger(routine_id, trigger_id, &schedule::to_iso(next), now)?;
            return Ok(());
        }
        let first = match self.latest_scheduled_run(trigger_id, s(trigger, "nextRunAt"))? {
            Some(ran) => schedule::next_occurrence(schedule_value, timezone, ms(&ran)?).map_err(sched)?,
            None => due,
        };
        if first > now_ms {
            self.advance_trigger(routine_id, trigger_id, &schedule::to_iso(first), now)?;
            return Ok(());
        }
        let missed = flows::missed_occurrences(schedule_value, timezone, first, now_ms).map_err(sched)?;
        let first_text = schedule::to_iso(first);
        if missed_policy == "run-once" {
            let Some(previous) = missed.previous else { return Ok(()) };
            let count = if missed.truncated { missed.count } else { missed.count - 1 };
            self.record_missed(routine, &first_text, &schedule::to_iso(previous), count, Some(&schedule::to_iso(missed.last)), None, &next_id(), now)?;
        } else {
            self.record_missed(routine, &first_text, &schedule::to_iso(missed.last), missed.count, Some(&schedule::to_iso(missed.next)), None, &next_id(), now)?;
        }
        Ok(())
    }

    fn mutate_run(&self, run_id: &str, event_type: String, command_suffix: &str, apply: impl FnOnce(&Self, i64) -> Result<()>) -> Result<Value> {
        let t = self.t;
        let current = self.require_run(run_id)?;
        let events = [event_of(t.run_aggregate, s(&current, "routineId"), event_type, &json!({ "runId": run_id }))];
        let outcome = self.db.dispatch(&format!("{}-run:update:{run_id}:{command_suffix}", t.command_prefix), &events, |_, seq| {
            apply(self, seq.first().copied().unwrap_or(0))?;
            self.require_run(run_id)
        })?;
        Ok(done(outcome))
    }

    /// `attachHandleRow`.
    pub fn attach_handle(&self, run_id: &str, handle_id: &str, command_suffix: &str, now: &str) -> Result<Value> {
        let t = self.t;
        self.mutate_run(run_id, format!("{}.run-queued", t.event_prefix), command_suffix, |me, sequence| {
            me.db.connection().execute(
                &format!(
                    "UPDATE {} SET {} = ?, status = 'queued', error = NULL, updated_at = ?, last_event_sequence = ? WHERE run_id = ?",
                    t.run_table, t.handle_column
                ),
                rusqlite::params![handle_id, now, sequence, run_id],
            )?;
            Ok(())
        })
    }

    /// `updateRunRow`.
    pub fn update_run_status(&self, run_id: &str, status: &str, error: Option<&str>, command_suffix: &str, now: &str) -> Result<Value> {
        let t = self.t;
        let current = self.require_run(run_id)?;
        if current["status"].as_str() == Some(status) && current["error"].as_str() == error {
            return Ok(current);
        }
        self.mutate_run(run_id, format!("{}.run-{status}", t.event_prefix), command_suffix, |me, sequence| {
            me.db.connection().execute(
                &format!("UPDATE {} SET status = ?, error = ?, updated_at = ?, last_event_sequence = ? WHERE run_id = ?", t.run_table),
                rusqlite::params![status, error, now, sequence, run_id],
            )?;
            Ok(())
        })
    }

    /// `skipOccurrenceRow`. `routine` is the owned routine (`id`, `ownerId`, `name`, `instruction`, `timezone`,
    /// `trigger { id, schedule }`); `run_id` is the id for a new skipped row.
    #[allow(clippy::too_many_arguments)]
    pub fn skip_occurrences(&self, routine: &Value, due: &str, scheduled_for: &str, next_run_at: &str, reason: &str, run_id: &str, now: &str) -> Result<()> {
        let t = self.t;
        let schedule_value = &routine["trigger"]["schedule"];
        let timezone = s(routine, "timezone");
        let (due_ms, scheduled_ms) = (ms(due)?, ms(scheduled_for)?);
        let missed = flows::missed_occurrences(schedule_value, timezone, due_ms, scheduled_ms).map_err(sched)?;
        type Latest = (String, Option<String>, String, Option<String>, Option<i64>, String, Option<String>);
        let latest: Option<Latest> = self
            .db
            .connection()
            .query_row(
                &format!(
                    "SELECT run_id, trigger_id, status, error, missed_count, scheduled_for, missed_until FROM {}
                     WHERE routine_id = ? AND {} = ? ORDER BY created_at DESC, run_id DESC LIMIT 1",
                    t.run_table, t.owner_column
                ),
                [s(routine, "id"), s(routine, "ownerId")],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()?;
        if let Some((latest_id, trigger_id, status, error, Some(count), latest_scheduled, until)) = latest
            && trigger_id.as_deref() == Some(s(&routine["trigger"], "id"))
            && status == "cancelled"
            && error.as_deref() == Some(reason)
        {
            let from = ms(until.as_deref().unwrap_or(&latest_scheduled))?;
            if schedule::next_occurrence(schedule_value, timezone, from).map_err(sched)? == due_ms {
                return self.extend_skipped(routine, &latest_id, count + missed.count, scheduled_for, next_run_at, now);
            }
        }
        self.record_missed(routine, due, scheduled_for, missed.count, Some(next_run_at), Some(reason), run_id, now)
    }

    fn extend_skipped(&self, routine: &Value, run_id: &str, count: i64, until: &str, next_run_at: &str, now: &str) -> Result<()> {
        let t = self.t;
        let trigger_id = s(&routine["trigger"], "id");
        let missed_count = count.min(MISSED_WALK_LIMIT);
        let events = [
            event_of(
                t.run_aggregate,
                s(routine, "id"),
                format!("{}.run-missed", t.event_prefix),
                &json!({ "runId": run_id, "triggerId": trigger_id, "until": until, "count": missed_count }),
            ),
            event_of(
                t.routine_aggregate,
                s(routine, "id"),
                format!("{}.trigger-advanced", t.event_prefix),
                &json!({ "triggerId": trigger_id, "nextRunAt": next_run_at }),
            ),
        ];
        self.db.dispatch(&format!("{}-trigger:skipped:{trigger_id}:{until}", t.command_prefix), &events, |db, seq| {
            let conn = db.connection();
            conn.execute(
                &format!("UPDATE {} SET missed_count = ?, missed_until = ?, updated_at = ?, last_event_sequence = ? WHERE run_id = ?", t.run_table),
                rusqlite::params![missed_count, until, now, seq.first().copied().unwrap_or(0), run_id],
            )?;
            conn.execute(
                &format!("UPDATE {} SET next_run_at = ?, updated_at = ?, last_event_sequence = ? WHERE trigger_id = ? AND routine_id = ?", t.trigger_table),
                rusqlite::params![next_run_at, now, seq.get(1).copied().unwrap_or(0), trigger_id, s(routine, "id")],
            )?;
            Ok(Value::Null)
        })?;
        Ok(())
    }

    /// `recordMissed`: a cancelled scheduled run row for the skipped occurrences, then advance or complete the trigger.
    #[allow(clippy::too_many_arguments)]
    pub fn record_missed(&self, routine: &Value, first: &str, until: &str, count: i64, next_run_at: Option<&str>, reason: Option<&str>, run_id: &str, now: &str) -> Result<()> {
        let t = self.t;
        let trigger_id = s(&routine["trigger"], "id");
        let routine_id = s(routine, "id");
        let scheduled_for = schedule::to_iso(ms(first)?);
        let until_text = if count > 1 { Some(schedule::to_iso(ms(until)?)) } else { None };
        let next = next_run_at.map(|n| ms(n).map(schedule::to_iso)).transpose()?;
        let first_event = event_of(
            t.run_aggregate,
            routine_id,
            format!("{}.run-missed", t.event_prefix),
            &json!({ "runId": run_id, "triggerId": trigger_id, "scheduledFor": scheduled_for, "until": until_text, "count": count }),
        );
        let second = match &next {
            Some(next) => event_of(t.routine_aggregate, routine_id, format!("{}.trigger-advanced", t.event_prefix), &json!({ "triggerId": trigger_id, "nextRunAt": next })),
            None => event_of(t.routine_aggregate, routine_id, format!("{}.trigger-completed", t.event_prefix), &json!({ "triggerId": trigger_id })),
        };
        let command = format!("{}-trigger:{}:{trigger_id}:{scheduled_for}", t.command_prefix, if reason.is_some() { "skipped" } else { "missed" });
        self.db.dispatch(&command, &[first_event, second], |db, seq| {
            let conn = db.connection();
            conn.execute(
                &format!(
                    "INSERT INTO {} (run_id, routine_id, {}, trigger_id, run_kind, scheduled_for, routine_name, instruction,
                       status, error, missed_count, missed_until, created_at, updated_at, last_event_sequence)
                     VALUES (?, ?, ?, ?, 'scheduled', ?, ?, ?, 'cancelled', ?, ?, ?, ?, ?, ?)",
                    t.run_table, t.owner_column
                ),
                rusqlite::params![
                    run_id,
                    routine_id,
                    s(routine, "ownerId"),
                    trigger_id,
                    scheduled_for,
                    s(routine, "name"),
                    s(routine, "instruction"),
                    reason,
                    count,
                    until_text,
                    now,
                    now,
                    seq.first().copied().unwrap_or(0)
                ],
            )?;
            if let Some(next) = &next {
                conn.execute(
                    &format!("UPDATE {} SET next_run_at = ?, updated_at = ?, last_event_sequence = ? WHERE trigger_id = ? AND routine_id = ?", t.trigger_table),
                    rusqlite::params![next, now, seq.get(1).copied().unwrap_or(0), trigger_id, routine_id],
                )?;
            } else {
                conn.execute(
                    &format!("UPDATE {} SET active = 0, updated_at = ?, last_event_sequence = ? WHERE routine_id = ?", t.routine_table),
                    rusqlite::params![now, seq.get(1).copied().unwrap_or(0), routine_id],
                )?;
            }
            Ok(Value::Null)
        })?;
        Ok(())
    }
}

/// `parseEventFilters`: an array of `{ pointer, value }` with a JSON-pointer text and a scalar value.
fn parse_event_filters(text: &str) -> Result<Value> {
    let invalid = || err("Stored event filters are invalid.");
    let parsed = parse_stored(text)?;
    let list = parsed.as_array().ok_or_else(invalid)?;
    for filter in list {
        let pointer = filter.get("pointer").and_then(Value::as_str).ok_or_else(invalid)?;
        let units = pointer.encode_utf16().count();
        let bad_escape = pointer.match_indices('~').any(|(i, _)| !matches!(pointer.as_bytes().get(i + 1), Some(b'0' | b'1')));
        if units > 2048 || !(pointer.is_empty() || (pointer.starts_with('/') && !bad_escape)) {
            return Err(invalid());
        }
        if !matches!(filter.get("value"), Some(Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null)) {
            return Err(invalid());
        }
    }
    Ok(parsed)
}

fn stored_schedule(text: &str) -> Result<Value> {
    let value = parse_stored(text).map_err(|_| err("The stored routine schedule is invalid."))?;
    if value.get("kind").and_then(Value::as_str).is_none() {
        return Err(err("The stored routine schedule is invalid."));
    }
    Ok(value)
}

fn once_instant(schedule_value: &Value, timezone: &str) -> Result<i64> {
    schedule::once_instant(s(schedule_value, "date"), s(schedule_value, "time"), timezone).map_err(sched)
}

// ---- endpoints ----------------------------------------------------------------------------------------------------

fn list_param(input: &Value, key: &str) -> Vec<String> {
    input.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// `db:routines.<op>`; `input.kind` is `agent` or `channel`.
pub fn call(db: &CodeBotDb, op: &str, input: &Value) -> Result<Value> {
    if op.starts_with("route") && crate::webhook_routes::METHODS.contains(&op) {
        return crate::webhook_routes::call(db, op, input);
    }
    if op == "deleteChannel" {
        delete_channel(db, input)?;
        return Ok(Value::Null);
    }
    let store = RoutineStore::new(db, input.get("kind").and_then(Value::as_str).unwrap_or("agent"))?;
    let owner = s(input, "ownerId");
    let routine_id = s(input, "routineId");
    let now = s(input, "now");
    let suffix = s(input, "commandSuffix");
    let list = |rows: Vec<Value>| Ok(Value::Array(rows));
    match op {
        "list" => list(store.list(owner)?),
        "listRecords" => list(store.list_records(owner)?),
        "get" => Ok(json!(store.get(owner, routine_id)?)),
        "getRecord" => Ok(json!(store.get_record(owner, routine_id)?)),
        "run" => Ok(json!(store.run_by_id(s(input, "runId"))?)),
        "runForHandle" => Ok(json!(store.run_for_handle(s(input, "handleId"))?)),
        "listRuns" => list(store.list_runs(
            owner,
            routine_id,
            input.get("limit").and_then(Value::as_i64).unwrap_or(50),
            input.get("withSkipped").and_then(Value::as_bool).unwrap_or(false),
        )?),
        "activeRuns" => list(store.active_runs(owner, routine_id)?),
        "pendingRuns" => list(store.pending_runs()?),
        "skippedBefore" => store.skipped_before(owner, routine_id, s(input, "runId"), s(input, "createdAt")),
        "due" => list(store.due(now, &list_param(input, "excluded"))?),
        "nextDueAt" => Ok(json!(store.next_due_at(&list_param(input, "excluded"))?)),
        "create" => store.create(input),
        "importRuns" => store.import_runs(input),
        "queuedRuns" => list(store.queued_runs()?),
        "openRuns" => list(store.open_runs(owner)?),
        "failedRunsForHandles" => list(store.failed_runs_for_handles(owner, &list_param(input, "handles"))?),
        "ownersWithOpenRuns" => Ok(json!(store.owners_with_open_runs()?)),
        "pauseHiddenAgents" => Ok(json!(store.pause_hidden_agents(&list_param(input, "agentIds"), now)?)),
        "skipMissed" => {
            let held = input.get("held").filter(|h| h.is_object()).map(|h| (s(h, "since"), s(h, "until")));
            store.skip_missed(now, held, &list_param(input, "runIds"))?;
            Ok(Value::Null)
        }
        "save" => store.save(input),
        "receiveWebhook" => store.receive_webhook(input),
        "update" => store.update(input),
        "delete" => {
            store.delete(owner, routine_id, suffix, now)?;
            Ok(Value::Null)
        }
        "advanceTrigger" => {
            store.advance_trigger(routine_id, s(input, "triggerId"), s(input, "nextRunAt"), now)?;
            Ok(Value::Null)
        }
        "completeTrigger" => {
            store.complete_trigger(routine_id, s(input, "triggerId"), now)?;
            Ok(Value::Null)
        }
        "markPausedByRun" => {
            store.mark_paused_by_run(routine_id, s(input, "scheduledFor"), suffix)?;
            Ok(Value::Null)
        }
        "createRun" => store.create_run(
            &input["routine"],
            input.get("triggerId").and_then(Value::as_str),
            s(input, "start"),
            s(input, "scheduledFor"),
            s(input, "runId"),
            suffix,
            now,
        ),
        "attachHandle" => store.attach_handle(s(input, "runId"), s(input, "handleId"), suffix, now),
        "updateRunStatus" => store.update_run_status(s(input, "runId"), s(input, "status"), opt_s(input, "error").as_deref(), suffix, now),
        "skipOccurrences" => {
            store.skip_occurrences(
                &input["routine"],
                s(input, "due"),
                s(input, "scheduledFor"),
                s(input, "nextRunAt"),
                s(input, "reason"),
                s(input, "runId"),
                now,
            )?;
            Ok(Value::Null)
        }
        "recordMissed" => {
            store.record_missed(
                &input["routine"],
                s(input, "first"),
                s(input, "until"),
                input.get("count").and_then(Value::as_i64).unwrap_or(1),
                input.get("nextRunAt").and_then(Value::as_str),
                input.get("reason").and_then(Value::as_str),
                s(input, "runId"),
                now,
            )?;
            Ok(Value::Null)
        }
        other => Err(err(format!("Unknown method db:routines.{other}"))),
    }
}

pub const METHODS: &[&str] = &[
    "list", "listRecords", "get", "getRecord", "run", "runForHandle", "listRuns", "activeRuns", "pendingRuns",
    "skippedBefore", "due", "nextDueAt", "create", "update", "delete", "advanceTrigger", "completeTrigger",
    "queuedRuns", "openRuns", "failedRunsForHandles", "ownersWithOpenRuns", "pauseHiddenAgents", "deleteChannel",
    "markPausedByRun", "importRuns", "skipMissed", "save", "receiveWebhook", "createRun", "attachHandle", "updateRunStatus", "skipOccurrences", "recordMissed",
];

pub(crate) fn delete_history(conn: &rusqlite::Connection, aggregate_type: &str, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let marks = vec!["?"; ids.len()].join(", ");
    let mut args: Vec<Sql> = vec![Sql::Text(aggregate_type.into())];
    args.extend(ids.iter().map(|i| Sql::Text(i.clone())));
    conn.execute(
        &format!(
            "DELETE FROM orchestration_command_receipts WHERE command_id IN (
               SELECT DISTINCT command_id FROM orchestration_events WHERE aggregate_type = ? AND aggregate_id IN ({marks}))"
        ),
        params_from_iter(args.clone()),
    )?;
    conn.execute(
        &format!("DELETE FROM orchestration_events WHERE aggregate_type = ? AND aggregate_id IN ({marks})"),
        params_from_iter(args),
    )?;
    Ok(())
}

fn column(conn: &rusqlite::Connection, sql: &str, arg: &str) -> Result<Vec<String>> {
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map([arg], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// `ChannelStore.delete` as one transaction: the channel, its memories, routines (webhook routes revoked, receipts
/// forgotten), history and context threads. TypeScript checks that the channel exists, runs the member-folder
/// notification and clears its caches around this call. Input: `channelId`, `operationId`, `now`.
pub fn delete_channel(db: &CodeBotDb, input: &Value) -> Result<()> {
    let channel_id = s(input, "channelId");
    let now = s(input, "now");
    let conn = db.connection();
    let thread_ids = column(conn, "SELECT thread_id FROM projection_channel_contexts WHERE channel_id = ? ORDER BY agent_id", channel_id)?;
    let events = [event_of("channel", channel_id, "channel.deleted".into(), &json!({ "threadIds": thread_ids }))];
    let command = format!("channel-delete:{}", s(input, "operationId"));
    db.dispatch(&command, &events, |db, _| {
        let conn = db.connection();
        let memory_ids = column(conn, "SELECT memory_id FROM projection_channel_memories WHERE channel_id = ?", channel_id)?;
        let mut routine_ids = column(
            conn,
            "SELECT DISTINCT aggregate_id FROM orchestration_events
             WHERE aggregate_type = 'channel-routine' AND json_extract(payload_json, '$.ownerId') = ?",
            channel_id,
        )?;
        for table in ["projection_channel_routines", "projection_channel_routine_runs"] {
            for id in column(conn, &format!("SELECT DISTINCT routine_id FROM {table} WHERE channel_id = ?"), channel_id)? {
                if !routine_ids.contains(&id) {
                    routine_ids.push(id);
                }
            }
        }
        RoutineStore::for_tables(db, &CHANNEL).revoke_webhooks(&routine_ids, true, now)?;
        delete_history(conn, "channel", &[channel_id.to_string()])?;
        delete_history(conn, "channel-memory", &memory_ids)?;
        delete_history(conn, "channel-routine", &routine_ids)?;
        delete_history(conn, "channel-routine-run", &routine_ids)?;
        if !routine_ids.is_empty() {
            let marks = vec!["?"; routine_ids.len()].join(", ");
            conn.execute(
                &format!("DELETE FROM projection_channel_routine_triggers WHERE routine_id IN ({marks})"),
                params_from_iter(routine_ids.iter()),
            )?;
        }
        for table in [
            "projection_channel_contexts",
            "projection_channel_summaries",
            "projection_channel_reads",
            "projection_channel_assignments",
            "projection_channel_tasks",
            "projection_channel_messages",
            "projection_channel_routine_runs",
            "projection_channel_routines",
            "projection_channel_memories",
        ] {
            conn.execute(&format!("DELETE FROM {table} WHERE channel_id = ?"), [channel_id])?;
        }
        conn.execute("DELETE FROM projection_channels WHERE channel_id = ?", [channel_id])?;
        for thread_id in &thread_ids {
            delete_history(conn, "thread", std::slice::from_ref(thread_id))?;
            conn.execute(
                "DELETE FROM projection_attachments WHERE owner_kind = 'thread-message' AND owner_id >= ? AND owner_id < ?",
                rusqlite::params![format!("{thread_id}:"), format!("{thread_id};")],
            )?;
            conn.execute("DELETE FROM projection_threads WHERE thread_id = ?", [thread_id])?;
        }
        Ok(Value::Null)
    })?;
    Ok(())
}
