//! Replays the scripts recorded from the TypeScript code by `src/main/rust-bridge/db-agentstate-parity.test.ts`
//! (stream DB-A: agent waits, agent thread records, conversation runtime rows, channel-store writes, mailbox reads)
//! through the `db:*` endpoint layer on fresh temp databases: seed SQL, then calls, then table dumps. Results and dumps
//! must equal what TypeScript produced. Regenerate: `CODEBOT_DB_WRITE_SLICE_FIXTURES=1 node
//! node_modules/vitest/vitest.mjs run src/main/rust-bridge/db-agentstate-parity.test.ts`. `crm.json` and `mailbox.json`
//! come the same way from `db-crm-routing.test.ts` and `db-mailbox-routing.test.ts` (P4-DB).

use codebot_db::endpoints::MainDb;
use rusqlite::types::ValueRef;
use serde_json::{Map, Value, json};

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            x == y || (x - y).abs() <= x.abs().max(y.abs()) * 1e-15
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

fn sql_params(params: &[Value]) -> Vec<rusqlite::types::Value> {
    params
        .iter()
        .map(|p| match p {
            Value::Null => rusqlite::types::Value::Null,
            Value::String(s) => rusqlite::types::Value::Text(s.clone()),
            Value::Number(n) if n.is_i64() => rusqlite::types::Value::Integer(n.as_i64().unwrap()),
            other => panic!("unsupported SQL parameter {other}"),
        })
        .collect()
}

/// ORDER BY of the dumped tables (the TS test orders by the same keys).
fn order_of(table: &str, columns: &[String]) -> String {
    match table {
        "agent_waits" => "wait_id".into(),
        "projection_agents" => "agent_id".into(),
        "projection_threads" => "thread_id".into(),
        "projection_agent_threads" => "thread_id".into(),
        "orchestration_events" => "sequence".into(),
        "orchestration_command_receipts" => "command_id".into(),
        "projection_thread_messages" => "thread_id, message_id".into(),
        "projection_attachments" => "attachment_id".into(),
        "projection_mailbox_messages" => "message_id".into(),
        "projection_deliveries" => "delivery_id".into(),
        "projection_channels" => "channel_id".into(),
        "projection_channel_messages" => "channel_id, message_id".into(),
        "projection_channel_tasks" => "task_id".into(),
        "projection_channel_assignments" => "assignment_id".into(),
        "projection_channel_contexts" => "channel_id, agent_id".into(),
        "projection_channel_summaries" => "channel_id".into(),
        "projection_channel_reads" => "channel_id, member_id".into(),
        _ => columns.join(", "),
    }
}

