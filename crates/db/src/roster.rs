//! Agent roster (`projection_agents`): port of the read and `replaceAgents` parts of `database/agent-roster.ts`.
//!
//! Agents travel as JSON TEXT (`agent_json`), exactly as `JSON.stringify` made it on the TypeScript side, so the
//! stored bytes stay identical to what the TS store writes. Rust reads `id`, `threadId`, `model`, `updatedAt`
//! and `name` out of the text and never re-serializes it.
//!
//! `hard_delete_agent` is the port of `hardDeleteAgent` (with `revokeRoutineWebhooks` for the agent routine tables).

use crate::line_json::parse_stored;
use crate::schema::{DbError, Result, now_iso};
use crate::store::{CodeBotDb, EventInput};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnclaimedThread {
    pub thread_id: String,
    pub agent_id: String,
}

/// One row of the roster. The columns still tell the main things of the agent when the JSON is damaged. The title of the
/// main chat is the name of the agent.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredAgentRow {
    pub agent_id: String,
    pub thread_id: Option<String>,
    pub model: String,
    pub updated_at: Option<String>,
    pub name: Option<String>,
    pub json: String,
}

/// One agent from the wire: the exact JSON text plus the fields the projection needs.
struct AgentRow {
    json: String,
    id: String,
    thread_id: Option<String>,
    model: Option<String>,
    updated_at: Option<String>,
    name: Option<String>,
}

fn text_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn parse_agent(json: &str) -> Result<AgentRow> {
    let value = parse_stored(json).map_err(|e| DbError::Message(format!("Invalid agent JSON: {e}")))?;
    let Some(id) = text_field(&value, "id") else {
        return Err(DbError::Message("Invalid agent JSON: id is required.".into()));
    };
    Ok(AgentRow {
        json: json.to_owned(),
        id,
        thread_id: text_field(&value, "threadId"),
        model: text_field(&value, "model"),
        updated_at: text_field(&value, "updatedAt"),
        name: text_field(&value, "name"),
    })
}

pub struct AgentRoster<'a> {
    db: &'a CodeBotDb,
}

impl<'a> AgentRoster<'a> {
    pub fn new(db: &'a CodeBotDb) -> Self {
        Self { db }
    }

    /// `listAgents`, as the stored JSON texts in roster order.
    pub fn list_agents(&self) -> Result<Vec<String>> {
        Ok(self.agent_rows()?.into_iter().map(|row| row.json).collect())
    }

