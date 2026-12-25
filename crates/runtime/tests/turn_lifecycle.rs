//! Replays `tests/fixtures/whole-turn.json`: the real TypeScript `TurnLifecycle` with logging fakes of its dependencies
//! (`tools/record-whole-turn.ts`, scenarios in `tools/whole-turn-scenarios.ts`). For every provider event, timer and API
//! call the Rust loop must make the same calls (name, arguments, order), given the recorded answers, and leave the same
//! probes and conversation snapshots behind.
//!
//! The finish check: the recorder logs the moment the check answered as a `$checkResolved` entry between the 250 ms abort
//! polls of the TypeScript loop. After each event the replay plays the host: a `planContinuation.waitsForCheck` entry
//! while a check waits is a [`TurnLifecycle::poll_finish_check`], a `$checkResolved` entry is a
//! [`TurnLifecycle::finish_check_done`].
use codebot_runtime::agent_client::Notification;
use codebot_runtime::turn_lifecycle::{PortError, PortResult, SourceInfo, TurnError, TurnLifecycle, TurnPorts};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

struct Replay<'a> {
    blobs: &'a [Value],
    expected: &'a [Value],
    at: usize,
    label: String,
    snapshots: HashMap<(String, String), Value>,
    external: String,
    public: String,
}

impl Replay<'_> {
    /// The conversation port takes the provider (external) or the public thread id for one thread.
    fn key(&self, agent: &str, thread: &str) -> (String, String) {
        (agent.to_string(), if thread == self.external { self.public.clone() } else { thread.to_string() })
    }

    /// `{"$snap": n}` becomes the recorded snapshot, at any depth.
    fn resolve(&self, value: &Value) -> Value {
        match value {
            Value::Object(map) if map.len() == 1 && map.contains_key("$snap") => self.blobs[map["$snap"].as_u64().expect("blob index") as usize].clone(),
            Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), self.resolve(v))).collect::<Map<_, _>>()),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.resolve(v)).collect()),
            other => other.clone(),
        }
    }

    fn peek(&self) -> Option<&Value> {
        self.expected.get(self.at)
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
        if let Some(message) = want.get("e").and_then(Value::as_str) {
            return Err(PortError(message.to_string()));
        }
        if name == "conversation.ensureSnapshot" {
            let agent = args[0].as_str().unwrap();
            let thread = args[1].as_str().unwrap_or("");
            let key = self.key(agent, thread);
            let snapshot = self.snapshots.entry(key.clone()).or_insert_with(|| json!({ "agentId": key.0, "threadId": key.1, "activeTurnId": null, "revision": 0, "messages": [] }));
            return Ok(snapshot.clone());
        }
        if name == "conversation.setSnapshot" {
            let snapshot = args[1].clone();
            let key = self.key(args[0].as_str().unwrap(), snapshot["threadId"].as_str().unwrap());
            self.snapshots.insert(key, snapshot);
        }
        Ok(self.resolve(want.get("r").unwrap_or(&Value::Null)))
    }

    fn put_snapshot(&mut self, agent_id: &str, thread_id: &str, snapshot: &Value) {
        let key = self.key(agent_id, thread_id);
        self.snapshots.insert(key, snapshot.clone());
    }

    fn current_snapshot(&mut self, agent_id: &str, thread_id: &str) -> Option<Value> {
        let key = self.key(agent_id, thread_id);
        self.snapshots.get(&key).cloned()
    }
}

fn sources_of(setup: &Value) -> HashMap<String, SourceInfo> {
    setup["clients"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, c)| {
            let source = SourceInfo {
                id: id.clone(),
                provider: c["provider"].as_str().unwrap().to_string(),
                context_compaction: c["contextCompaction"].as_str().map(str::to_string),
                compacts_on_demand: c["compactsOnDemand"] == json!(true),
                compacts_itself: c["compactsItself"] == json!(true),
                model_address_variable: c["modelAddressVariable"].as_str().map(str::to_string),
                has_context_window: c["hasContextWindow"] == json!(true),
                wakes_after_background_work: c["wakesAfterBackgroundWork"] == json!(true),
                wakes_after_lost_work: c["wakesAfterLostWork"] == json!(true),
            };
            (id.clone(), source)
        })
        .collect()
}

