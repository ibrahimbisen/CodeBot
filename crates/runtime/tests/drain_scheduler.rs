//! Replays `tests/fixtures/drain-scheduler.json`: the real TypeScript `DrainScheduler` with logging fakes of its dependencies
//! (`tools/record-drain-scheduler.ts`). After each operation the recorder lets the microtasks run; here
//! `run_scheduled` does the same. The Rust port must make the same calls (name, arguments, order) given the recorded answers.
use codebot_runtime::drain_scheduler::{DrainScheduler, SettingsHold};
use codebot_runtime::turn_lifecycle::{PortResult, TurnPorts};
use serde_json::{Value, json};
use std::collections::HashMap;

struct Replay<'a> {
    expected: &'a [Value],
    at: usize,
    label: String,
}

impl TurnPorts for Replay<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        // Ports that only the Rust runtime has: the TS code reads the project template and file map directly.
        if let Some(answer) = rust_only_port(name) {
            return Ok(answer);
        }
        let Some(want) = self.expected.get(self.at) else { panic!("{}: extra call #{}: {name} {}", self.label, self.at, Value::Array(args.to_vec())) };
        let got_args = Value::Array(args.to_vec());
        if want["k"] != name || want["a"] != got_args {
            let around: Vec<String> = self.expected.iter().skip(self.at.saturating_sub(2)).take(5).map(|c| format!("{} {}", c["k"], c["a"])).collect();
            panic!("{}: call #{} differs\n  want {} {}\n  got  {name} {got_args}\n  around: {around:#?}", self.label, self.at, want["k"], want["a"]);
        }
        self.at += 1;
        Ok(want.get("r").cloned().unwrap_or(Value::Null))
    }

    fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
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
fn drain_scheduler_matches_the_typescript_code() {
    let path = format!("{}/tests/fixtures/drain-scheduler.json", env!("CARGO_MANIFEST_DIR"));
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut checked = 0;
    for scenario in all["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let mut scheduler = DrainScheduler::new();
        let mut holds: HashMap<String, SettingsHold> = HashMap::new();
        for (index, op) in scenario["ops"].as_array().unwrap().iter().enumerate() {
            assert!(op["error"].is_null(), "{name}: the recorder failed");
            let kind = op["op"]["op"].as_str().unwrap();
            let mut replay = Replay { expected: op["calls"].as_array().unwrap(), at: 0, label: format!("{name} op {index} {kind}") };
            let agent = op["op"]["agent"].as_str().unwrap_or("a1").to_string();
            let ports: &mut dyn TurnPorts = &mut replay;
            let outcome: Result<Value, _> = (|| {
                let value = match kind {
                    "scheduleDrain" => {
                        scheduler.schedule_drain(ports, &agent, op["op"]["follow"].as_bool().unwrap_or(true))?;
                        Value::Null
                    }
                    "scheduleDrains" => {
                        let agents: Vec<String> = op["op"]["agents"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
                        let refs: Vec<&str> = agents.iter().map(String::as_str).collect();
                        scheduler.schedule_drains(ports, &refs)?;
                        Value::Null
                    }
                    "mayDrain" => json!(scheduler.may_drain(ports, &agent)?),
                    "ownChatHold" => scheduler.own_chat_hold(ports, &agent)?.map_or(Value::Null, |h| json!(h)),
                    "taskHold" => scheduler.task_hold(ports, &agent, op["op"]["task"].as_str().unwrap())?.map_or(Value::Null, |h| json!(h)),
                    "channelTurnFull" => json!(scheduler.channel_turn_full(ports, &agent, op["op"]["channel"].as_str().unwrap())?),
                    "channelTurnLimit" => json!(scheduler.channel_turn_limit(ports, &agent)?),
                    "messagingTurnActive" => json!(scheduler.messaging_turn_active(ports, &agent)?),
                    "awaitsEndpointReload" => json!(scheduler.awaits_endpoint_reload(ports, &agent)?),
                    "holdSettings" => {
                        holds.insert(op["op"]["id"].as_str().unwrap().to_string(), scheduler.hold_session_settings(&agent));
                        json!(scheduler.holds_session_settings(&agent))
                    }
                    "releaseSettings" => {
                        let hold = holds.get(op["op"]["id"].as_str().unwrap()).unwrap().clone();
                        scheduler.release_session_settings(ports, &hold)?;
                        Value::Null
                    }
                    "retrySlotWaiters" => {
                        scheduler.retry_slot_waiters(ports)?;
                        Value::Null
                    }
                    "forgetAgent" => {
                        scheduler.forget_agent(ports, &agent)?;
                        Value::Null
                    }
                    "drainAgent" => {
                        scheduler.drain_agent(ports, &agent)?;
                        Value::Null
                    }
                    other => panic!("unknown op {other}"),
                };
                scheduler.run_scheduled(ports)?;
                Ok::<Value, codebot_runtime::turn_lifecycle::TurnError>(value)
            })();
            // forks of the TS code (stale-turn settlement, orphan recovery) end at once in the recorder
            for action in scheduler.take_actions() {
                match action {
                    codebot_runtime::drain_scheduler::Action::SettleStaleTurn { turn_id, .. } => scheduler.finish_settling_turn(&turn_id),
                    codebot_runtime::drain_scheduler::Action::RecoverOrphans { agent_id } => scheduler.finish_recovery(&agent_id),
                }
            }
            let mut value = match outcome {
                Ok(value) => value,
                Err(error) => panic!("{}: {error:?}", replay.label),
            };
            if kind == "releaseSettings" {
                value = json!(scheduler.holds_session_settings(&agent));
            }
            assert_eq!(value, op["result"], "{}: result", replay.label);
            assert_eq!(replay.at, replay.expected.len(), "{}: fewer calls than the TS code made", replay.label);
            checked += replay.at;
        }
    }
    assert!(checked > 1500, "only {checked} calls replayed");
}