fn dump(
    db: &codebot_db::store::CodeBotDb,
    tables: &Map<String, Value>,
    filters: Option<&Map<String, Value>>,
) -> Value {
    let mut out = Map::new();
    for (table, expected) in tables {
        let expected = expected.as_array().unwrap();
        let columns: Vec<String> = match expected.first() {
            Some(row) => row.as_object().unwrap().keys().cloned().collect(),
            None => Vec::new(),
        };
        if columns.is_empty() {
            let count: i64 = db
                .connection()
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            out.insert(
                table.clone(),
                if count == 0 {
                    json!([])
                } else {
                    json!(["unexpected rows"])
                },
            );
            continue;
        }
        let select: Vec<String> = columns.clone();
        let filter = filters
            .and_then(|f| f.get(table))
            .and_then(Value::as_str)
            .map(|w| format!(" WHERE {w}"))
            .unwrap_or_default();
        let sql = format!(
            "SELECT {} FROM {table}{filter} ORDER BY {}",
            select.join(", "),
            order_of(table, &columns)
        );
        let mut statement = db.connection().prepare(&sql).unwrap();
        let rows: Vec<Value> = statement
            .query_map([], |row| {
                let mut map = Map::new();
                for (index, name) in columns.iter().enumerate() {
                    let value = match row.get_ref(index)? {
                        ValueRef::Null => Value::Null,
                        ValueRef::Integer(i) => json!(i),
                        ValueRef::Real(f) => json!(f),
                        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                        ValueRef::Blob(_) => json!("<blob>"),
                    };
                    map.insert(name.clone(), value);
                }
                Ok(Value::Object(map))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        out.insert(table.clone(), Value::Array(rows));
    }
    Value::Object(out)
}

fn replay(scenario: &Value) {
    let name = scenario["name"].as_str().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let main = MainDb::new(Some(dir.path().to_path_buf()));
    main.call("db:init", &json!({})).unwrap();
    for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
        let at = format!("{name} step {index}");
        match step["kind"].as_str().unwrap() {
            "sql" => {
                let params = sql_params(step["params"].as_array().unwrap());
                let sql = step["sql"].as_str().unwrap();
                main.with_db(|db| {
                    db.connection()
                        .execute(sql, rusqlite::params_from_iter(params))
                        .unwrap()
                })
                .unwrap();
            }
            "call" => {
                let method = step["method"].as_str().unwrap();
                let actual = match main.call(method, &step["params"]) {
                    Ok(value) => value,
                    Err(error) => {
                        let mut map = Map::new();
                        map.insert(
                            "error".into(),
                            json!(
                                error
                                    .message
                                    .trim_start_matches(codebot_db::routines::INPUT_ERROR)
                            ),
                        );
                        if let Some(reason) = error.reason {
                            map.insert("code".into(), json!(reason));
                        }
                        Value::Object(map)
                    }
                };
                if step["result"] == "<ignore>" {
                    assert!(
                        !actual.get("error").is_some_and(Value::is_string),
                        "{at} {method} failed: {actual}"
                    );
                    continue;
                }
                assert!(
                    same(&actual, &step["result"]),
                    "{at} {method}\n rust: {actual}\n   ts: {}",
                    step["result"]
                );
            }
            "dump" => {
                let tables = step["tables"].as_object().unwrap();
                let filters = step.get("where").and_then(Value::as_object);
                let actual = main.with_db(|db| dump(db, tables, filters)).unwrap();
                assert!(
                    same(&actual, &step["tables"]),
                    "{at} dump\n rust: {actual}\n   ts: {}",
                    step["tables"]
                );
            }
            other => panic!("unknown step {other}"),
        }
    }
}

fn scenarios(file: &str) -> Vec<Value> {
    let path = format!("{}/tests/slices_a/{file}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(path).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn run_in(file: &str, name: &str) {
    let all = scenarios(file);
    replay(all.iter().find(|s| s["name"] == name).expect("scenario"));
}

fn run(name: &str) {
    run_in("fixtures.json", name);
}

#[test]
fn agent_waits_match_typescript() {
    run("agent-waits");
}

#[test]
fn agent_threads_match_typescript() {
    run("agent-threads");
}

/// `crm.json` comes from `src/main/rust-bridge/db-crm-routing.test.ts` (P4-DB): the CRM rows the TS writes made, then
/// every `db:crm.q` statement variant and `db:crm.find` with what the TypeScript statement returned.
#[test]
fn crm_reads_match_typescript() {
    run_in("crm.json", "crm-reads");
}

/// The CRM writes of the same test from an empty CRM: each `db:crm.apply|propose|sourceInsert|sourceDelete|sourceApply`
/// call with the clock and the ids the TypeScript write used, its answer (errors and skip counts included), then every
/// `crm_*` table.
#[test]
fn crm_writes_match_typescript() {
    run_in("crm.json", "crm-writes");
}

/// `mailbox.json`: the seed rows of `db-mailbox-routing.test.ts`, then every `db:mailbox.q` statement with what the
/// TypeScript statement returned.
#[test]
fn mailbox_catalogue_matches_typescript() {
    run_in("mailbox.json", "mailbox-reads");
}
