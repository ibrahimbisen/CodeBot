//! Workflow run store (`workflows/workflow-run-store.ts`): runs, steps, webhook receipts and output deliveries
//! (`workflow_runs`, `workflow_steps`, `workflow_webhook_receipts`, `workflow_output_deliveries`), behind
//! `CODEBOT_RUST_DB_WORKFLOWS` (same area switch as `workflows.rs`).
//!
//! Same split as the workflow store: TypeScript decodes rows (`toRun`, `toStep`, graph checks) and supplies ids and the
//! clock; Rust runs the SQL. Single statements are a named catalogue (`db:workflows.q`, input `{op, args}`; `args` are the
//! positional parameters the TS code binds, the SQL text lives here). The multi-statement writes are their own endpoints:
//! `startRun`, `addStep`, `addReceipt`. `startRun` with a `created` callback in TypeScript (the caller adds more rows in
//! the same transaction) stays on the TS path; see status/p4-db.md.

use crate::schema::{DbError, Result, with_transaction};
use crate::store::CodeBotDb;
use crate::workflows::{opt, query, s, text};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};

const RUN_SELECT: &str = "
  SELECT run_id, workflow_id, number, trigger_node_id, from_node_id, source, scheduled_for, graph_json, payload,
    status, error, started_at, ended_at
  FROM workflow_runs";

const STEP_SELECT: &str = "
  SELECT step_id, workflow_id, run_id, node_id, attempt, kind, agent_id, status, delivery_id, turn_id, input,
    settings_json, sources_json, output, branch, error, started_at, ended_at, created_at, rowid AS sequence
  FROM workflow_steps";

const OPEN_RUNS: &str = "('running', 'approval', 'stopping')";
const GH_WAITING: &str = "
  SELECT d.workflow_id, d.node_id, d.delivery_id, d.repository, d.number, d.pull_request, d.title, d.payload,
    d.caused_by_bot, d.received_at FROM workflow_github_deliveries d
  WHERE d.workflow_id = ? AND d.outcome = 'waiting'";
const OPEN_STEPS: &str = "('running', 'approval')";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    All,
    Get,
    Run,
}

