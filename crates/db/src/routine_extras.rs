//! Routine flows and routine results (`routine-flows/routine-flow-store.ts`, `routine-results/routine-result-store.ts`;
//! tables `routine_flow_links|positions|steps`, `routine_result_destinations|deliveries`, and reads of
//! `projection_agent_routines` and `projection_routine_runs`), behind `CODEBOT_RUST_DB_ROUTINEEXTRAS`.
//!
//! TypeScript keeps the graph rules (`routineFlowConnectProblem`, `routineFlowDepths`), ids and the clock; Rust runs the SQL.
//! Single statements are the named catalogue (`db:routineextras.q`, `{op, args}`). The two flow writes that TypeScript ran
//! inside `withTransaction` after reading the links (`createLink`, `deleteLink`) are compare-and-swap endpoints:
//! TypeScript sends the link ids it based its decision on (`expectedLinkIds`), Rust checks them inside the transaction
//! and answers `{conflict: true}` without writing when another writer changed the links (TypeScript then reads again).
//! `clearDestination` is the transaction that removes a result destination and fails its pending deliveries.

use crate::area_sql::{Mode, opt, run_catalogue, s};
use crate::schema::{DbError, Result, now_iso, with_transaction};
use crate::store::CodeBotDb;
use rusqlite::params;
use serde_json::{Value, json};

pub const METHODS: &[&str] = &["q", "createLink", "deleteLinks", "clearDestination"];

const TERMINAL_RUN_STATUSES: &str = "('succeeded', 'failed', 'interrupted', 'cancelled')";

