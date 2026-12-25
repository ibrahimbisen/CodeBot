//! Replays the scripts recorded from the TypeScript code (`src/main/rust-bridge/db-slices-parity.test.ts`) through the
//! `db:*` endpoint layer on fresh temp databases: seed SQL, then calls, then table dumps. Results and dumps must equal
//! what TypeScript produced. Regenerate: `CODEBOT_DB_WRITE_SLICE_FIXTURES=1 node node_modules/vitest/vitest.mjs run
//! src/main/rust-bridge/db-slices-parity.test.ts`.

use codebot_db::endpoints::MainDb;
use rusqlite::types::ValueRef;
use serde_json::{Map, Value, json};

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            // serde_json parses decimals without exact round-tripping, so allow one unit of the last place.
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            x == y || (x - y).abs() <= x.abs().max(y.abs()) * 1e-15
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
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

fn dump(db: &codebot_db::store::CodeBotDb, tables: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for (table, _) in tables {
        // The fixture holds the TS query results; the same query text lives in the TS test, so the Rust side
        // selects the columns that appear in the first recorded row (or all columns when the table is empty).
        let expected = tables[table].as_array().unwrap();
        let columns: Vec<String> = match expected.first() {
            Some(_) if table.starts_with("memories:") => {
                ["text", "origin", "site", "inclusion", "user_controlled", "revision"].iter().map(|c| c.to_string()).collect()
            }
            Some(row) => row.as_object().unwrap().keys().cloned().collect(),
            None => Vec::new(),
        };
        if columns.is_empty() {
            let count: i64 = db.connection().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap();
            out.insert(table.clone(), if count == 0 { json!([]) } else { json!(["unexpected rows"]) });
            continue;
        }
        let order: String = match table.as_str() {
            "projection_agents" => "agent_id".into(),
            "projection_threads" => "thread_id".into(),
            "orchestration_events" => "sequence".into(),
            "orchestration_command_receipts" => "command_id".into(),
            "agent_usage_activity" => "agent_id, activity_id".into(),
            "agent_usage_skill_loads" => "agent_id, load_id".into(),
            "projection_thread_summaries" => "summary_id".into(),
            "projection_thread_messages" | "projection_pinned_thread_messages" | "projection_deleted_thread_messages" => {
                "thread_id, message_id".into()
            }
            "projection_thread_reads" => "thread_id, member_id".into(),
            "projection_thread_read_baselines" => "thread_id".into(),
            "projection_thread_activities" => "activity_id".into(),
            "projection_provider_sessions" => "id".into(),
            "thread_event_compaction" => "thread_id".into(),
            "projection_mailbox_messages" => "message_id".into(),
            "projection_deliveries" => "delivery_id".into(),
            "projection_reactions" => "agent_id, message_id, actor_kind, actor_agent_id".into(),
            "projection_queue_state" => "agent_id".into(),
            "file_deletion_outbox" => "id".into(),
            "provider_history_imports" => "session_id".into(),
            "provider_history_turns" => "session_id, turn_id".into(),
            "provider_history_staging" => "session_id, turn_id, item_key".into(),
            "projection_turns" => "turn_id".into(),
            "projection_attachments" => "attachment_id".into(),
            "projection_agent_memories" | "agent_memory_selections" => "memory_id".into(),
            "projection_agent_routines" | "projection_routine_webhooks" | "projection_channel_routines"
            | "projection_channel_routine_webhooks" => "routine_id".into(),
            "projection_routine_triggers" | "projection_channel_routine_triggers" => "trigger_id".into(),
            "projection_routine_runs" | "projection_channel_routine_runs" => "run_id".into(),
            "workflows" => "workflow_id".into(),
            "workflow_runs" => "run_id".into(),
            "workflow_steps" => "step_id".into(),
            "workflow_webhook_receipts" => "receipt_id".into(),
            "workflow_github_deliveries" => "workflow_id, node_id, delivery_id".into(),
            "workflow_github_runs" => "run_id".into(),
            "workflow_github_actions" => "action_key".into(),
            "workflow_nodes" => "workflow_id, node_id".into(),
            "workflow_edges" => "workflow_id, edge_id".into(),
            "workflow_triggers" | "workflow_trigger_webhooks" => "workflow_id, node_id".into(),
            "workflow_versions" => "version_id".into(),
            "projection_mcp_servers" => "mcp_server_id".into(),
            "projection_channels" => "channel_id".into(),
            "projection_channel_memories" => "memory_id".into(),
            "projection_channel_contexts" => "channel_id, agent_id".into(),
            "projection_channel_messages" => "channel_id, message_id".into(),
            "projection_webhook_route_revocations" => "route_id".into(),
            "projection_webhook_receipts" => "receipt_id".into(),
            "agent_usage_records" => "agent_id, record_id".into(),
            t if t.starts_with("memories:") => "text".into(),
            _ => columns.join(", "),
        };
        let sql = match table.strip_prefix("memories:") {
            Some(agent) => format!(
                "SELECT m.text, m.origin, m.site, s.inclusion, s.user_controlled, s.revision FROM projection_agent_memories m JOIN agent_memory_selections s USING(memory_id) WHERE m.agent_id = '{agent}' ORDER BY {order}"
            ),
            None => {
                // Roster events take the wall clock in both implementations; only thread events carry a given time.
                let select: Vec<String> = columns
                    .iter()
                    .map(|c| {
                        if table == "orchestration_events" && c == "occurred_at" {
                            "CASE WHEN aggregate_type = 'thread' THEN occurred_at END AS occurred_at".to_string()
                        } else {
                            c.clone()
                        }
                    })
                    .collect();
                format!("SELECT {} FROM {table} ORDER BY {order}", select.join(", "))
            }
        };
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
                main.with_db(|db| db.connection().execute(sql, rusqlite::params_from_iter(params)).unwrap()).unwrap();
            }
            "call" => {
                let method = step["method"].as_str().unwrap();
                let actual = match main.call(method, &step["params"]) {
                    Ok(value) => value,
                    Err(error) => {
                        let mut map = Map::new();
                        map.insert("error".into(), json!(error.message.trim_start_matches(codebot_db::routines::INPUT_ERROR)));
                        if let Some(reason) = error.reason {
                            map.insert("code".into(), json!(reason));
                        }
                        Value::Object(map)
                    }
                };
                if step["result"] == "<ignore>" {
                    assert!(!actual.get("error").is_some_and(Value::is_string), "{at} {method} failed: {actual}");
                    continue;
                }
                // A message that is not valid is left out of the answer. The recorded code refused the whole read.
                let refused = step["result"]["error"] == "Invalid conversation message.";
                let expected = if refused { &json!([]) } else { &step["result"] };
                assert!(same(&actual, expected), "{at} {method}\n rust: {actual}\n   ts: {expected}");
            }
            "dump" => {
                let tables = step["tables"].as_object().unwrap();
                let actual = main.with_db(|db| dump(db, tables)).unwrap();
                assert!(same(&actual, &step["tables"]), "{at} dump\n rust: {actual}\n   ts: {}", step["tables"]);
            }
            other => panic!("unknown step {other}"),
        }
    }
}

