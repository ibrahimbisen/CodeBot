//! Replays `thread-start.json` (`tools/record-thread-start.ts`): the real TS `ThreadLifecycle` with logging fakes for its
//! dependencies (store, conversation, clients, file system, options, MCP shapes, workspace helpers). Every operation runs
//! through the `threads.*` port contract ([`ThreadLifecycle::call`]) with the recorded named parameters; each dependency
//! call must have the recorded name and arguments (compared as JSON text, so the property order counts too) and gets the
//! recorded answer. Results and errors (with the failure/defect split) must match.
use codebot_runtime::redaction::Redactor;
use codebot_runtime::thread_lifecycle::ctx::{error_of, is_defect};
use codebot_runtime::thread_lifecycle::{Config, ThreadLifecycle};
use codebot_runtime::turn_lifecycle::{PortError, PortResult, TurnPorts};
use serde_json::{Map, Value};

fn fixture() -> Value {
    let path = format!("{}/tests/fixtures/thread-start.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The recorder stores big values once (`{"$blob": n}`); blobs can hold blob references too.
fn expand(value: &Value, blobs: &[Value]) -> Value {
    match value {
        Value::Object(o) if o.len() == 1 && o.get("$blob").is_some_and(Value::is_u64) => {
            expand(&blobs[o["$blob"].as_u64().unwrap() as usize], blobs)
        }
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), expand(v, blobs))).collect::<Map<_, _>>()),
        Value::Array(a) => Value::Array(a.iter().map(|v| expand(v, blobs)).collect()),
        other => other.clone(),
    }
}

/// A JSON syntax error reads differently in each engine (`JSON Parse error: ...` in Bun): only its start counts.
fn normalized(value: &Value) -> Value {
    match value {
        Value::String(text) if text.starts_with("JSON Parse error") => Value::String("JSON Parse error".into()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), normalized(v))).collect::<Map<_, _>>()),
        Value::Array(a) => Value::Array(a.iter().map(normalized).collect()),
        other => other.clone(),
    }
}

fn text(value: &Value) -> String {
    serde_json::to_string(&normalized(value)).unwrap()
}

/// Where two JSON texts first differ, with some text around it (the texts can be many kilobytes long).
fn difference(want: &str, got: &str) -> String {
    let at = want.char_indices().zip(got.chars()).find(|((_, a), b)| a != b).map_or(want.len().min(got.len()), |((i, _), _)| i);
    let around = |text: &str| -> String {
        let from = text.char_indices().map(|(i, _)| i).rfind(|i| *i + 200 <= at).unwrap_or(0);
        text[from..].chars().take(500).collect()
    };
    format!("first difference at byte {at}\n    want …{}\n    got  …{}", around(want), around(got))
}

struct Replay<'a> {
    calls: &'a [Value],
    at: usize,
    label: &'a str,
}

impl TurnPorts for Replay<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        // Ports that only the Rust runtime has: the TS code reads the project template and file map directly.
        if name == "scaffold.workingFolderParams" {
            return Ok(recorded_isolated_roots(&self.calls[self.at..]));
        }
        if let Some(answer) = rust_only_port(name) {
            return Ok(answer);
        }
        let got = text(&Value::Array(args.to_vec()));
        let Some(want) = self.calls.get(self.at) else { panic!("{}: extra call #{}: {name} {}", self.label, self.at, got.chars().take(400).collect::<String>()) };
        let want_args = text(&want["a"]);
        if want["k"] != name {
            panic!("{}: call #{} differs\n    want {} {}\n    got  {name} {}", self.label, self.at, want["k"], want_args.chars().take(400).collect::<String>(), got.chars().take(400).collect::<String>());
        }
        if want_args != got {
            panic!("{}: arguments of call #{} {name} differ, {}", self.label, self.at, difference(&want_args, &got));
        }
        self.at += 1;
        match want.get("e") {
            Some(Value::String(error)) => Err(PortError(error.clone())),
            Some(other) => Err(PortError(other.to_string())),
            None => Ok(want.get("r").cloned().unwrap_or(Value::Null)),
        }
    }

    fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
}

#[derive(Default)]
struct Counts {
    operations: usize,
    calls: usize,
    errors: usize,
    defects: usize,
}

/// Replays the operations of one scenario on a new lifecycle; a difference panics with its description.
fn replay_scenario(scenario: &Value, config: &Value, blobs: &[Value], redactor: &Redactor, counts: &mut Counts) {
    let name = scenario["name"].as_str().unwrap();
    let mut config = Config::from_json(config);
    config.update(&scenario["config"]);
    let mut lifecycle = ThreadLifecycle::with_config(config);
    for (index, op) in scenario["ops"].as_array().unwrap().iter().enumerate() {
        let method = op["op"].as_str().unwrap();
        let label = format!("{name} op {index} {method}");
        let input = expand(&op["in"], blobs);
        let expected = expand(&op["calls"], blobs);
        let expected = without_scaffold_files(expected.as_array().unwrap());
        let expected = &expected;
        let mut replay = Replay { calls: expected, at: 0, label: &label };
        let outcome = lifecycle.call(&mut replay, redactor, method, &input);
        if replay.at != expected.len() {
            panic!("{label}: {} of {} calls made, then {outcome:?}; next TS call: {}", replay.at, expected.len(), expected[replay.at]["k"]);
        }
        match (outcome, op.get("error")) {
            (Ok(result), None) => {
                let (got, want) = (text(&result), text(&expand(op.get("result").unwrap_or(&Value::Null), blobs)));
                assert!(got == want, "{label}: result differs, {}", difference(&want, &got));
            }
            (Err(error), Some(want)) => {
                let want: Value = serde_json::from_str(want.as_str().unwrap()).unwrap();
                let (got, want) = (text(&error_of(&error)), text(&want));
                assert!(got == want, "{label}: error differs\n    want {want}\n    got  {got}");
                let defect = op.get("defect") == Some(&Value::Bool(true));
                assert_eq!(is_defect(&error), defect, "{label}: defect");
                counts.errors += 1;
                counts.defects += usize::from(defect);
            }
            (Ok(result), Some(want)) => panic!("{label}: succeeded with {}, the TS code failed with {want}", text(&result).chars().take(400).collect::<String>()),
            (Err(error), None) => panic!("{label}: failed with {error:?}, the TS code answered {}", text(op.get("result").unwrap_or(&Value::Null)).chars().take(400).collect::<String>()),
        }
        counts.operations += 1;
        counts.calls += expected.len();
    }
}

