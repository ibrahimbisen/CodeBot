use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use codebot_team::audit::decode_audit_response;
use codebot_team::capabilities::registry;
use codebot_team::events::{optional_team_event, projects_event};
use codebot_team::wire::route_codec;
use serde_json::{Value, json};

fn repository(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(path)
}

fn read(path: &str) -> String {
    std::fs::read_to_string(repository(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn parsed(path: &str) -> Value {
    serde_json::from_str(&read(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

const RUST_RULES: &str = "crates/team/data/project-sharing-scope.json";

#[test]
fn both_hosts_have_the_same_scope_rules() {
    let contract = std::fs::read(repository("packages/contracts/src/team-protocol/project-sharing-scope.json")).unwrap();
    let rust = std::fs::read(repository(RUST_RULES)).unwrap();
    assert!(contract == rust, "copy packages/contracts/src/team-protocol/project-sharing-scope.json to {RUST_RULES}");
}

#[test]
fn every_rule_has_its_fields_and_names_one_route() {
    let rules = parsed(RUST_RULES);
    let mut seen = BTreeSet::new();
    for route in rules["routes"].as_array().unwrap() {
        let (method, path) = (route["method"].as_str().unwrap(), route["path"].as_str().unwrap());
        assert!(seen.insert((method, path)), "{method} {path} is listed twice");
        let complete = match route["rule"].as_str().unwrap() {
            "agent" | "main" | "create" | "project" => true,
            "task" => route["field"].is_string() && route["in"].is_string(),
            "byId" => route["kind"] == "turn" && route["field"].is_string() && route["in"].is_string(),
            "resolve" => ["attachment", "request", "tab"].contains(&route["kind"].as_str().unwrap_or_default()),
            "list" => route["filter"].is_string(),
            _ => false,
        };
        assert!(complete, "{route}");
    }
}

#[test]
fn every_app_event_has_exactly_one_decision() {
    let source = read("packages/contracts/src/ipc-agent-events.ts");
    let emitted: BTreeSet<&str> = source
        .split("type: \"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    let rules = parsed(RUST_RULES);
    let listed: Vec<&str> = rules["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .chain(["noAgentEvents", "droppedEvents"].iter().flat_map(|list| rules[list].as_array().unwrap()).map(|name| name.as_str().unwrap()))
        .collect();
    let unique: BTreeSet<&str> = listed.iter().copied().collect();
    assert_eq!(listed.len(), unique.len(), "an event type has two decisions");
    assert_eq!(unique, emitted);
}

#[test]
fn the_case_table_is_complete() {
    let table = parsed("scripts/fixtures/project-sharing-cases.json");
    let rows: usize = table["inputs"].as_array().unwrap().iter().map(|input| input[1].as_array().unwrap().len()).product();
    let codes = table["codes"].as_str().unwrap();
    assert_eq!((rows, codes.len()), (25_920, 25_920));
    assert!(codes.chars().all(|code| table["answers"].get(code.to_string()).is_some()));
    assert!(!table["other"].as_array().unwrap().is_empty());
}

#[test]
fn the_capability_routes_and_event_decode() {
    assert!(registry().is_current("project-sharing-v1"));
    for path in ["get", "set", "chats", "leave"].map(|name| format!("/v1/projects/sharing/{name}")) {
        let codec = route_codec(&path).unwrap_or_else(|| panic!("{path} has no codec"));
        let body = json!({ "input": { "projectId": "project-1" } });
        assert_eq!(codec.decode_request(&body).unwrap(), body, "{path}");
        assert!(codec.decode_request(&json!({})).is_err(), "{path}");
    }
    let event = json!({ "type": "project-sharing-changed", "projectId": "project-1" });
    let mut later = event.clone();
    later["names"] = json!(["left out"]);
    assert_eq!(projects_event(&later).unwrap(), Some(event.clone()));
    assert!(projects_event(&json!({ "type": "project-sharing-changed" })).is_err());
    assert_eq!(optional_team_event(&event, false).unwrap(), None);
}

#[test]
fn the_audit_kinds_decode() {
    let name = json!({ "id": "x", "name": "X" });
    let changes = [
        json!({ "kind": "project-shared", "project": name, "member": null, "level": "view", "chats": "picked" }),
        json!({ "kind": "project-share-level", "project": name, "member": name, "from": "view", "to": "manage" }),
        json!({ "kind": "project-share-chats", "project": name, "member": name, "chats": "picked", "added": 2, "removed": 0 }),
        json!({ "kind": "project-unshared", "project": name, "member": null }),
        json!({ "kind": "project-left", "project": name, "member": name }),
        json!({ "kind": "project-trust", "project": name }),
    ];
    let log = |change: &Value| json!({ "entries": [{ "id": "e", "at": "2026-12-17T10:00:00.000Z", "actor": null, "change": change }] });
    for change in &changes {
        assert_eq!(decode_audit_response(200, &log(change)).unwrap(), log(change));
    }
    let mut wrong = changes[2].clone();
    wrong["added"] = json!(-1);
    assert!(decode_audit_response(200, &log(&wrong)).is_err());
    wrong = changes[0].clone();
    wrong["level"] = json!("none");
    assert!(decode_audit_response(200, &log(&wrong)).is_err());
}