fn ok<T>(label: &str, outcome: Result<T, TurnError>) -> T {
    match outcome {
        Ok(value) => value,
        Err(TurnError::Unsupported(why)) => panic!("{label}: unsupported: {why}"),
        Err(TurnError::Port(why)) => panic!("{label}: port error: {why}"),
    }
}

/// Plays the host of the finish check until the next expected call is not one of its moments.
fn drain_finish_checks(lifecycle: &mut TurnLifecycle, replay: &mut Replay, now: i64) {
    loop {
        let pending = lifecycle.pending_finish_checks();
        let Some(turn) = pending.first().cloned() else { break };
        let Some(next) = replay.peek().cloned() else { break };
        let label = replay.label.clone();
        match next["k"].as_str().unwrap() {
            "$checkResolved" => {
                replay.at += 1;
                let result = next.get("r").cloned().filter(|r| !r.is_null());
                ok(&label, lifecycle.finish_check_done(replay, &turn, result, now));
            }
            "planContinuation.waitsForCheck" => ok(&label, lifecycle.poll_finish_check(replay, &turn, now)),
            _ => break,
        }
    }
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[test]
fn whole_turns_match_the_typescript_loop() {
    let path = format!("{}/tests/fixtures/whole-turn.json", env!("CARGO_MANIFEST_DIR"));
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let blobs = all["blobs"].as_array().unwrap().clone();
    let only = std::env::var("WHOLE_TURN_ONLY").ok();
    let mut calls_checked = 0;
    let mut scenarios_run = 0;
    for scenario in all["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        assert!(scenario["error"].is_null(), "{name}: the recorder failed: {}", scenario["error"]);
        scenarios_run += 1;
        let cfg = &scenario["setup"]["cfg"];
        let agent = cfg["agentId"].as_str().unwrap().to_string();
        let public = cfg["pub"].as_str().unwrap().to_string();
        let mut lifecycle = TurnLifecycle::new("/home/tester", cfg["hasCheckFinish"] == json!(true), cfg["hasStepDetail"] == json!(true));
        let sources = sources_of(&scenario["setup"]);
        let mut replay = Replay { blobs: &blobs, expected: &[], at: 0, label: String::new(), snapshots: HashMap::new(), external: cfg["external"].as_str().unwrap().to_string(), public: public.clone() };
        let initial = replay.resolve(&scenario["setup"]["snapshot"]);
        replay.snapshots.insert((agent.clone(), public.clone()), initial);
        let mut first_turn: Option<String> = None;
        for (index, event) in scenario["events"].as_array().unwrap().iter().enumerate() {
            let now = event["now"].as_i64().unwrap();
            replay.expected = event["calls"].as_array().unwrap();
            replay.at = 0;
            let args = &event["args"];
            let s = |v: &Value| v.as_str().unwrap().to_string();
            if let Some(n) = event.get("n") {
                let method = n["method"].as_str().unwrap().to_string();
                replay.label = format!("{name} event {index} {method}");
                let source = &sources[event["source"].as_str().unwrap()];
                let outcome = lifecycle.handle_notification(&mut replay, &Notification { method, params: n["params"].clone() }, source, now);
                ok(&replay.label.clone(), outcome);
                let turn = n["params"]["turn"]["id"].as_str().unwrap_or("").to_string();
                if first_turn.is_none() && !turn.is_empty() {
                    first_turn = Some(turn);
                }
            } else if let Some(handle) = event.get("fire") {
                replay.label = format!("{name} event {index} fire {handle}");
                let outcome = lifecycle.fire_timer(&mut replay, handle, now);
                ok(&replay.label.clone(), outcome);
            } else {
                let api = event["api"].as_str().unwrap();
                replay.label = format!("{name} event {index} {api}");
                let label = replay.label.clone();
                match api {
                    "interruptTurnsOf" => ok(&label, lifecycle.interrupt_turns_of(&mut replay, &s(&args[0]), args[1] == json!(true), now)),
                    "settleOrphanedTurn" => ok(&label, lifecycle.settle_orphaned_turn(&mut replay, &s(&args[0]), args[1].as_str(), &s(&args[2]), &s(&args[3]), now)),
                    "trackItem" => lifecycle.track_item(&s(&args[0]), &s(&args[1])),
                    "forgetAgent" => ok(&label, lifecycle.forget_agent(&mut replay, &s(&args[0]))),
                    "requestNoUpdate" => {
                        let got = ok(&label, lifecycle.request_no_update(&mut replay, &s(&args[0]), &s(&args[1]), &s(&args[2]), args[3] == json!(true), now));
                        assert_eq!(json!(got), event["result"], "{label}: answer");
                    }
                    "reportRoutineFailure" => {
                        let got = ok(&label, lifecycle.report_routine_failure(&mut replay, &s(&args[0]), &s(&args[1]), &s(&args[2]), args[3] == json!(true)));
                        assert_eq!(json!(got), event["result"], "{label}: answer");
                    }
                    other => panic!("{label}: unknown api {other}"),
                }
            }
            drain_finish_checks(&mut lifecycle, &mut replay, now);
            assert_eq!(replay.at, replay.expected.len(), "{}: fewer calls than the TS loop made; next: {}", replay.label, replay.peek().map_or(Value::Null, Clone::clone));
            calls_checked += replay.at;
            let probe = &event["probe"];
            let turn_id = probe["turn"].as_str().unwrap_or("");
            assert_eq!(json!(lifecycle.turn_started_at(turn_id)), probe["startedAt"], "{}: startedAt", replay.label);
            assert_eq!(json!(lifecycle.has_ended(turn_id)), probe["ended"], "{}: ended", replay.label);
            assert_eq!(json!(lifecycle.is_completing(turn_id)), probe["completing"], "{}: completing", replay.label);
            let failed: Vec<Value> = lifecycle.failed_turns().into_iter().map(|(a, t)| json!([a, t])).collect();
            assert_eq!(Value::Array(failed), probe["failed"], "{}: failedTurns", replay.label);
            assert_eq!(json!(lifecycle.last_event_at(&agent)), probe["lastEventAt"], "{}: lastEventAt", replay.label);
        }
        assert!(lifecycle.pending_finish_checks().is_empty(), "{name}: a finish check still waits");
        for (key, snap) in scenario["final"].as_object().unwrap() {
            let (a, t) = key.split_once('|').unwrap();
            let want = replay.resolve(snap);
            let got = replay.snapshots.get(&(a.to_string(), t.to_string())).unwrap_or_else(|| panic!("{name}: no final snapshot {key}"));
            assert_eq!(got, &want, "{name}: final snapshot {key}");
        }
        let timing = lifecycle.take_turn_timing(first_turn.as_deref().unwrap_or("t1"));
        let got = timing.map_or(Value::Null, |t| json!({ "queueWaitMs": t.queue_wait_ms, "startMs": t.start_ms, "providerStartMs": t.provider_start_ms, "firstOutputMs": t.first_output_ms }));
        assert_eq!(got, scenario["timing"], "{name}: turn timing");
    }
    if only.is_none() {
        assert!(scenarios_run >= 60, "only {scenarios_run} scenarios replayed");
        assert!(calls_checked > 5000, "only {calls_checked} calls replayed");
    }
}

#[test]
fn port_errors_are_values() {
    assert_eq!(PortError("x".into()).0, "x");
}
