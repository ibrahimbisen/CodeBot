//! End to end: the thread lifecycle over the real sidecar protocol (`runtime:threads.*`).
//!
//! The bridge server runs the `runtime:*` endpoints on in-memory pipes. A fake app answers every port call of scope
//! `threads` (`runtime:host.call`) from `tests/fixtures/thread-start.json`: the real TypeScript `ThreadLifecycle` with
//! logging fakes (`tools/record-thread-start.ts`, RT-C3). Each scenario starts with `runtime:threads.init` and its
//! construction values; each operation is one `runtime:threads.<method>` request with the recorded named parameters.
//!
//! What must hold for each operation: the app receives exactly the recorded calls (name and arguments, as JSON text, so
//! the property order counts), in order; the reply carries the recorded result, or the recorded error with the same
//! failure/defect split.
#![cfg(feature = "rpc")]

use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_runtime::service::RuntimeService;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Client {
    out: mpsc::UnboundedSender<String>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next: Arc<AtomicU64>,
}

impl Client {
    async fn request(&self, method: &str, params: Value) -> Value {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        self.out.send(json!({ "id": id, "method": method, "params": params }).to_string()).unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(20), rx).await.expect("reply in time").unwrap();
        if let Some(error) = reply.get("error") {
            panic!("{method} failed: {error}");
        }
        reply["result"].clone()
    }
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

fn short(text: &str) -> String {
    text.chars().take(400).collect()
}

/// The app side for one operation: answers from its recording, in order.
#[derive(Default)]
struct FakeApp {
    expected: Vec<Value>,
    at: usize,
    label: String,
    problem: Option<String>,
    scopes: Vec<String>,
}

impl FakeApp {
    fn answer(&mut self, scope: &str, name: &str, args: &Value) -> Result<Value, String> {
        // Ports that only the Rust runtime has: the TS code reads the project template and file map directly.
        match name {
            "scaffold.workingFolderParams" => return Ok(recorded_isolated_roots(&self.expected[self.at.min(self.expected.len())..])),
            "scaffold.refreshAgentFileMap" => return Ok(Value::Null),
            // Rust only: the user's `~/.claude` instructions for the providers other than Claude.
            "options.userInstructions" => return Ok(Value::Null),
            // Rust only: whether the agent is shared with a limited person.
            "options.sharedWithLimited" => return Ok(Value::Bool(false)),
            "options.threadsOnRequest" => return Ok(Value::Bool(false)),
            "workspace.cliReadsWorkspace" => return Ok(Value::Bool(true)),
            _ => {}
        }
        if !self.scopes.iter().any(|s| s == scope) {
            self.scopes.push(scope.to_string());
        }
        let Some(want) = self.expected.get(self.at).cloned() else {
            let problem = format!("{}: extra call #{}: {name} {}", self.label, self.at, short(&text(args)));
            self.problem.get_or_insert(problem.clone());
            return Err(problem);
        };
        let (want_args, got) = (text(&want["a"]), text(args));
        if want["k"] != json!(name) || want_args != got {
            let problem = format!(
                "{}: call #{} differs\n  want {} {}\n  got  {name} {}",
                self.label,
                self.at,
                want["k"],
                short(&want_args),
                short(&got)
            );
            self.problem.get_or_insert(problem.clone());
            return Err(problem);
        }
        self.at += 1;
        match want.get("e") {
            Some(Value::String(error)) => Err(error.clone()),
            Some(other) => Err(other.to_string()),
            None => Ok(want.get("r").cloned().unwrap_or(Value::Null)),
        }
    }
}

struct Wire {
    client: Client,
    app: Arc<Mutex<FakeApp>>,
    stop: CancellationToken,
}

async fn start() -> Wire {
    let (client_io, server_io) = duplex(1 << 22);
    let (server_read, server_write) = tokio::io::split(server_io);
    let (client_read, mut client_write) = tokio::io::split(client_io);
    let mut registry = Registry::with_builtin();
    codebot_runtime::rpc::register(&mut registry, Arc::new(RuntimeService::new()));
    let stop = CancellationToken::new();
    tokio::spawn(serve(BufReader::new(server_read), server_write, registry, ServerConfig::default(), stop.clone()));
    let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(line) = out_rx.recv().await {
            client_write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        }
    });
    let client = Client { out, pending: Arc::default(), next: Arc::new(AtomicU64::new(1)) };
    let app = Arc::new(Mutex::new(FakeApp::default()));
    {
        let client = client.clone();
        let app = app.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(client_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let message: Value = serde_json::from_str(&line).unwrap();
                match message.get("event").and_then(Value::as_str) {
                    Some("runtime:host.call") => {
                        let call = message["payload"].clone();
                        let answer = app.lock().unwrap().answer(
                            call["scope"].as_str().unwrap(),
                            call["name"].as_str().unwrap(),
                            &call["args"],
                        );
                        let reply = match answer {
                            Ok(result) => json!({ "id": call["id"], "result": result }),
                            Err(message) => json!({ "id": call["id"], "error": { "message": message } }),
                        };
                        let client = client.clone();
                        tokio::spawn(async move { client.request("runtime:host.reply", reply).await });
                    }
                    Some(_) => {}
                    None => {
                        let id = message["id"].as_u64().unwrap();
                        if let Some(tx) = client.pending.lock().unwrap().remove(&id) {
                            let _ = tx.send(message);
                        }
                    }
                }
            }
        });
    }
    Wire { client, app, stop }
}