    /// The rows of the roster, in roster order.
    pub fn agent_rows(&self) -> Result<Vec<StoredAgentRow>> {
        let mut statement = self.db.connection().prepare(
            "SELECT agent.agent_id, agent.thread_id, agent.model, agent.updated_at, thread.title, agent.agent_json
             FROM projection_agents AS agent LEFT JOIN projection_threads AS thread ON thread.thread_id = agent.thread_id
             ORDER BY agent.sort_order, agent.agent_id",
        )?;
        let rows = statement.query_map([], |r| {
            Ok(StoredAgentRow {
                agent_id: r.get(0)?,
                thread_id: r.get(1)?,
                model: r.get(2)?,
                updated_at: r.get(3)?,
                name: r.get(4)?,
                json: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn get_agent(&self, agent_id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .connection()
            .prepare_cached("SELECT agent_json FROM projection_agents WHERE agent_id = ?")?
            .query_row([agent_id], |r| r.get(0))
            .optional()?)
    }

    pub fn unclaimed_threads(&self) -> Result<Vec<UnclaimedThread>> {
        let mut statement = self.db.connection().prepare(
            "SELECT thread_id, agent_id FROM projection_threads
           WHERE thread_id NOT IN (SELECT thread_id FROM projection_agents WHERE thread_id IS NOT NULL)
             AND thread_id NOT IN (SELECT thread_id FROM projection_channel_contexts)
             AND thread_id NOT IN (SELECT thread_id FROM projection_messaging_threads)
             AND thread_id NOT IN (SELECT thread_id FROM projection_agent_threads)
           ORDER BY thread_id",
        )?;
        let rows = statement.query_map([], |r| Ok(UnclaimedThread { thread_id: r.get(0)?, agent_id: r.get(1)? }))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// `latestRosterAgents`: the agents of the newest roster event, each as JSON text. Anything unexpected is `[]`.
    pub fn latest_roster_agents(&self) -> Result<Vec<String>> {
        let payload: Option<String> = self
            .db
            .connection()
            .query_row(
                "SELECT payload_json FROM orchestration_events
           WHERE aggregate_type = 'agents' AND aggregate_id = 'agents'
           ORDER BY sequence DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(payload) = payload else { return Ok(Vec::new()) };
        #[derive(serde::Deserialize)]
        struct Payload {
            agents: Vec<Box<serde_json::value::RawValue>>,
        }
        // TS `JSON.stringify` writes a lone UTF-16 surrogate as an escape (a text cut inside an emoji). serde_json keeps
        // it in a raw value, and every later strict parse of that agent fails, so it becomes U+FFFD here, as everywhere
        // else in this crate (`line_json`).
        let payload = crate::line_json::replace_lone_surrogates(&payload).unwrap_or(payload);
        Ok(serde_json::from_str::<Payload>(&payload)
            .map(|p| p.agents.iter().map(|a| a.get().to_owned()).collect())
            .unwrap_or_default())
    }

    /// `replaceAgents`. `payload_json` is the event payload text (`{"agents":[...]}` with an optional
    /// `modelChange`), built by the caller with `JSON.stringify`.
    pub fn replace_agents(&self, command_id: &str, agents: &[String], event_type: &str, payload_json: &str) -> Result<()> {
        let rows = agents.iter().map(|a| parse_agent(a)).collect::<Result<Vec<_>>>()?;
        self.db.dispatch(
            command_id,
            &[EventInput {
                aggregate_type: "agents".into(),
                aggregate_id: "agents".into(),
                event_type: event_type.into(),
                payload_json: payload_json.into(),
                occurred_at: None,
            }],
            |db, sequences| {
                let sequence = sequences.first().copied().unwrap_or(0);
                let conn = db.connection();
                let unique = rows.iter().map(|a| a.id.as_str()).collect::<HashSet<_>>().len() == rows.len();
                if unique {
                    write_changed_agents(conn, &rows, sequence)?;
                } else {
                    conn.execute_batch("DELETE FROM projection_agents")?;
                    for (index, agent) in rows.iter().enumerate() {
                        insert_agent_row(conn, agent, index, sequence)?;
                        if agent.thread_id.is_some() {
                            ensure_thread_projection(conn, agent, sequence)?;
                        }
                    }
                }
                prune_roster_events(conn, sequence)?;
                Ok(Value::Null)
            },
        )?;
        Ok(())
    }

    /// `hardDeleteAgent`: remove an agent and everything that hangs off it, forgetting its history and secrets.
    /// `payload_json` is the event payload text (`{"agents": remainingAgents}`).
    pub fn hard_delete_agent(&self, command_id: &str, agent_id: &str, thread_id: Option<&str>, payload_json: &str) -> Result<()> {
        self.db.dispatch(
            command_id,
            &[EventInput {
                aggregate_type: "agents".into(),
                aggregate_id: "agents".into(),
                event_type: "agents.rebased-after-delete".into(),
                payload_json: payload_json.into(),
                occurred_at: None,
            }],
            |db, sequences| {
                let sequence = sequences.first().copied().unwrap_or(0);
                hard_delete(db.connection(), agent_id, thread_id, sequence)?;
                Ok(Value::Null)
            },
        )?;
        Ok(())
    }
}

fn column_strings(conn: &rusqlite::Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<String>> {
    let mut statement = conn.prepare(sql)?;
    Ok(statement.query_map(args, |r| r.get(0))?.collect::<std::result::Result<_, _>>()?)
}

fn placeholders(count: usize) -> String {
    vec!["?"; count].join(", ")
}

const EVENT_TYPES: &str = "WITH RECURSIVE types(name) AS (
       SELECT MIN(aggregate_type) FROM orchestration_events
       UNION ALL
       SELECT (SELECT MIN(aggregate_type) FROM orchestration_events WHERE aggregate_type > types.name)
         FROM types WHERE types.name IS NOT NULL
     )
     SELECT name FROM types WHERE name IS NOT NULL";

fn events_of(types: usize, owners: usize) -> String {
    format!(
        "((aggregate_type IN ({}) AND aggregate_id IN ({})) OR
              (aggregate_type = 'agents' AND aggregate_id = 'agents' AND sequence < ?))",
        placeholders(types),
        placeholders(owners)
    )
}

fn hard_delete(conn: &rusqlite::Connection, agent_id: &str, thread_id: Option<&str>, sequence: i64) -> Result<()> {
    for table in ["agent_usage_records", "agent_usage_checkpoints", "agent_usage_activity", "agent_usage_skill_loads"] {
        conn.execute(&format!("DELETE FROM {table} WHERE agent_id = ?"), [agent_id])?;
    }
    conn.execute(
        "DELETE FROM orchestration_command_receipts WHERE command_id IN (SELECT command_id FROM orchestration_events WHERE aggregate_type = 'agent-usage' AND aggregate_id = ?)",
        [agent_id],
    )?;
    conn.execute("DELETE FROM orchestration_events WHERE aggregate_type = 'agent-usage' AND aggregate_id = ?", [agent_id])?;
    let memory_ids = column_strings(conn, "SELECT memory_id FROM projection_agent_memories WHERE agent_id = ?", &[&agent_id])?;
    let routine_ids = column_strings(conn, "SELECT routine_id FROM projection_agent_routines WHERE agent_id = ?", &[&agent_id])?;
    if !memory_ids.is_empty() {
        let marks = placeholders(memory_ids.len());
        let args: Vec<&dyn rusqlite::ToSql> = memory_ids.iter().map(|m| m as &dyn rusqlite::ToSql).collect();
        conn.execute(
            &format!(
                "DELETE FROM orchestration_command_receipts WHERE command_id IN (
               SELECT DISTINCT command_id
               FROM orchestration_events
               WHERE aggregate_type = 'agent-memory' AND aggregate_id IN ({marks})
             )"
            ),
            args.as_slice(),
        )?;
        conn.execute(
            &format!(
                "DELETE FROM orchestration_events
             WHERE aggregate_type = 'agent-memory' AND aggregate_id IN ({marks})"
            ),
            args.as_slice(),
        )?;
    }
    if !routine_ids.is_empty() {
        let marks = placeholders(routine_ids.len());
        let args: Vec<&dyn rusqlite::ToSql> = routine_ids.iter().map(|m| m as &dyn rusqlite::ToSql).collect();
        conn.execute(
            &format!(
                "DELETE FROM orchestration_command_receipts WHERE command_id IN (
               SELECT DISTINCT command_id FROM orchestration_events
               WHERE aggregate_type IN ('agent-routine', 'routine-run') AND aggregate_id IN ({marks})
             )"
            ),
            args.as_slice(),
        )?;
        conn.execute(
            &format!(
                "DELETE FROM orchestration_events
             WHERE aggregate_type IN ('agent-routine', 'routine-run') AND aggregate_id IN ({marks})"
            ),
            args.as_slice(),
        )?;
    }
    let hosted = "aggregate_type = 'hosted-site-terminal'
               AND event_type = 'hosted-site.terminal-pending'
               AND COALESCE(json_extract(payload_json, '$.agentId'), json_extract(payload_json, '$.botId')) = ?";
    conn.execute(
        &format!(
            "DELETE FROM orchestration_command_receipts WHERE command_id IN (
             SELECT DISTINCT command_id FROM orchestration_events
             WHERE {hosted}
           )"
        ),
        [agent_id],
    )?;
    conn.execute(&format!("DELETE FROM orchestration_events WHERE {hosted}"), [agent_id])?;
    let types = column_strings(conn, EVENT_TYPES, &[])?;
    let filter = events_of(types.len(), 1 + usize::from(thread_id.is_some()));
    let mut args: Vec<rusqlite::types::Value> = types.into_iter().map(Into::into).collect();
    args.push(agent_id.to_string().into());
    if let Some(thread) = thread_id {
        args.push(thread.to_string().into());
    }
    args.push(sequence.into());
    conn.execute(
        &format!(
            "DELETE FROM orchestration_command_receipts WHERE command_id IN (
             SELECT DISTINCT command_id FROM orchestration_events WHERE {filter}
           )"
        ),
        rusqlite::params_from_iter(args.iter()),
    )?;
    conn.execute(&format!("DELETE FROM orchestration_events WHERE {filter}"), rusqlite::params_from_iter(args.iter()))?;
    conn.execute("DELETE FROM projection_agents WHERE agent_id = ?", [agent_id])?;
    conn.execute("DELETE FROM projection_agent_memories WHERE agent_id = ?", [agent_id])?;
    // revokeRoutineWebhooks("agent", routineIds, { forget: true }) at the current time.
    let now = now_iso();
    for routine_id in &routine_ids {
        conn.execute(
            "INSERT OR IGNORE INTO projection_webhook_route_revocations (route_id, created_at)
     SELECT route_id, ? FROM projection_routine_webhooks WHERE routine_id = ?",
            params![now, routine_id],
        )?;
        conn.execute("DELETE FROM projection_routine_webhooks WHERE routine_id = ?", [routine_id])?;
    }
    for routine_id in &routine_ids {
        conn.execute("DELETE FROM projection_webhook_receipts WHERE owner_kind = ? AND routine_id = ?", params!["agent", routine_id])?;
    }
    conn.execute("DELETE FROM projection_agent_routines WHERE agent_id = ?", [agent_id])?;
    conn.execute("DELETE FROM routine_flow_links WHERE from_agent_id = ? OR to_agent_id = ?", [agent_id, agent_id])?;
    conn.execute(
        "DELETE FROM routine_flow_positions WHERE canvas_agent_id = ? OR node_key = ?",
        [agent_id, &format!("agent:{agent_id}")],
    )?;
    conn.execute("DELETE FROM routine_flow_steps WHERE agent_id = ?", [agent_id])?;
    conn.execute(
        "UPDATE workflows SET graph_revision = graph_revision + 1
           WHERE workflow_id IN (SELECT workflow_id FROM workflow_nodes WHERE agent_id = ?)",
        [agent_id],
    )?;
    conn.execute(
        "UPDATE workflow_nodes SET agent_id = NULL, fields_json = json_remove(fields_json, '$.agentId') WHERE agent_id = ?",
        [agent_id],
    )?;
    conn.execute("UPDATE workflow_steps SET agent_id = NULL WHERE agent_id = ?", [agent_id])?;
    conn.execute("DELETE FROM agent_waits WHERE agent_id = ?", [agent_id])?;
    conn.execute("DELETE FROM projection_reactions WHERE agent_id = ?", [agent_id])?;
    conn.execute("DELETE FROM projection_deliveries WHERE recipient_agent_id = ?", [agent_id])?;
    conn.execute("DELETE FROM projection_queue_state WHERE agent_id = ?", [agent_id])?;
    if let Some(thread) = thread_id {
        conn.execute("DELETE FROM projection_threads WHERE thread_id = ?", [thread])?;
    }
    Ok(())
}

fn insert_agent_row(conn: &rusqlite::Connection, agent: &AgentRow, index: usize, sequence: i64) -> Result<()> {
    conn.prepare_cached(
        "
  INSERT INTO projection_agents
    (agent_id, thread_id, model, updated_at, sort_order, agent_json, last_event_sequence)
  VALUES (?, ?, ?, ?, ?, ?, ?)",
    )?
    .execute(params![agent.id, agent.thread_id, agent.model, agent.updated_at, index as i64, agent.json, sequence])?;
    Ok(())
}

fn write_changed_agents(conn: &rusqlite::Connection, agents: &[AgentRow], sequence: i64) -> Result<()> {
    let mut stored: HashMap<String, (i64, String)> = HashMap::new();
    {
        let mut statement = conn.prepare_cached("SELECT agent_id, sort_order, agent_json FROM projection_agents")?;
        let rows = statement.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)?, r.get::<_, String>(2)?))))?;
        for row in rows {
            let (id, value) = row?;
            stored.insert(id, value);
        }
    }
    let kept: HashSet<&str> = agents.iter().map(|a| a.id.as_str()).collect();
    for id in stored.keys() {
        if !kept.contains(id.as_str()) {
            conn.prepare_cached("DELETE FROM projection_agents WHERE agent_id = ?")?.execute([id])?;
        }
    }
    for (index, agent) in agents.iter().enumerate() {
        let row = stored.get(&agent.id);
        let changed = row.is_none_or(|(sort_order, json)| *sort_order != index as i64 || *json != agent.json);
        if changed && row.is_some() {
            conn.prepare_cached(
                "UPDATE projection_agents
         SET thread_id = ?, model = ?, updated_at = ?, sort_order = ?, agent_json = ?, last_event_sequence = ?
         WHERE agent_id = ?",
            )?
            .execute(params![agent.thread_id, agent.model, agent.updated_at, index as i64, agent.json, sequence, agent.id])?;
        } else if changed {
            insert_agent_row(conn, agent, index, sequence)?;
        }
        if agent.thread_id.is_some() {
            if changed {
                ensure_thread_projection(conn, agent, sequence)?;
            } else {
                claim_thread_projection(conn, agent, sequence)?;
            }
        }
    }
    Ok(())
}