pub fn statement(op: &str) -> Option<(Mode, String)> {
    let run = |sql: &str| Some((Mode::Run, sql.to_string()));
    let get = |sql: &str| Some((Mode::Get, sql.to_string()));
    let all = |sql: &str| Some((Mode::All, sql.to_string()));
    match op {
        // shared
        "routineOwner" => get("SELECT agent_id FROM projection_agent_routines WHERE routine_id = ?"),
        "fInUse" => get(
            "SELECT EXISTS (SELECT 1 FROM routine_flow_links)
               OR EXISTS (SELECT 1 FROM routine_flow_steps WHERE status = 'running') AS used",
        ),
        // routine-flow-store.ts
        "fLinksForRoutines" => all(
            "SELECT * FROM routine_flow_links WHERE routine_id IN (SELECT value FROM json_each(?))
             ORDER BY created_at, link_id",
        ),
        "fLink" => get("SELECT * FROM routine_flow_links WHERE link_id = ?"),
        "fUpdateLinkInstruction" => run("UPDATE routine_flow_links SET instruction = ? WHERE link_id = ?"),
        "fRoutineIdsTouching" => all(
            "SELECT DISTINCT routine_id FROM routine_flow_links WHERE from_agent_id = ? OR to_agent_id = ? ORDER BY routine_id",
        ),
        "fPositions" => all("SELECT node_key, x, y FROM routine_flow_positions WHERE canvas_agent_id = ? ORDER BY node_key"),
        "fSavePosition" => run(
            "INSERT INTO routine_flow_positions (canvas_agent_id, node_key, x, y, updated_at) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(canvas_agent_id, node_key) DO UPDATE SET x = excluded.x, y = excluded.y,
               updated_at = excluded.updated_at",
        ),
        "fRemovePosition" => run("DELETE FROM routine_flow_positions WHERE canvas_agent_id = ? AND node_key = ?"),
        "fSteps" => all("SELECT * FROM routine_flow_steps WHERE run_id = ? ORDER BY created_at, step_id"),
        "fStepForDelivery" => get("SELECT * FROM routine_flow_steps WHERE delivery_id = ?"),
        "fRunningSteps" => all("SELECT * FROM routine_flow_steps WHERE status = 'running' ORDER BY created_at, step_id"),
        "fAddStep" => run(
            "INSERT OR IGNORE INTO routine_flow_steps
               (step_id, run_id, agent_id, delivery_id, input, output, status, error, created_at, updated_at)
             VALUES (?, ?, ?, NULL, ?, ?, ?, ?, ?, ?)",
        ),
        "fAttachDelivery" => run("UPDATE routine_flow_steps SET delivery_id = ?, updated_at = ? WHERE step_id = ?"),
        "fSettleStep" => run(
            "UPDATE routine_flow_steps SET status = ?, output = ?, error = ?, updated_at = ?
             WHERE step_id = ? AND status = 'running'",
        ),
        "fPendingHandoff" => all(
            "SELECT DISTINCT run.run_id FROM routine_flow_steps AS source
             CROSS JOIN projection_routine_runs AS run ON run.run_id = source.run_id
             JOIN routine_flow_links AS link ON link.routine_id = run.routine_id
               AND link.from_agent_id = source.agent_id AND link.created_at <= run.created_at
             WHERE EXISTS (SELECT 1 FROM routine_flow_links)
               AND source.updated_at >= ? AND source.status <> 'running'
               AND NOT EXISTS (
                 SELECT 1 FROM routine_flow_steps AS target
                 WHERE target.run_id = run.run_id AND target.agent_id = link.to_agent_id
               )
             ORDER BY run.run_id",
        ),
        "fEndedRuns" => all(&format!(
            "SELECT * FROM projection_routine_runs AS run
             WHERE run.status IN {TERMINAL_RUN_STATUSES} AND run.updated_at >= ?
               AND NOT EXISTS (
                 SELECT 1 FROM routine_flow_steps AS step WHERE step.run_id = run.run_id AND step.agent_id = run.agent_id
               )
             ORDER BY run.updated_at, run.run_id"
        )),
        "fRun" => get("SELECT * FROM projection_routine_runs WHERE run_id = ?"),
        // routine-result-store.ts
        "rDestination" => get("SELECT * FROM routine_result_destinations WHERE routine_id = ?"),
        "rUpsertDestination" => run(
            "INSERT INTO routine_result_destinations
               (routine_id, connection_id, platform, connection_name, place_id, place_name, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(routine_id) DO UPDATE SET
               platform = excluded.platform, connection_name = excluded.connection_name,
               place_name = excluded.place_name,
               updated_at = CASE
                 WHEN connection_id = excluded.connection_id AND place_id = excluded.place_id THEN updated_at
                 ELSE excluded.updated_at END,
               connection_id = excluded.connection_id, place_id = excluded.place_id",
        ),
        "rRunsWithoutDelivery" => all(
            "SELECT run.run_id, run.routine_id, run.agent_id, run.routine_name, run.delivery_id, run.updated_at AS run_updated_at, destination.*
             FROM projection_routine_runs AS run
             CROSS JOIN routine_result_destinations AS destination ON destination.routine_id = run.routine_id
             WHERE run.status IN ('succeeded', 'failed')
               AND (run.status = 'succeeded'
                 OR (run.status = 'failed' AND EXISTS (SELECT 1 FROM projection_deliveries AS queued
                   WHERE queued.delivery_id = run.delivery_id AND queued.status = 'completed')))
               AND run.updated_at >= ? AND run.updated_at >= destination.updated_at
               AND NOT EXISTS (SELECT 1 FROM routine_result_deliveries AS delivery WHERE delivery.run_id = run.run_id)
             ORDER BY run.updated_at, run.run_id",
        ),
        "rCreateDelivery" => run(
            "INSERT OR IGNORE INTO routine_result_deliveries
               (run_id, routine_id, agent_id, connection_id, platform, connection_name, place_id, place_name, text,
                status, next_attempt_at, expires_at, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        ),
        "rDue" => all(
            "SELECT * FROM routine_result_deliveries
             WHERE status = 'pending' AND next_attempt_at <= ? AND text IS NOT NULL
             ORDER BY next_attempt_at, run_id",
        ),
        "rNextAttemptAt" => get("SELECT MIN(next_attempt_at) AS next FROM routine_result_deliveries WHERE status = 'pending'"),
        "rClaim" => run(
            "UPDATE routine_result_deliveries SET status = 'sending', attempts = attempts + 1, updated_at = ?
             WHERE run_id = ? AND status = 'pending'",
        ),
        "rMarkSent" => run(
            "UPDATE routine_result_deliveries
             SET status = 'sent', reason = NULL, next_attempt_at = NULL, sent_at = ?, updated_at = ?
             WHERE run_id = ? AND status = 'sending'",
        ),
        "rRetryAt" => run(
            "UPDATE routine_result_deliveries SET status = 'pending', next_attempt_at = ?, updated_at = ?
             WHERE run_id = ? AND status = 'sending'",
        ),
        "rEnd" => run(
            "UPDATE routine_result_deliveries SET status = ?, reason = ?, next_attempt_at = NULL, updated_at = ?
             WHERE run_id = ? AND status IN ('pending', 'sending')",
        ),
        "rSendingAgents" => all("SELECT DISTINCT agent_id FROM routine_result_deliveries WHERE status = 'sending'"),
        "rInterruptSending" => run(
            "UPDATE routine_result_deliveries SET status = 'uncertain', reason = 'restart', next_attempt_at = NULL,
               updated_at = ? WHERE status = 'sending'",
        ),
        "rDeliveries" => all(
            "SELECT * FROM routine_result_deliveries WHERE routine_id = ? AND status <> 'quiet'
             ORDER BY created_at DESC, run_id LIMIT ?",
        ),
        "rDeliveryOwner" => get("SELECT agent_id FROM routine_result_deliveries WHERE run_id = ?"),
        "rResend" => run(
            "UPDATE routine_result_deliveries
             SET status = 'pending', reason = NULL, attempts = 0, next_attempt_at = ?, expires_at = ?, updated_at = ?
             WHERE run_id = ? AND status IN ('sent', 'failed', 'uncertain') AND text IS NOT NULL",
        ),
        _ => None,
    }
}

fn link_ids(conn: &rusqlite::Connection, routine_id: &str) -> Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT link_id FROM routine_flow_links WHERE routine_id = ? ORDER BY created_at, link_id",
    )?;
    Ok(statement
        .query_map([routine_id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?)
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// `createLink`: `{routineId, expectedLinkIds, link: {id, routineId, fromAgentId, toAgentId, instruction, createdAt}}`.
fn create_link(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let routine_id = s(input, "routineId");
    let link = input.get("link").cloned().unwrap_or(Value::Null);
    with_transaction(conn, || {
        if link_ids(conn, routine_id)? != strings(input, "expectedLinkIds") {
            return Ok(json!({ "conflict": true }));
        }
        conn.execute(
            "INSERT INTO routine_flow_links (link_id, routine_id, from_agent_id, to_agent_id, instruction, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![s(&link, "id"), s(&link, "routineId"), s(&link, "fromAgentId"), s(&link, "toAgentId"), s(&link, "instruction"), s(&link, "createdAt")],
        )?;
        Ok(json!({ "conflict": false }))
    })
}

/// `deleteLinks`: `{routineId, expectedLinkIds, removeIds}`.
fn delete_links(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let routine_id = s(input, "routineId");
    with_transaction(conn, || {
        if link_ids(conn, routine_id)? != strings(input, "expectedLinkIds") {
            return Ok(json!({ "conflict": true }));
        }
        for id in strings(input, "removeIds") {
            conn.execute("DELETE FROM routine_flow_links WHERE link_id = ?", [id])?;
        }
        Ok(json!({ "conflict": false }))
    })
}

/// `setDestination(routineId, null)`: remove the destination and fail the pending deliveries, in one transaction.
fn clear_destination(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let conn = db.connection();
    let now = opt(input, "now").map_or_else(now_iso, str::to_string);
    with_transaction(conn, || {
        conn.execute(
            "DELETE FROM routine_result_destinations WHERE routine_id = ?",
            [s(input, "routineId")],
        )?;
        conn.execute(
            "UPDATE routine_result_deliveries SET status = 'failed', reason = 'stopped', next_attempt_at = NULL,
               updated_at = ? WHERE routine_id = ? AND status = 'pending'",
            params![now, s(input, "routineId")],
        )?;
        Ok(Value::Null)
    })
}

pub fn call(db: &CodeBotDb, op: &str, input: &Value) -> Result<Value> {
    match op {
        "q" => run_catalogue(db.connection(), statement, input),
        "createLink" => create_link(db, input),
        "deleteLinks" => delete_links(db, input),
        "clearDestination" => clear_destination(db, input),
        other => Err(DbError::Message(format!(
            "Unknown method db:routineextras.{other}"
        ))),
    }
}