fn fixture() -> Value {
    let path = format!("{}/tests/fixtures/thread-start.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The construction values of a scenario: the fixture's, then the scenario's own keys.
fn config_of(all: &Value, scenario: &Value) -> Value {
    let mut config = all["config"].as_object().cloned().unwrap_or_default();
    if let Some(own) = scenario["config"].as_object() {
        for (key, value) in own {
            config.insert(key.clone(), value.clone());
        }
    }
    Value::Object(config)
}

/// The TS `#workingFolderParams` reads and writes the project template and file map through the recorded file system;
/// the Rust agent-host does that work itself, behind `scaffold.workingFolderParams`. Drops those recorded `fs.*` calls
/// (the run right after `workspace.agentWorkingDirectory` and, for Claude, `lockLevel.lockEnforced`).
fn without_scaffold_files(calls: &[Value]) -> Vec<Value> {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_thread_lifecycle_runs_over_the_wire_like_the_typescript_class() {
    let all = fixture();
    let blobs = all["blobs"].as_array().unwrap().clone();
    let (mut scenarios, mut operations, mut calls, mut errors, mut defects) = (0, 0, 0, 0, 0);
    let wire = start().await;
    for scenario in all["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let init = wire.client.request("runtime:threads.init", config_of(&all, scenario)).await;
        assert_eq!(init["status"], json!("ok"), "{name}: {init}");
        for (index, op) in scenario["ops"].as_array().unwrap().iter().enumerate() {
            let method = op["op"].as_str().unwrap();
            let label = format!("{name} op {index} {method}");
            let mut params = expand(&op["in"], &blobs);
            params["ctx"] = json!(format!("t{scenarios}-{index}"));
            {
                let mut app = wire.app.lock().unwrap();
                app.expected = without_scaffold_files(expand(&op["calls"], &blobs).as_array().unwrap());
                app.at = 0;
                app.label = label.clone();
            }
            let reply = wire.client.request(&format!("runtime:threads.{method}"), params).await;
            let app = wire.app.lock().unwrap();
            if let Some(problem) = &app.problem {
                panic!("{problem}");
            }
            let next = app.expected.get(app.at).map_or(Value::Null, |c| c["k"].clone());
            assert_eq!(app.at, app.expected.len(), "{label}: fewer calls than the TS class made; next: {next}; {reply}");
            match op.get("error") {
                None => {
                    assert_eq!(reply["status"], json!("ok"), "{label}: {}", short(&reply.to_string()));
                    let want = text(&expand(op.get("result").unwrap_or(&Value::Null), &blobs));
                    assert_eq!(text(&reply["result"]), want, "{label}: result");
                }
                Some(want) => {
                    assert_eq!(reply["status"], json!("failed"), "{label}: {}", short(&reply.to_string()));
                    let want: Value = serde_json::from_str(want.as_str().unwrap()).unwrap();
                    assert_eq!(text(&reply["error"]), text(&want), "{label}: error");
                    let defect = op.get("defect") == Some(&Value::Bool(true));
                    assert_eq!(reply["defect"], json!(defect), "{label}: defect");
                    errors += 1;
                    defects += usize::from(defect);
                }
            }
            assert!(app.scopes.iter().all(|s| s == "threads"), "{label}: scopes {:?}", app.scopes);
            operations += 1;
            calls += app.at;
        }
        scenarios += 1;
    }
    let stats = wire.client.request("runtime:threads.stats", json!({})).await;
    assert_eq!(stats["result"]["requests"], json!(operations), "{stats}");
    assert_eq!(stats["result"]["failed"], json!(errors), "{stats}");
    wire.stop.cancel();
    assert!(scenarios >= 112, "only {scenarios} scenarios");
    assert!(operations >= 284 && calls >= 8000, "only {operations} operations and {calls} calls");
    assert!(errors >= 40 && defects >= 6, "only {errors} errors ({defects} defects)");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_parameter_fails_before_the_first_port_call() {
    let wire = start().await;
    let init = wire.client.request("runtime:threads.init", json!({ "userDataPath": "/u", "sharedRoot": "/s" })).await;
    assert_eq!(init["status"], json!("ok"), "{init}");
    let reply = wire.client.request("runtime:threads.ensureThread", json!({ "agent": "not a record" })).await;
    assert_eq!(reply["status"], json!("failed"), "{reply}");
    assert_eq!(reply["defect"], json!(false), "{reply}");
    assert_eq!(reply["error"]["message"], json!("threads.ensureThread: invalid parameter agent."), "{reply}");
    assert_eq!(wire.app.lock().unwrap().at, 0);
    let pending = wire.client.request("runtime:threads.consumePendingHandoff", json!({ "threadId": "x" })).await;
    assert_eq!(pending, json!({ "status": "ok", "result": null }));
    let set = wire.client.request("runtime:threads.setPendingHandoff", json!({ "threadId": "x", "handoff": "h" })).await;
    assert_eq!(set["status"], json!("ok"), "{set}");
    let pending = wire.client.request("runtime:threads.consumePendingHandoff", json!({ "threadId": "x" })).await;
    assert_eq!(pending["result"], json!("h"), "{pending}");
    wire.stop.cancel();
}