/// The statement catalogue: `(op, mode, sql)`.
fn statement(op: &str) -> Option<(Mode, String)> {
    let run = |sql: String| Some((Mode::Run, sql));
    let get = |sql: String| Some((Mode::Get, sql));
    let all = |sql: String| Some((Mode::All, sql));
    match op {
        "ghHasDelivery" => get("SELECT 1 AS found FROM workflow_github_deliveries WHERE workflow_id = ? AND node_id = ? AND delivery_id = ?".into()),
        "ghInsertDelivery" => run("INSERT INTO workflow_github_deliveries (workflow_id, node_id, delivery_id, event, repository, number,
           pull_request, title, received_at, outcome, reason, run_id, payload, caused_by_bot)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(workflow_id, node_id, delivery_id) DO NOTHING".into()),
        "ghNewestDelivery" => get("SELECT delivery_id, received_at, reason FROM workflow_github_deliveries
               WHERE workflow_id = ? AND node_id = ? ORDER BY received_at DESC, delivery_id DESC LIMIT 1".into()),
        "ghMergeOffline" => run("UPDATE workflow_github_deliveries SET received_at = ? WHERE workflow_id = ? AND node_id = ? AND delivery_id = ?".into()),
        "ghRunOpen" => get(format!("SELECT 1 AS found FROM workflow_github_runs g JOIN workflow_runs r ON r.run_id = g.run_id
           WHERE g.workflow_id = ? AND g.repository = ? AND g.number = ?
             AND r.status IN {OPEN_RUNS} LIMIT 1")),
        "ghAddRun" => run("INSERT INTO workflow_github_runs (run_id, workflow_id, node_id, delivery_id, repository, number, pull_request,
           title, caused_by_bot, started_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)".into()),
        "ghBotRunsSince" => get("SELECT COUNT(*) AS count FROM workflow_github_runs
             WHERE repository = ? AND number = ? AND caused_by_bot = 1 AND started_at >= ?".into()),
        "ghSending" => get("SELECT 1 AS found FROM workflow_github_actions
           WHERE workflow_id = ? AND repository = ? AND number = ? AND status = 'sending' AND updated_at >= ? LIMIT 1".into()),
        "ghObjectSeen" => get("SELECT 1 AS found FROM workflow_github_actions
             WHERE workflow_id = ? AND repository = ? AND (number IS NULL OR number = ?) AND updated_at >= ?
               AND instr(char(10) || object_id || char(10), char(10) || ? || char(10)) > 0 LIMIT 1".into()),
        "ghRunItem" => get("SELECT repository, number, pull_request, title FROM workflow_github_runs WHERE run_id = ?".into()),
        "ghAction" => get("SELECT step_id, number, status, object_id FROM workflow_github_actions WHERE action_key = ?".into()),
        "ghStartAction" => run("INSERT INTO workflow_github_actions (action_key, workflow_id, run_id, step_id, repository, number, action, status,
           object_id, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, 'sending', ?, ?, ?)
         ON CONFLICT(action_key) DO UPDATE SET step_id = excluded.step_id, number = excluded.number,
           status = 'sending', object_id = excluded.object_id, updated_at = excluded.updated_at".into()),
        "ghFinishAction" => run("UPDATE workflow_github_actions SET status = 'done', number = coalesce(?, number), object_id = ?, updated_at = ?
         WHERE action_key = ?".into()),
        "ghDropAction" => run("DELETE FROM workflow_github_actions WHERE action_key = ?".into()),
        "ghNextWaiting" => get(format!("{GH_WAITING} AND d.repository = ? AND d.number = ? ORDER BY d.received_at, d.delivery_id LIMIT 1")),
        "ghWaiting" => all(format!("{GH_WAITING} ORDER BY d.received_at, d.delivery_id")),
        "ghWaitingWorkflows" => all("SELECT DISTINCT workflow_id FROM workflow_github_deliveries WHERE outcome = 'waiting'".into()),
        "ghEndWaitingRow" => run("UPDATE workflow_github_deliveries SET outcome = ?, reason = ?, run_id = ?, payload = NULL
         WHERE workflow_id = ? AND node_id = ? AND delivery_id = ? AND outcome = 'waiting'".into()),
        "ghPrune" => run("DELETE FROM workflow_github_deliveries
         WHERE workflow_id = ? AND node_id = ? AND outcome <> 'waiting' AND delivery_id NOT IN (
           SELECT delivery_id FROM workflow_github_deliveries WHERE workflow_id = ? AND node_id = ?
           ORDER BY received_at DESC, delivery_id DESC LIMIT ?)".into()),
        "ghHistoryDeliveries" => all("SELECT node_id, delivery_id, event, repository, number, pull_request, title, received_at, outcome, reason,
             run_id FROM workflow_github_deliveries WHERE workflow_id = ?
           ORDER BY received_at DESC, delivery_id DESC".into()),
        "ghHistoryRuns" => all(format!("SELECT g.run_id, g.repository, g.number, g.pull_request, g.title FROM workflow_github_runs g
           JOIN workflow_runs r ON r.run_id = g.run_id
           WHERE g.workflow_id = ? AND (r.status IN {OPEN_RUNS} OR g.run_id IN (
             SELECT run_id FROM workflow_github_deliveries WHERE workflow_id = ? AND run_id IS NOT NULL))
           ORDER BY g.started_at DESC, g.run_id")),
        "runIdByKey" => get("SELECT run_id FROM workflow_runs WHERE workflow_id = ? AND idempotency_key = ?".into()),
        "hasReceipt" => get("SELECT 1 AS found FROM workflow_webhook_receipts WHERE workflow_id = ? AND node_id = ? AND delivery_id = ? AND received_at >= ?".into()),
        "run" => get(format!("{RUN_SELECT} WHERE run_id = ?")),
        "handoffRun" => get("SELECT source FROM workflow_runs WHERE run_id = ?".into()),
        "handoffSolo" => get("SELECT 1 AS found FROM workflow_steps WHERE step_id = ? AND run_id IS NULL".into()),
        "openRuns" => all(format!("{RUN_SELECT} WHERE status IN {OPEN_RUNS} ORDER BY started_at, run_id")),
        "openRunGraphs" => all(format!("SELECT run_id, graph_json FROM workflow_runs WHERE status IN {OPEN_RUNS}")),
        "setRunStatus" => run(format!(
            "UPDATE workflow_runs SET status = ?, error = ?, ended_at = ?, updated_at = ?
             WHERE run_id = ? AND status IN {OPEN_RUNS} AND (status <> ? OR error IS NOT ?)"
        )),
        "reopenRun" => run("UPDATE workflow_runs SET status = 'running', error = NULL, ended_at = NULL, updated_at = ?
           WHERE run_id = ? AND status IN ('done', 'failed', 'stopped')".into()),
        "steps" => all(format!("{STEP_SELECT} WHERE run_id = ? ORDER BY created_at, attempt, step_id")),
        "step" => get(format!("{STEP_SELECT} WHERE step_id = ?")),
        "earlierSolo" => all(format!("{STEP_SELECT} WHERE run_id IS NULL AND workflow_id = ? AND node_id = ? AND rowid < ? ORDER BY rowid DESC LIMIT ?")),
        "earlierRun" => all(format!("{STEP_SELECT} WHERE run_id = ? AND node_id = ? AND attempt < ? ORDER BY attempt DESC LIMIT ?")),
        "retriedByAnother" => get("SELECT 1 AS found FROM workflow_steps failed
             JOIN workflow_steps newer ON newer.workflow_id = failed.workflow_id AND newer.node_id = failed.node_id
               AND newer.run_id IS failed.run_id AND newer.rowid > failed.rowid
             WHERE failed.step_id = ? AND NOT EXISTS (
               SELECT 1 FROM workflow_steps same WHERE same.workflow_id = failed.workflow_id AND same.request_id = ?)
             LIMIT 1".into()),
        "runningAgentStep" => get(format!("{STEP_SELECT} WHERE delivery_id = ? AND status = 'running' AND kind = 'agent'")),
        "keepAgentAnswer" => run("UPDATE workflow_steps SET output = ?, updated_at = ? WHERE step_id = ? AND delivery_id = ? AND status = 'running'".into()),
        "openSteps" => all(format!("{STEP_SELECT} WHERE status IN {OPEN_STEPS} ORDER BY created_at, step_id")),
        "latestDone" => all(format!(
            "{STEP_SELECT} WHERE workflow_id = ? AND status = 'done'
               AND (run_id IS NULL OR request_id <> run_id || ':' || node_id || ':reused')
             ORDER BY created_at, attempt, step_id"
        )),
        "latestSettled" => all(format!(
            "{STEP_SELECT} WHERE workflow_id = ? AND status IN ('done', 'failed', 'stopped')
               AND (run_id IS NULL OR request_id <> run_id || ':' || node_id || ':reused')
             ORDER BY created_at, attempt, step_id"
        )),
        "mediaOutputs" => all("SELECT output, workflow_id, ended_at FROM workflow_steps
           WHERE kind = 'image' AND status = 'done' AND output IS NOT NULL
           ORDER BY created_at, step_id".into()),
        "recordUsedSettings" => run("UPDATE workflow_steps SET settings_json = ? WHERE step_id = ?".into()),
        "attachDelivery" => run("UPDATE workflow_steps SET delivery_id = ?, updated_at = ? WHERE step_id = ? AND delivery_id IS NULL".into()),
        "replaceDelivery" => run("UPDATE workflow_steps SET delivery_id = ?, turn_id = NULL, updated_at = ? WHERE step_id = ? AND delivery_id = ? AND status = 'running'".into()),
        "attachTurn" => run("UPDATE workflow_steps SET turn_id = ?, updated_at = ? WHERE step_id = ? AND turn_id IS NOT ?".into()),
        "awaitApproval" => run("UPDATE workflow_steps SET status = 'approval', updated_at = ? WHERE step_id = ? AND status = 'running'".into()),
        "settleStep" => run(format!(
            "UPDATE workflow_steps SET status = ?, output = ?, branch = ?, error = ?, ended_at = ?, updated_at = ?,
              started_at = COALESCE(started_at, ?)
             WHERE step_id = ? AND status IN {OPEN_STEPS}"
        )),
        "addOutput" => run("INSERT OR IGNORE INTO workflow_output_deliveries
           (step_id, connection_id, place_id, text, status, created_at, updated_at)
         VALUES (?, ?, ?, ?, 'pending', ?, ?)".into()),
        "output" => get("SELECT * FROM workflow_output_deliveries WHERE step_id = ?".into()),
        "claimOutput" => run("UPDATE workflow_output_deliveries SET status = 'sending', attempts = attempts + 1, updated_at = ?
           WHERE step_id = ? AND status = 'pending'".into()),
        "endOutput" => run("UPDATE workflow_output_deliveries SET status = ?, reason = ?, sent_at = ?, updated_at = ?
         WHERE step_id = ? AND status IN ('pending', 'sending')".into()),
        "pageFirst" => all(format!("{RUN_SELECT} WHERE workflow_id = ? ORDER BY started_at DESC, run_id DESC LIMIT ?")),
        "pageBefore" => all(format!(
            "{RUN_SELECT} WHERE workflow_id = ? AND (started_at < ? OR (started_at = ? AND run_id < ?))
             ORDER BY started_at DESC, run_id DESC LIMIT ?"
        )),
        "pageSolo" => all(format!("{STEP_SELECT} WHERE workflow_id = ? AND run_id IS NULL ORDER BY created_at DESC, step_id DESC LIMIT ?")),
        _ => None,
    }
}

fn sql_arg(value: &Value) -> Sql {
    match value {
        Value::Null => Sql::Null,
        Value::String(t) => text(t),
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::Number(n) if n.is_i64() => Sql::Integer(n.as_i64().unwrap_or(0)),
        Value::Number(n) => n.as_f64().map_or(Sql::Null, Sql::Real),
        other => text(&other.to_string()),
    }
}

fn int(input: &Value, key: &str) -> Option<i64> {
    input.get(key).and_then(Value::as_i64)
}

fn gh_prune(conn: &Connection, workflow_id: &str, node_id: &str, limit: i64) -> Result<()> {
    let (_, sql) = statement("ghPrune").ok_or_else(|| DbError::Message("statement".into()))?;
    conn.execute(&sql, params![workflow_id, node_id, workflow_id, node_id, limit])?;
    Ok(())
}

fn step_by_id(conn: &Connection, step_id: &str) -> Result<Value> {
    Ok(query(conn, &format!("{STEP_SELECT} WHERE step_id = ?"), vec![text(step_id)])?.into_iter().next().unwrap_or(Value::Null))
}

pub fn call(db: &CodeBotDb, op: &str, input: &Value) -> Result<Value> {
    let conn = db.connection();
    match op {
        "q" => {
            let name = s(input, "op");
            let (mode, sql) = statement(name).ok_or_else(|| DbError::Message(format!("Unknown statement {name}")))?;
            let args: Vec<Sql> = input.get("args").and_then(Value::as_array).map(|a| a.iter().map(sql_arg).collect()).unwrap_or_default();
            match mode {
                Mode::All => Ok(Value::Array(query(conn, &sql, args)?)),
                Mode::Get => Ok(query(conn, &sql, args)?.into_iter().next().unwrap_or(Value::Null)),
                Mode::Run => Ok(json!(conn.execute(&sql, params_from_iter(args))?)),
            }
        }
        "ghAddDelivery" => with_transaction(conn, || {
            let args = input.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
            let (_, sql) = statement("ghInsertDelivery").ok_or_else(|| DbError::Message("statement".into()))?;
            conn.execute(&sql, params_from_iter(args.iter().map(sql_arg)))?;
            gh_prune(conn, s(input, "workflowId"), s(input, "nodeId"), int(input, "limit").unwrap_or(0))?;
            Ok(Value::Null)
        }),
        "ghEndWaiting" => with_transaction(conn, || {
            let args = input.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
            let (_, sql) = statement("ghEndWaitingRow").ok_or_else(|| DbError::Message("statement".into()))?;
            conn.execute(&sql, params_from_iter(args.iter().map(sql_arg)))?;
            gh_prune(conn, s(input, "workflowId"), s(input, "nodeId"), int(input, "limit").unwrap_or(0))?;
            Ok(Value::Null)
        }),
        "ghAddOffline" => with_transaction(conn, || {
            let merge_ms = int(input, "mergeMs").unwrap_or(0);
            let from = s(input, "from");
            let to = s(input, "to");
            let from_ms = crate::schema::parse_iso_millis(from).unwrap_or(0);
            let limit = int(input, "limit").unwrap_or(0);
            for trigger in input.get("triggers").and_then(Value::as_array).cloned().unwrap_or_default() {
                let (wf, node) = (s(&trigger, "workflowId").to_string(), s(&trigger, "nodeId").to_string());
                let newest = conn
                    .query_row(
                        "SELECT delivery_id, received_at, reason FROM workflow_github_deliveries
                         WHERE workflow_id = ? AND node_id = ? ORDER BY received_at DESC, delivery_id DESC LIMIT 1",
                        params![wf, node],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
                    )
                    .optional()?;
                if let Some((delivery, received, reason)) = newest {
                    let received_ms = crate::schema::parse_iso_millis(&received);
                    if reason.as_deref() == Some("offline") && received_ms.is_some_and(|ms| from_ms - ms <= merge_ms) {
                        conn.execute(
                            "UPDATE workflow_github_deliveries SET received_at = ? WHERE workflow_id = ? AND node_id = ? AND delivery_id = ?",
                            params![to, wf, node, delivery],
                        )?;
                        continue;
                    }
                }
                conn.execute(
                    "INSERT INTO workflow_github_deliveries (workflow_id, node_id, delivery_id, event, repository, number,
                       pull_request, title, received_at, outcome, reason, run_id, payload, caused_by_bot)
                     VALUES (?, ?, ?, ?, NULL, NULL, NULL, NULL, ?, 'skipped', 'offline', NULL, NULL, 0)
                     ON CONFLICT(workflow_id, node_id, delivery_id) DO NOTHING",
                    params![wf, node, format!("offline:{from}"), s(&trigger, "event"), to],
                )?;
                gh_prune(conn, &wf, &node, limit)?;
            }
            Ok(Value::Null)
        }),
        // startRun plus the follow-up writes TypeScript's `created` callback made in the same transaction (run version,
        // reused steps, webhook receipt, GitHub run and delivery). `after` is `[{op, input}]`, run only for a new run.
        "startRunWith" => with_transaction(conn, || {
            let started = call(db, "startRun", input)?;
            if started.get("created").and_then(Value::as_bool) == Some(true) {
                for step in input.get("after").and_then(Value::as_array).cloned().unwrap_or_default() {
                    crate::workflows::call(db, s(&step, "op"), step.get("input").unwrap_or(&Value::Null))?;
                }
            }
            Ok(started)
        }),
        "startRun" => with_transaction(conn, || {
            let workflow_id = s(input, "workflowId");
            let existing: Option<String> = conn
                .query_row(
                    "SELECT run_id FROM workflow_runs WHERE workflow_id = ? AND idempotency_key = ?",
                    params![workflow_id, s(input, "idempotencyKey")],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(run_id) = existing {
                return Ok(json!({ "created": false, "runId": run_id }));
            }
            let number: Option<i64> = conn
                .query_row(
                    "UPDATE workflows SET next_run_number = next_run_number + 1 WHERE workflow_id = ? RETURNING next_run_number - 1 AS number",
                    [workflow_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(number) = number else {
                return Err(DbError::Message("The workflow of a new run does not exist.".into()));
            };
            let now = s(input, "now");
            conn.execute(
                "INSERT INTO workflow_runs (run_id, workflow_id, number, trigger_node_id, from_node_id, source, scheduled_for,
                  idempotency_key, graph_revision, graph_json, payload, status, started_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'running', ?, ?)",
                params![
                    s(input, "runId"),
                    workflow_id,
                    number,
                    opt(input, "triggerNodeId"),
                    opt(input, "fromNodeId"),
                    s(input, "source"),
                    opt(input, "scheduledFor"),
                    s(input, "idempotencyKey"),
                    int(input, "revision"),
                    s(input, "graphJson"),
                    opt(input, "payload"),
                    now,
                    now
                ],
            )?;
            Ok(json!({ "created": true, "runId": s(input, "runId") }))
        }),
        "addReceipt" => with_transaction(conn, || {
            let cutoff = s(input, "cutoff");
            conn.execute("DELETE FROM workflow_webhook_receipts WHERE received_at < ?", [cutoff])?;
            conn.execute(
                "INSERT INTO workflow_webhook_receipts (receipt_id, workflow_id, node_id, delivery_id, status, reason, run_id, received_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(workflow_id, node_id, delivery_id) DO UPDATE SET status = excluded.status,
                   reason = excluded.reason, run_id = excluded.run_id, received_at = excluded.received_at",
                params![s(input, "receiptId"), s(input, "workflowId"), s(input, "nodeId"), s(input, "deliveryId"), s(input, "status"), opt(input, "reason"), opt(input, "runId"), s(input, "receivedAt")],
            )?;
            Ok(Value::Null)
        }),
        "addStep" => with_transaction(conn, || {
            let workflow_id = s(input, "workflowId");
            let existing: Option<String> = conn
                .query_row(
                    "SELECT step_id FROM workflow_steps WHERE workflow_id = ? AND request_id = ?",
                    params![workflow_id, s(input, "requestId")],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(step_id) = existing {
                return step_by_id(conn, &step_id);
            }
            let run_id = opt(input, "runId");
            let attempt: i64 = match run_id {
                None => 1,
                Some(run) => conn.query_row(
                    "SELECT COALESCE(MAX(attempt), 0) + 1 AS attempt FROM workflow_steps WHERE run_id = ? AND node_id = ?",
                    params![run, s(input, "nodeId")],
                    |r| r.get(0),
                )?,
            };
            let now = s(input, "now");
            let status = s(input, "status");
            let ended = if status == "running" || status == "approval" { None } else { Some(now) };
            conn.execute(
                "INSERT INTO workflow_steps (step_id, workflow_id, run_id, node_id, attempt, request_id, kind, agent_id, status,
                  input, settings_json, sources_json, output, branch, error, started_at, ended_at, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    s(input, "stepId"),
                    workflow_id,
                    run_id,
                    s(input, "nodeId"),
                    attempt,
                    s(input, "requestId"),
                    s(input, "kind"),
                    opt(input, "agentId"),
                    status,
                    s(input, "input"),
                    opt(input, "settingsJson"),
                    opt(input, "sourcesJson"),
                    opt(input, "output"),
                    opt(input, "branch"),
                    opt(input, "error"),
                    now,
                    ended,
                    now,
                    now
                ],
            )?;
            step_by_id(conn, s(input, "stepId"))
        }),
        other => Err(DbError::Message(format!("Unknown method db:workflows.{other}"))),
    }
}

pub const METHODS: &[&str] = &["q", "startRun", "startRunWith", "addReceipt", "addStep", "ghAddDelivery", "ghEndWaiting", "ghAddOffline"];
