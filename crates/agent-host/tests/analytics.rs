//! RT-WIRE3-B: the usage report against the Electron app. `tools/record-analytics.ts` ran the TypeScript
//! `readUsageReport` (`host:get-analytics`) and `AgentUsage.read` (`agent:get-analytics`) on a real database with the
//! rows of each scenario; this replays the same rows on the Rust database and compares each result or error message.
use codebot_agent_host::analytics::{read_agent_report, read_usage_report};
use codebot_db::store::CodeBotDb;
use serde_json::Value;
use std::path::PathBuf;

/// Numbers compare as numbers (`1` and `1.0` are the same JavaScript number).
fn normalized(value: &Value) -> Value {
    match value {
        Value::Number(number) => number.as_f64().map_or(Value::Null, |float| serde_json::json!(float)),
        Value::Array(items) => Value::Array(items.iter().map(normalized).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(key, item)| (key.clone(), normalized(item))).collect()),
        other => other.clone(),
    }
}

#[test]
fn a_report_of_some_agents_counts_only_them() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/analytics.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json");
    let scenario = fixture["scenarios"].as_array().expect("scenarios").iter().find(|scenario| scenario["name"] == "mixed").expect("mixed");
    let folder = tempfile::tempdir().expect("temp folder");
    let db = CodeBotDb::open(&folder.path().join("user-data")).expect("database");
    for statement in scenario["rows"].as_array().expect("rows") {
        db.connection().execute_batch(statement.as_str().expect("sql")).expect("row");
    }
    let mut input = scenario["calls"][0]["input"].clone();
    let whole = read_usage_report(&db, &input).expect("the whole report");
    let row = whole["agents"][0].clone();
    let agent = row["agentId"].as_str().expect("an agent").to_string();
    input["agentIds"] = serde_json::json!([agent]);
    let part = read_usage_report(&db, &input).expect("the report of one agent");
    input.as_object_mut().expect("an object").remove("agentIds");
    input["agentId"] = serde_json::json!(agent);
    let one = read_usage_report(&db, &input).expect("the filtered report");
    for key in ["totals", "daily", "models", "agents", "providerDaily", "skills"] {
        assert_eq!(part[key], one[key], "{key}");
    }
    assert!(!part.contains_key("agentIds"));
    input.as_object_mut().expect("an object").remove("agentId");
    input["agentIds"] = serde_json::json!([]);
    let none = read_usage_report(&db, &input).expect("an empty report");
    assert_eq!(none["totals"]["processedTokens"], 0);
    assert_eq!(none["models"], serde_json::json!([]));
}

#[test]
fn the_usage_report_is_the_typescript_report() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/analytics.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json");
    let mut differences = Vec::new();
    let mut calls = 0;
    for scenario in fixture["scenarios"].as_array().expect("scenarios") {
        let name = scenario["name"].as_str().unwrap_or_default();
        let folder = tempfile::tempdir().expect("temp folder");
        let db = CodeBotDb::open(&folder.path().join("user-data")).expect("database");
        for statement in scenario["rows"].as_array().expect("rows") {
            db.connection().execute_batch(statement.as_str().expect("sql")).expect("row");
        }
        for (index, call) in scenario["calls"].as_array().expect("calls").iter().enumerate() {
            calls += 1;
            let read = match call["kind"].as_str() {
                Some("host") => read_usage_report(&db, &call["input"]),
                _ => read_agent_report(&db, &call["input"]),
            };
            let actual = match read {
                Ok(mut report) => {
                    if report.contains_key("collectionStartedAt") {
                        report.insert("collectionStartedAt".into(), Value::String("<started>".into()));
                    }
                    serde_json::json!({ "result": Value::Object(report) })
                }
                Err(error) => serde_json::json!({ "error": error.message }),
            };
            let expected = match call.get("error") {
                Some(error) => serde_json::json!({ "error": error }),
                None => serde_json::json!({ "result": call["result"] }),
            };
            if normalized(&actual) != normalized(&expected) {
                differences.push(format!(
                    "{name} #{index} {}\n  expected {}\n  actual   {}",
                    call["input"], expected, actual
                ));
            }
        }
    }
    assert!(calls > 30, "the fixture has its calls");
    assert!(differences.is_empty(), "{} of {calls} calls differ:\n{}", differences.len(), differences.join("\n"));
}