fn ensure_thread_projection(conn: &rusqlite::Connection, agent: &AgentRow, sequence: i64) -> Result<()> {
    let Some(thread_id) = &agent.thread_id else { return Ok(()) };
    let updated = agent.updated_at.clone().unwrap_or_else(now_iso);
    conn.prepare_cached(
        "
      INSERT INTO projection_threads
        (thread_id, agent_id, title, active_turn_id, created_at, updated_at, last_event_sequence)
      VALUES (?, ?, ?, NULL, ?, ?, ?)
      ON CONFLICT(thread_id) DO UPDATE SET
        agent_id = excluded.agent_id,
        title = excluded.title,
        updated_at = excluded.updated_at,
        last_event_sequence = MAX(projection_threads.last_event_sequence, excluded.last_event_sequence)
    ",
    )?
    .execute(params![thread_id, agent.id, agent.name, updated, updated, sequence])?;
    Ok(())
}

fn claim_thread_projection(conn: &rusqlite::Connection, agent: &AgentRow, sequence: i64) -> Result<()> {
    let Some(thread_id) = &agent.thread_id else { return Ok(()) };
    let updated = agent.updated_at.clone().unwrap_or_else(now_iso);
    conn.prepare_cached(
        "
    INSERT INTO projection_threads
      (thread_id, agent_id, title, active_turn_id, created_at, updated_at, last_event_sequence)
    VALUES (?, ?, ?, NULL, ?, ?, ?)
    ON CONFLICT(thread_id) DO UPDATE SET
      agent_id = excluded.agent_id,
      title = excluded.title,
      updated_at = excluded.updated_at,
      last_event_sequence = MAX(projection_threads.last_event_sequence, excluded.last_event_sequence)
    WHERE projection_threads.agent_id IS NOT excluded.agent_id OR projection_threads.title IS NOT excluded.title
  ",
    )?
    .execute(params![thread_id, agent.id, agent.name, updated, updated, sequence])?;
    Ok(())
}

