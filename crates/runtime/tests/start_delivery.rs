//! Replays `tests/fixtures/start-delivery.json`: the real TypeScript `DrainScheduler` running a lane with a queued
//! delivery (`#drainLane` -> `startDelivery`, start errors, busy-session retries, unconfirmed starts, `#settleUnstarted`),
//! recorded by `tools/record-start-delivery.ts`. Each operation must make the same calls (name, arguments, order) given the
//! recorded answers, and leave the same conversation snapshots.
use codebot_runtime::drain_scheduler::DrainScheduler;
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

fn public(thread: &str) -> String {
    match thread {
        "ext-a1" => "pub-a1".into(),
        "ext-a2" => "pub-a2".into(),
        other => other.into(),
    }
}

impl Replay<'_> {
    fn resolve(&self, value: &Value) -> Value {
        match value {
            Value::Object(map) if map.len() == 1 && map.contains_key("$snap") => self.blobs[map["$snap"].as_u64().unwrap() as usize].clone(),
            Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), self.resolve(v))).collect::<Map<_, _>>()),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.resolve(v)).collect()),
            other => other.clone(),
        }
    }
}

impl TurnPorts for Replay<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        // Ports that only the Rust runtime has: the TS code reads the project template and file map directly.
        if let Some(answer) = rust_only_port(name) {
            return Ok(answer);
        }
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
        if let Some(error) = want.get("e").and_then(Value::as_str) {
            return Err(PortError(error.to_string()));
        }
        let answer = self.resolve(want.get("r").unwrap_or(&Value::Null));
        if name == "conversation.ensureSnapshot" {
            let key = format!("{}|{}", args[0].as_str().unwrap(), public(args[1].as_str().unwrap()));
            let cached = self.snapshots.entry(key).or_insert_with(|| answer.clone());
            assert_eq!(cached, &answer, "{}: ensureSnapshot answers a different snapshot than the one the start keeps", self.label);
            return Ok(cached.clone());
        }
        Ok(answer)
    }

    fn put_snapshot(&mut self, agent_id: &str, thread_id: &str, snapshot: &Value) {
        self.snapshots.insert(format!("{agent_id}|{}", public(thread_id)), snapshot.clone());
    }
}

fn ok(label: &str, outcome: Result<(), TurnError>) {
    if let Err(error) = outcome {
        panic!("{label}: {error:?}");
    }
}

/// `scaffold.*` of the Rust agent-host: TS calls `project-scaffold.ts` in-process, so the recorded calls have no such step.
fn rust_only_port(name: &str) -> Option<Value> {
    match name {
        "scaffold.workingFolderParams" => Some(Value::Object(Default::default())),
        "scaffold.refreshAgentFileMap" => Some(Value::Null),
        "workspace.cliReadsWorkspace" => Some(Value::Bool(true)),
        _ => None,
    }
}

#[test]
fn delivery_starts_match_the_typescript_scheduler() {
    let path = format!("{}/tests/fixtures/start-delivery.json", env!("CARGO_MANIFEST_DIR"));
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let blobs = all["blobs"].as_array().unwrap().clone();
    let only = std::env::var("START_DELIVERY_ONLY").ok();
    let (mut scenarios, mut calls) = (0, 0);
    for scenario in all["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        assert!(scenario["error"].is_null(), "{name}: the recorder failed: {}", scenario["error"]);
        scenarios += 1;
        let mut replay = Replay { blobs: &blobs, expected: &[], at: 0, label: String::new(), snapshots: HashMap::new() };
        for (key, snap) in scenario["setup"]["snapshots"].as_object().unwrap() {
            let snap = replay.resolve(snap);
            replay.snapshots.insert(key.clone(), snap);
        }
        let mut scheduler = DrainScheduler::new();
        for (index, op) in scenario["ops"].as_array().unwrap().iter().enumerate() {
            replay.expected = op["calls"].as_array().unwrap();
            replay.at = 0;
            let kind = op["op"]["op"].as_str().unwrap();
            replay.label = format!("{name} op {index} {kind}");
            let label = replay.label.clone();
            scheduler.set_now(op["now"].as_i64().unwrap());
            let agent = op["op"]["agent"].as_str().unwrap_or("");
            match kind {
                "drainAgent" => ok(&label, scheduler.drain_agent(&mut replay, agent)),
                "scheduleDrain" => ok(&label, scheduler.schedule_drain(&mut replay, agent, true)),
                "settleUnconfirmedStart" => ok(&label, scheduler.settle_unconfirmed_start(&mut replay, op["op"]["delivery"].as_str().unwrap())),
                "fire" => ok(&label, scheduler.fire_timer(&mut replay, &op["op"]["handle"])),
                "providerResumed" => ok(&label, scheduler.provider_resumed(&mut replay, op["op"]["provider"].as_str().unwrap())),
                other => panic!("{label}: unknown op {other}"),
            }
            ok(&label, scheduler.run_scheduled(&mut replay));
            let next = replay.expected.get(replay.at).cloned().unwrap_or(Value::Null);
            assert_eq!(replay.at, replay.expected.len(), "{label}: fewer calls than the TS scheduler made; next: {next}");
            calls += replay.at;
        }
        for (key, snap) in scenario["final"].as_object().unwrap() {
            let want = replay.resolve(snap);
            let got = replay.snapshots.get(key).unwrap_or_else(|| panic!("{name}: no final snapshot {key}"));
            assert_eq!(got, &want, "{name}: final snapshot {key}");
        }
    }
    if only.is_none() {
        assert!(scenarios >= 40, "only {scenarios} scenarios replayed");
        assert!(calls > 4000, "only {calls} calls replayed");
    }
    assert!(json!(calls).is_number());
}