fn scenarios() -> Vec<Value> {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/slices/fixtures.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn run(name: &str) {
    let all = scenarios();
    replay(all.iter().find(|s| s["name"] == name).expect("scenario"));
}

#[test]
fn thread_messages_match_typescript() {
    run("thread-messages");
}

#[test]
fn thread_sessions_storage_and_history_match_typescript() {
    run("thread-misc");
}

#[test]
fn conversation_writer_matches_typescript() {
    run("writer");
}

#[test]
fn conversation_queries_match_typescript() {
    run("queries");
}

#[test]
fn mailbox_projection_matches_typescript() {
    run("mailbox");
}

#[test]
fn provider_history_matches_typescript() {
    run("provider-history");
}

#[test]
fn hosted_site_events_match_typescript() {
    run("hosted-site");
}

#[test]
fn routine_storage_matches_typescript() {
    run("routines");
}

#[test]
fn routine_webhooks_match_typescript() {
    run("routine-webhooks");
}

#[test]
fn routine_startup_and_import_match_typescript() {
    run("routine-startup");
}

#[test]
fn routine_extras_and_channel_delete_match_typescript() {
    run("routine-extras");
}

#[test]
fn mcp_servers_match_typescript() {
    run("mcp");
}

#[test]
fn workflow_store_matches_typescript() {
    run("workflows");
}

#[test]
fn workflow_runs_match_typescript() {
    run("workflow-runs");
}

#[test]
fn workflow_github_and_composite_start_match_typescript() {
    run("workflow-github");
}

#[test]
fn channel_read_cursors_match_typescript() {
    run("channel-reads");
}

#[test]
fn team_chat_matches_typescript() {
    run("team-chat");
}

#[test]
fn channel_rows_match_typescript() {
    run("channel-rows");
}

#[test]
fn read_side_validators_match_typescript() {
    run("validators");
}

#[test]
fn memory_search_and_paging_match_typescript() {
    run("memory");
}

#[test]
fn roster_matches_typescript() {
    run("roster");
}

#[test]
fn memory_selection_and_remember_commits_match_typescript() {
    run("memory-writes");
}

#[test]
fn thread_summaries_match_typescript() {
    run("threads");
}

#[test]
fn usage_matches_typescript() {
    run("usage");
}