/// `pruneRosterEvents` with `deleteReceiptsOf`.
fn prune_roster_events(conn: &rusqlite::Connection, retained: i64) -> Result<()> {
    let older = "aggregate_type = 'agents' AND aggregate_id = 'agents' AND sequence < ?
      AND event_type <> 'agent.model-changed'";
    let ids: Vec<String> = {
        let mut statement = conn.prepare(&format!("SELECT command_id FROM orchestration_events WHERE {older}"))?;
        statement.query_map([retained], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?
    };
    if ids.is_empty() {
        return Ok(());
    }
    conn.execute(&format!("DELETE FROM orchestration_events WHERE {older}"), [retained])?;
    for id in &ids {
        conn.prepare_cached(
            "DELETE FROM orchestration_command_receipts
     WHERE command_id = ?
       AND NOT EXISTS (SELECT 1 FROM orchestration_events WHERE command_id = ?)",
        )?
        .execute([id, id])?;
    }
    Ok(())
}

/// `AgentRoster.ensureThreadProjection` for the conversation writer: `agent_json` is the stored agent.
pub(crate) fn ensure_projection_of(conn: &rusqlite::Connection, agent_json: &str, sequence: i64) -> Result<()> {
    ensure_thread_projection(conn, &parse_agent(agent_json)?, sequence)
}

#[cfg(test)]
mod lone_surrogate_tests {
    use super::{AgentRoster, EVENT_TYPES, column_strings, events_of};
    use crate::store::CodeBotDb;

    #[test]
    fn the_events_of_a_deleted_agent_are_found_with_the_index() {
        let dir = tempfile::tempdir().expect("temp");
        let db = CodeBotDb::open(dir.path()).expect("open");
        for (number, (kind, owner)) in
            [("agent-usage", "a1"), ("direct-thread", "a1"), ("thread", "t1"), ("thread", "t2"), ("agents", "agents")].iter().enumerate()
        {
            db.connection()
                .execute(
                    "INSERT INTO orchestration_events (event_id, command_id, aggregate_type, aggregate_id, event_type, occurred_at, payload_json)
                     VALUES (?1, ?1, ?2, ?3, 'x', '2026-01-01T00:00:00.000Z', '{}')",
                    rusqlite::params![format!("e{number}"), kind, owner],
                )
                .expect("insert");
        }
        let types = column_strings(db.connection(), EVENT_TYPES, &[]).expect("types");
        assert_eq!(types, ["agent-usage", "agents", "direct-thread", "thread"]);
        let filter = events_of(types.len(), 2);
        let mut args = types.clone();
        args.extend(["a1".to_owned(), "t1".to_owned(), "0".to_owned()]);
        let read = |sql: &str, column: usize| -> Vec<String> {
            let mut statement = db.connection().prepare(sql).expect("prepare");
            let rows = statement.query_map(rusqlite::params_from_iter(args.iter()), |row| row.get(column)).expect("query");
            rows.collect::<Result<_, _>>().expect("rows")
        };
        let mut found = read(&format!("SELECT event_id FROM orchestration_events WHERE {filter}"), 0);
        found.sort();
        assert_eq!(found, ["e0", "e1", "e2"]);
        let plan = read(&format!("EXPLAIN QUERY PLAN DELETE FROM orchestration_events WHERE {filter}"), 3);
        assert!(plan.iter().all(|step| !step.contains("SCAN orchestration_events")), "{plan:?}");
    }

    /// TS `JSON.parse` reads a roster payload with a lone UTF-16 surrogate escape (a name cut inside an emoji); the
    /// roster must not come back empty.
    #[test]
    fn latest_roster_agents_reads_a_payload_with_a_lone_surrogate() {
        const BS: char = '\\';
        let dir = tempfile::tempdir().expect("temp");
        let db = CodeBotDb::open(dir.path()).expect("open");
        let payload = format!(
            r#"{{"agents":[{{"id":"a1","name":"Bot {BS}ud83d"}},{{"id":"a2","name":"ok {BS}ud83d{BS}ude00"}}]}}"#
        );
        db.connection()
            .execute(
                "INSERT INTO orchestration_events (event_id, command_id, aggregate_type, aggregate_id, event_type, occurred_at, payload_json)
                 VALUES ('e1', 'c1', 'agents', 'agents', 'agents.replaced', '2026-01-01T00:00:00.000Z', ?)",
                [payload],
            )
            .expect("insert");
        let agents = AgentRoster::new(&db).latest_roster_agents().expect("read");
        assert_eq!(
            agents,
            vec![
                format!(r#"{{"id":"a1","name":"Bot {BS}uFFFD"}}"#),
                format!(r#"{{"id":"a2","name":"ok {BS}ud83d{BS}ude00"}}"#),
            ]
        );
        for agent in &agents {
            serde_json::from_str::<serde_json::Value>(agent).expect("every agent parses");
        }
    }
}