/// Every scenario runs, so one test run shows all the scenarios that differ.
/// `scaffold.*` of the Rust agent-host: TS calls `project-scaffold.ts` in-process, so the recorded calls have no such step.
fn rust_only_port(name: &str) -> Option<Value> {
    match name {
        "scaffold.workingFolderParams" => Some(Value::Object(Default::default())),
        "scaffold.refreshAgentFileMap" => Some(Value::Null),
        // Rust only: the user's `~/.claude` instructions for the providers other than Claude.
        "options.userInstructions" => Some(Value::Null),
        // Rust only: whether the agent is shared with a limited person.
        "options.sharedWithLimited" => Some(Value::Bool(false)),
        "options.threadsOnRequest" => Some(Value::Bool(false)),
        // Rust only: whether the CLI runs in the agent's own folder (the replay has no project).
        "workspace.cliReadsWorkspace" => Some(Value::Bool(true)),
        _ => None,
    }
}

/// The TS `#workingFolderParams` reads and writes the project template and file map through the recorded file system;
/// the Rust agent-host does that work itself, behind `scaffold.workingFolderParams`. Drops those recorded `fs.*` calls
/// (the run right after `workspace.agentWorkingDirectory` and, for Claude, `lockLevel.lockEnforced`).
pub fn without_scaffold_files(calls: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut after_working_directory = false;
    for call in calls {
        let name = call["k"].as_str().unwrap_or("");
        if after_working_directory && name.starts_with("fs.") {
            continue;
        }
        after_working_directory = match name {
            "workspace.agentWorkingDirectory" | "lockLevel.lockEnforced" => true,
            _ => after_working_directory && name.starts_with("fs."),
        };
        out.push(call.clone());
    }
    out
}

/// The `configIsolatedRoots` that the TS run sends later (the Rust agent-host knows the project; the replay has none).
fn recorded_isolated_roots(calls: &[Value]) -> Value {
    fn find(value: &Value) -> Option<Value> {
        match value {
            Value::Object(map) => map.get("configIsolatedRoots").cloned().or_else(|| map.values().find_map(find)),
            Value::Array(items) => items.iter().find_map(find),
            _ => None,
        }
    }
    match calls.iter().find_map(|call| find(&call["a"])) {
        Some(roots) => serde_json::json!({ "configIsolatedRoots": roots }),
        None => serde_json::json!({}),
    }
}

#[test]
fn thread_start_matches_the_typescript_code() {
    let all = fixture();
    let blobs = all["blobs"].as_array().unwrap().clone();
    let redactor = Redactor::new();
    let scenarios = all["scenarios"].as_array().unwrap();
    let mut counts = Counts::default();
    let mut failed: Vec<String> = Vec::new();
    for scenario in scenarios {
        let replayed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut own = Counts::default();
            replay_scenario(scenario, &all["config"], &blobs, &redactor, &mut own);
            own
        }));
        match replayed {
            Ok(own) => {
                counts.operations += own.operations;
                counts.calls += own.calls;
                counts.errors += own.errors;
                counts.defects += own.defects;
            }
            Err(payload) => {
                let message = payload.downcast_ref::<String>().cloned().or_else(|| payload.downcast_ref::<&str>().map(|m| (*m).to_string())).unwrap_or_default();
                failed.push(message);
            }
        }
    }
    assert!(failed.is_empty(), "{} of {} scenarios differ from the TS code:\n\n{}", failed.len(), scenarios.len(), failed.join("\n\n"));
    let Counts { operations, calls, errors, defects } = counts;
    assert!(operations > 250 && calls > 7000, "only {operations} operations and {calls} calls replayed");
    assert!(errors > 30 && defects >= 6, "only {errors} errors ({defects} defects) replayed");
}

#[test]
fn positional_host_calls_name_their_arguments() {
    use codebot_runtime::thread_lifecycle::port_params;
    use serde_json::json;
    // The drain scheduler calls `threads.applyPendingRuntimeRefresh [agent, batchIds]`.
    assert_eq!(port_params("applyPendingRuntimeRefresh", &[json!({ "id": "a1" }), json!(["d1"])]), Some(json!({ "agent": { "id": "a1" }, "startingDeliveryIds": ["d1"] })));
    assert_eq!(port_params("requestWithArchivedThreadRecovery", &[json!({}), json!("c1"), json!("turn/start"), json!({ "threadId": "t" })]).unwrap()["method"], "turn/start");
}
