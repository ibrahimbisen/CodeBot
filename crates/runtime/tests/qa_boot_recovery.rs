//! QA-RT: replays `tests/fixtures/qa-boot-recovery.json`, recorded from the REAL TypeScript `BootRecovery` by
//! `tests/qa_record_boot_recovery.ts` (RT-C's harness with QA scenarios: restart twice, reconcile twice, two agents of
//! two providers, unicode, whitespace and huge cut answers, failed and unreadable history reads, an open turn in the
//! history, two deliveries in one turn, an agent whose provider died). The replay rules are those of
//! `tests/boot_recovery.rs`; each scenario is replayed on its own and all differences are listed.
use codebot_runtime::boot_recovery::BootRecovery;
use codebot_runtime::turn_lifecycle::{PortError, PortResult, TurnError, TurnPorts};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

struct Replay<'a> {
    blobs: &'a [Value],
    expected: &'a [Value],
    at: usize,
    label: String,
    snapshots: HashMap<String, Value>,
}

impl Replay<'_> {
    fn resolve(&self, value: &Value) -> Value {
        match value {
            Value::Object(map) if map.len() == 1 && map.contains_key("$snap") => self.blobs[map["$snap"].as_u64().expect("blob index") as usize].clone(),
            Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), self.resolve(v))).collect::<Map<_, _>>()),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.resolve(v)).collect()),
            other => other.clone(),
        }
    }
}

impl TurnPorts for Replay<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        let Some(want) = self.expected.get(self.at) else {
            panic!("{}: extra call #{}: {name} {}", self.label, self.at, Value::Array(args.to_vec()));
        };
        let want_name = want["k"].as_str().unwrap();
        let want_args = self.resolve(&want["a"]);
        let got_args = Value::Array(args.to_vec());
        if want_name != name || want_args != got_args {
            panic!("{}: call #{} differs\n  want {want_name} {want_args}\n  got  {name} {got_args}", self.label, self.at);
        }
        self.at += 1;
        match name {
            "conversation.ensureSnapshot" => {
                let key = format!("{}|{}", args[0].as_str().unwrap(), args[1].as_str().unwrap());
                let snapshot = self.snapshots.entry(key).or_insert_with(|| json!({ "agentId": args[0], "threadId": args[1], "activeTurnId": null, "revision": 0, "messages": [] }));
                return Ok(snapshot.clone());
            }
            "conversation.setSnapshot" => {
                let snapshot = args[1].clone();
                let key = format!("{}|{}", args[0].as_str().unwrap(), snapshot["threadId"].as_str().unwrap());
                self.snapshots.insert(key, snapshot);
            }
            _ => {}
        }
        if let Some(error) = want.get("e").and_then(Value::as_str) {
            return Err(PortError(error.to_string()));
        }
        Ok(want.get("r").cloned().unwrap_or(Value::Null))
    }

    fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
}

/// Scenarios whose replay differs from the TypeScript code (QA bug number, scenario).
const KNOWN_BUGS: &[(u32, &str)] = &[];

fn replay_scenario(all: &Value, name: &str) {
    let blobs = all["blobs"].as_array().unwrap().clone();
    let scenario = all["scenarios"].as_array().unwrap().iter().find(|s| s["name"] == json!(name)).unwrap();
    assert!(scenario["error"].is_null(), "{name}: the recorder failed: {}", scenario["error"]);
    let mut recovery = BootRecovery::new();
    let mut replay = Replay { blobs: &blobs, expected: &[], at: 0, label: String::new(), snapshots: HashMap::new() };
    for (key, snapshot) in scenario["setup"]["snapshots"].as_object().unwrap() {
        let resolved = replay.resolve(snapshot);
        replay.snapshots.insert(key.clone(), resolved);
    }
    for (index, op) in scenario["ops"].as_array().unwrap().iter().enumerate() {
        let kind = op["op"]["op"].as_str().unwrap();
        replay.expected = op["calls"].as_array().unwrap();
        replay.at = 0;
        replay.label = format!("{name} op {index} {kind}");
        let now = op["now"].as_i64().unwrap();
        let outcome = match kind {
            "recover" => recovery.recover_persisted_turns(&mut replay, now).map(|()| Value::Null),
            "orphan" => {
                let own = op["op"]["own"].as_bool().unwrap();
                recovery.orphan_deliveries_of(&mut replay, op["op"]["provider"].as_str().unwrap(), &|_| own).map(|()| Value::Null)
            }
            "orphanAgent" => recovery.orphan_deliveries_of_agent(&mut replay, op["op"]["agent"].as_str().unwrap()).map(|()| Value::Null),
            "reconcile" => recovery.reconcile_unresolved_deliveries(&mut replay, op["op"]["own"].as_str(), now).map(|()| Value::Null),
            "hasOwn" => recovery.has_orphaned_own_chat_delivery(&mut replay, op["op"]["agent"].as_str().unwrap()).map(|found| json!(found)),
            other => panic!("unknown op {other}"),
        };
        match outcome {
            Ok(result) => assert_eq!(result, op["result"], "{}: result", replay.label),
            Err(TurnError::Unsupported(why)) => panic!("{}: unsupported: {why}", replay.label),
            Err(TurnError::Port(why)) => panic!("{}: port error: {why}", replay.label),
        }
        assert_eq!(replay.at, replay.expected.len(), "{}: fewer calls than the TS code made; next: {}", replay.label, replay.expected.get(replay.at).cloned().unwrap_or(Value::Null));
    }
    for (key, want) in scenario["final"].as_object().unwrap() {
        let want = replay.resolve(want);
        assert!(replay.snapshots.get(key) == Some(&want), "{name}: final snapshot {key} differs");
    }
}

fn fixture() -> Value {
    let path = format!("{}/tests/fixtures/qa-boot-recovery.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn qa_boot_recovery_matches_the_typescript_code() {
    let all = fixture();
    let names: Vec<String> = all["scenarios"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap().to_string()).collect();
    assert!(names.len() >= 15, "only {} QA scenarios", names.len());
    let mut failures = Vec::new();
    for name in &names {
        if KNOWN_BUGS.iter().any(|(_, bug)| bug == name) {
            continue;
        }
        if let Err(panic) = std::panic::catch_unwind(|| replay_scenario(&all, name)) {
            let text = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            failures.push(format!("{name}: {}", text.chars().take(1500).collect::<String>()));
        }
    }
    assert!(failures.is_empty(), "{} scenario(s) differ:\n{}", failures.len(), failures.join("\n\n"));
}
