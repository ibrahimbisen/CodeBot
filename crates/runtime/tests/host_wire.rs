//! End to end: whole agent turns driven through the Rust runtime over the real sidecar protocol.
//!
//! The bridge server (`codebot_bridge::server::serve`) runs with the `runtime:*` endpoints on in-memory pipes. A fake app
//! on the client side plays the TypeScript main process: it sends the provider events of a turn to
//! `runtime:turns.handleNotification` and answers every port call (`runtime:host.call` events) through
//! `runtime:host.reply`. No provider and no model: the provider events and the dependency answers are the ones the real
//! TypeScript `TurnLifecycle` produced and received (`tests/fixtures/whole-turn.json`, `tools/record-whole-turn.ts`).
//!
//! What must hold for each event of each recorded turn:
//! - the host receives exactly the calls the TS loop made, minus the ports Rust answers itself
//!   (`planContinuation.*`, which runs on the same Rust state the app uses while `CODEBOT_RUST_RUNTIME` is on);
//! - calls that are not deferred effects arrive in the recorded order; deferred effects (UI events, usage) arrive after
//!   them, in their own recorded order;
//! - the final conversation snapshots equal the TS ones.
#![cfg(feature = "rpc")]

use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_runtime::host_ports::remote::{APPEND_TEXT, CHECK_FINISH, CURRENT_SNAPSHOT, DEFERRED_TURN_PORTS, PUT_SNAPSHOT};
use codebot_runtime::service::RuntimeService;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// A JSON-lines client of the sidecar protocol (what `RustBridgeClient` is in TypeScript).
#[derive(Clone)]
struct Client {
    out: mpsc::UnboundedSender<String>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next: Arc<AtomicU64>,
}

impl Client {
    /// The whole reply line (`result` or `error`).
    async fn request_raw(&self, method: &str, params: Value) -> Value {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        self.out.send(json!({ "id": id, "method": method, "params": params }).to_string()).unwrap();
        tokio::time::timeout(Duration::from_secs(20), rx).await.expect("reply in time").unwrap()
    }

    async fn request(&self, method: &str, params: Value) -> Value {
        let reply = self.request_raw(method, params).await;
        if let Some(error) = reply.get("error") {
            panic!("{method} failed: {error}");
        }
        reply["result"].clone()
    }
}

/// The app side: the dependency objects of the TS loop, answering from the recording.
struct FakeApp {
    blobs: Vec<Value>,
    external: String,
    public: String,
    snapshots: HashMap<(String, String), Value>,
    /// Recorded calls of the current event, and which of them were seen.
    expected: Vec<Value>,
    used: Vec<bool>,
    /// Calls the host received for the current event (name, args), in arrival order.
    seen: Vec<(String, Value)>,
    /// Every call of every event (for the interrupt test).
    all: Vec<String>,
    /// Answer calls that are not in the recording with the recorder's defaults instead of refusing them.
    lenient: bool,
    /// Announce-only calls the recording does not have (answered with null). Whether the Rust loop makes the same calls
    /// as the TypeScript loop is the fixture test of the loop itself (`tests/turn_lifecycle.rs`); this test checks the
    /// wire, so it lists them instead of failing.
    extras: Vec<String>,
}

impl FakeApp {
    fn key(&self, agent: &str, thread: &str) -> (String, String) {
        (agent.to_string(), if thread == self.external { self.public.clone() } else { thread.to_string() })
    }

    fn resolve(&self, value: &Value) -> Value {
        match value {
            Value::Object(map) if map.len() == 1 && map.contains_key("$snap") => {
                self.blobs[map["$snap"].as_u64().unwrap() as usize].clone()
            }
            Value::Object(map) => {
                Value::Object(map.iter().map(|(k, v)| (k.clone(), self.resolve(v))).collect::<Map<_, _>>())
            }
            Value::Array(items) => Value::Array(items.iter().map(|v| self.resolve(v)).collect()),
            other => other.clone(),
        }
    }

    fn answer(&mut self, name: &str, args: &Value) -> Result<Value, String> {
        self.all.push(name.to_string());
        let list = args.as_array().cloned().unwrap_or_default();
        let text = |i: usize| list.get(i).and_then(Value::as_str).unwrap_or("").to_string();
        if name == PUT_SNAPSHOT {
            let key = self.key(&text(0), &text(1));
            self.snapshots.insert(key, list[2].clone());
            return Ok(Value::Null);
        }
        if name == CURRENT_SNAPSHOT {
            let key = self.key(&text(0), &text(1));
            return Ok(self.snapshots.get(&key).cloned().unwrap_or(Value::Null));
        }
        if name == APPEND_TEXT {
            return Ok(Value::Null);
        }
        self.seen.push((name.to_string(), args.clone()));
        // The first unused recorded call with this name and these arguments.
        let found = (0..self.expected.len()).find(|&i| {
            !self.used[i] && self.expected[i]["k"] == json!(name) && self.resolve(&self.expected[i]["a"]) == *args
        });
        let Some(index) = found else {
            if self.lenient {
                return Ok(self.default_answer(name, &list));
            }
            if DEFERRED_TURN_PORTS.contains(&name) {
                self.seen.pop();
                self.extras.push(name.to_string());
                return Ok(Value::Null);
            }
            return Err(format!("unexpected host call {name} {args}"));
        };
        self.used[index] = true;
        if let Some(message) = self.expected[index].get("e").and_then(Value::as_str) {
            return Err(message.to_string());
        }
        if name == "conversation.ensureSnapshot" {
            let key = self.key(&text(0), &text(1));
            let base =
                json!({ "agentId": key.0, "threadId": key.1, "activeTurnId": null, "revision": 0, "messages": [] });
            return Ok(self.snapshots.entry(key).or_insert(base).clone());
        }
        if name == "usage.collect" {
            return Ok(Value::Null);
        }
        Ok(self.resolve(self.expected[index].get("r").unwrap_or(&Value::Null)))
    }
}

impl FakeApp {
    /// The default answers of `tools/record-whole-turn.ts` for the calls an interrupted turn makes.
    fn default_answer(&mut self, name: &str, list: &[Value]) -> Value {
        let text = |i: usize| list.get(i).and_then(Value::as_str).unwrap_or("").to_string();
        match name {
            "conversation.publicThreadId" => {
                json!(if text(1) == self.external { self.public.clone() } else { text(1) })
            }
            "conversation.agentForThread" => json!("a1"),
            "conversation.ensureSnapshot" => {
                let key = self.key(&text(0), &text(1));
                let base =
                    json!({ "agentId": key.0, "threadId": key.1, "activeTurnId": null, "revision": 0, "messages": [] });
                self.snapshots.entry(key).or_insert(base).clone()
            }
            "conversation.openClientFor" | "conversation.loadedClientFor" => json!({ "$client": "c1" }),
            "store.get" => {
                json!({ "id": "a1", "workspacePath": "/work", "provider": "codex", "model": "m1", "threadId": self.public, "sandbox": "workspace-write" })
            }
            "mailbox.findDeliveriesByTurn"
            | "mailbox.startingDeliveriesForAgent"
            | "mailbox.laneQueuedIds"
            | "hooks.listAgents"
            | "mailbox.requesterIds" => json!([]),
            "memories.finishTurn" => json!({}),
            "hooks.turnModel" => json!("m1"),
            // A finish check may go on (the abort polls of the check-watch tests).
            "planContinuation.waitsForCheck" => json!(true),
            _ => Value::Null,
        }
    }
}

struct Wire {
    client: Client,
    app: Arc<Mutex<FakeApp>>,
    changed: Arc<Mutex<Vec<Value>>>,
    /// The `(name, ctx)` of each host call, in order.
    contexts: Arc<Mutex<Vec<(String, Value)>>>,
    stop: CancellationToken,
}

async fn start(app: FakeApp) -> Wire {
    let (client_io, server_io) = duplex(1 << 20);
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
    let app = Arc::new(Mutex::new(app));
    let changed: Arc<Mutex<Vec<Value>>> = Arc::default();
    let contexts: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    {
        let client = client.clone();
        let app = app.clone();
        let changed = changed.clone();
        let contexts = contexts.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(client_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let message: Value = serde_json::from_str(&line).unwrap();
                match message.get("event").and_then(Value::as_str) {
                    Some("runtime:host.call") => {
                        let call = message["payload"].clone();
                        contexts.lock().unwrap().push((call["name"].as_str().unwrap().to_string(), call["ctx"].clone()));
                        let answer = app.lock().unwrap().answer(call["name"].as_str().unwrap(), &call["args"]);
                        let reply = match answer {
                            Ok(result) => json!({ "id": call["id"], "result": result }),
                            Err(message) => json!({ "id": call["id"], "error": { "message": message } }),
                        };
                        let client = client.clone();
                        tokio::spawn(async move { client.request("runtime:host.reply", reply).await });
                    }
                    Some("runtime:turns.changed") => changed.lock().unwrap().push(message["payload"].clone()),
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
    Wire { client, app, changed, contexts, stop }
}

fn fixture() -> Value {
    let path = format!("{}/tests/fixtures/whole-turn.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn app_for(all: &Value, scenario: &Value) -> FakeApp {
    let cfg = &scenario["setup"]["cfg"];
    let mut app = FakeApp {
        blobs: all["blobs"].as_array().unwrap().clone(),
        external: cfg["external"].as_str().unwrap().to_string(),
        public: cfg["pub"].as_str().unwrap().to_string(),
        snapshots: HashMap::new(),
        expected: Vec::new(),
        used: Vec::new(),
        seen: Vec::new(),
        all: Vec::new(),
        lenient: false,
        extras: Vec::new(),
    };
    let initial = app.resolve(&scenario["setup"]["snapshot"]);
    app.snapshots.insert((cfg["agentId"].as_str().unwrap().to_string(), app.public.clone()), initial);
    app
}

/// The `AgentClient` of a recorded event, as the app sends it (`EngineSource`).
fn source_of(setup: &Value, id: &str) -> Value {
    let mut source = setup["clients"][id].clone();
    source["id"] = json!(id);
    source
}

/// What a recorded event sends to the engine: the method and its parameters. `timers` maps the recorded timer handles to
/// the engine's.
fn request_for(event: &Value, setup: &Value, index: usize, timers: &HashMap<String, Value>) -> (String, Value) {
    let (method, mut params) = if let Some(n) = event.get("n") {
        let source = source_of(setup, event["source"].as_str().unwrap());
        ("handleNotification".to_string(), json!({ "notification": n, "source": source }))
    } else if let Some(handle) = event.get("fire") {
        let timer = timers.get(&handle.to_string()).unwrap_or_else(|| panic!("no engine timer for {handle}"));
        ("fireTimer".to_string(), json!({ "handle": timer }))
    } else {
        let a = &event["args"];
        let api = event["api"].as_str().unwrap();
        let params = match api {
            "interruptTurnsOf" => json!({ "clientId": a[0], "keepRecoverable": a[1] }),
            "settleOrphanedTurn" => json!({ "agentId": a[0], "threadId": a[1], "turnId": a[2], "terminal": a[3] }),
            "trackItem" => json!({ "itemId": a[0], "turnId": a[1] }),
            "forgetAgent" => json!({ "agentId": a[0] }),
            "requestNoUpdate" => json!({ "agentId": a[0], "threadId": a[1], "turnId": a[2], "channelRun": a[3] }),
            "reportRoutineFailure" => json!({ "agentId": a[0], "turnId": a[1], "reason": a[2], "channelRun": a[3] }),
            other => panic!("event {index}: unknown api {other}"),
        };
        (api.to_string(), params)
    };
    params["ctx"] = json!(format!("e{index}"));
    params["now"] = event["now"].clone();
    (format!("runtime:turns.{method}"), params)
}

/// Sends recorded event `index` of `scenario`, with its recorded calls as what the app expects. Returns the method and
/// the reply.
async fn send_event(
    wire: &Wire,
    scenario: &Value,
    index: usize,
    timers: &mut HashMap<String, Value>,
) -> (String, Value) {
    let event = &scenario["events"][index];
    // Timers run in the engine (tokio): they never reach the app. The engine numbers them from 1.
    let mut expected = Vec::new();
    for call in event["calls"].as_array().unwrap() {
        let k = call["k"].as_str().unwrap();
        if k == "timers.set" {
            let engine_handle = json!({ "$timer": timers.len() + 1 });
            timers.insert(call["r"].to_string(), engine_handle);
        }
        if !k.starts_with("timers.") {
            expected.push(call.clone());
        }
    }
    {
        let mut app = wire.app.lock().unwrap();
        app.used = vec![false; expected.len()];
        app.expected = expected;
        app.seen.clear();
    }
    let (method, params) = request_for(event, &scenario["setup"], index, timers);
    let reply = wire.client.request(&method, params).await;
    (method, reply)
}

/// The finish checks a reply starts must be the `hooks.checkFinish` calls of the recording (the engine does not send
/// them as host calls: the app starts each check from the reply).
fn note_checks(app: &mut FakeApp, reply: &Value, label: &str) {
    for check in reply["checks"].as_array().into_iter().flatten() {
        let index = (0..app.expected.len())
            .find(|&i| !app.used[i] && app.expected[i]["k"] == CHECK_FINISH)
            .unwrap_or_else(|| panic!("{label}: a finish check the TypeScript loop did not start: {check}"));
        let args = app.resolve(&app.expected[index]["a"]);
        assert_eq!(json!([check["agentId"], check["input"]]), args, "{label}: finish check input");
        assert!(check["turnId"].is_string(), "{label}: {check}");
        app.used[index] = true;
    }
}

fn assert_clean(reply: &Value, label: &str) {
    assert_eq!(reply["status"], "ok", "{label}: {reply}");
    assert!(reply.get("quietFailures").is_none(), "{label}: {reply}");
}

/// What the app holds after a request, as `RustTurnRoute` merges it: the probe sections of the `runtime:turns.changed`
/// events that came before the reply (the probe goes ahead of the deferred effects), then the reply's own sections.
fn merged_probe(wire: &Wire, reply: &Value) -> Value {
    let mut merged = Map::new();
    let events: Vec<Value> = std::mem::take(&mut *wire.changed.lock().unwrap());
    let mut seq = 0;
    for probe in events.iter().filter(|e| e["cause"] == "probe").map(|e| &e["reply"]).chain([reply]) {
        let at = probe["probeSeq"].as_u64().unwrap_or(0);
        assert!(at > seq, "probe numbers go up: {at} after {seq}");
        seq = at;
        for (key, value) in probe["probe"].as_object().into_iter().flatten() {
            merged.insert(key.clone(), value.clone());
        }
    }
    Value::Object(merged)
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whole_turns_run_through_the_sidecar_with_the_recorded_port_traffic() {
    let all = fixture();
    let mut events_checked = 0;
    let mut scenarios_run = 0;
    let mut checks_played = 0;
    let mut timers_fired = 0;
    for scenario in all["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let cfg = &scenario["setup"]["cfg"];
        let agent = cfg["agentId"].as_str().unwrap();
        scenarios_run += 1;
        let wire = start(app_for(&all, scenario)).await;
        // The test plays the app's side of each finish check (`checkPollMs: 0`), at the moments the recording has.
        wire.client
            .request("runtime:turns.init", json!({ "home": "/home/tester", "hasCheckFinish": cfg["hasCheckFinish"], "hasStepDetail": cfg["hasStepDetail"], "nativePlan": false, "checkPollMs": 0 }))
            .await;
        let mut timers: HashMap<String, Value> = HashMap::new();
        let mut first_turn: Option<String> = None;
        let mut checks_skipped = 0;
        for (index, event) in scenario["events"].as_array().unwrap().iter().enumerate() {
            if let Some(turn) = event["n"]["params"]["turn"]["id"].as_str().filter(|t| !t.is_empty()) {
                first_turn.get_or_insert_with(|| turn.to_string());
            }
            let what = event.get("n").map_or_else(
                || event.get("api").map_or_else(|| format!("fire {}", event["fire"]), |api| api.to_string()),
                |n| n["method"].to_string(),
            );
            let label = format!("{name} event {index} {what}");
            let (method, reply) = send_event(&wire, scenario, index, &mut timers).await;
            timers_fired += usize::from(method == "runtime:turns.fireTimer");
            assert_clean(&reply, &label);
            if method.ends_with("requestNoUpdate") || method.ends_with("reportRoutineFailure") {
                assert_eq!(reply["result"], event["result"], "{label}: answer");
            }
            note_checks(&mut wire.app.lock().unwrap(), &reply, &label);
            // The app's side of a finish check that waits: an abort poll where the TS loop polled, the check's answer
            // where it answered.
            let mut requests = 1;
            loop {
                let next = {
                    let app = wire.app.lock().unwrap();
                    (0..app.expected.len()).find(|&i| !app.used[i]).map(|i| (i, app.expected[i].clone()))
                };
                let Some((at, next)) = next else { break };
                let probe = wire.client.request("runtime:turns.probe", json!({})).await;
                let Some(turn) = probe["probe"]["checks"].as_array().and_then(|c| c.first()).cloned() else { break };
                let reply = match next["k"].as_str().unwrap() {
                    "$checkResolved" => {
                        let result = {
                            let mut app = wire.app.lock().unwrap();
                            app.used[at] = true;
                            app.resolve(next.get("r").unwrap_or(&Value::Null))
                        };
                        wire.client
                            .request("runtime:turns.finishCheckDone", json!({ "turnId": turn, "result": result, "now": event["now"] }))
                            .await
                    }
                    "planContinuation.waitsForCheck" => {
                        wire.client.request("runtime:turns.pollFinishCheck", json!({ "turnId": turn, "now": event["now"] })).await
                    }
                    _ => break,
                };
                assert_clean(&reply, &label);
                note_checks(&mut wire.app.lock().unwrap(), &reply, &label);
                requests += 1;
                checks_played += 1;
            }
            // A check that ends at its first abort poll is never sent (the TypeScript loop started it and dropped it at
            // once): the engine counts it.
            let unsent = {
                let app = wire.app.lock().unwrap();
                (0..app.expected.len()).filter(|&i| !app.used[i] && app.expected[i]["k"] == CHECK_FINISH).collect::<Vec<_>>()
            };
            if !unsent.is_empty() {
                let stats = wire.client.request("runtime:turns.stats", json!({})).await["result"].clone();
                let skipped = stats["checksSkipped"].as_u64().unwrap() as usize;
                assert_eq!(skipped - checks_skipped, unsent.len(), "{label}: finish checks the app never got: {stats}");
                checks_skipped = skipped;
                let mut app = wire.app.lock().unwrap();
                for i in unsent {
                    app.used[i] = true;
                }
            }
            {
                let app = wire.app.lock().unwrap();
                // Every recorded call reached the host.
                let missing: Vec<&Value> =
                    app.expected.iter().zip(&app.used).filter(|(_, used)| !**used).map(|(c, _)| &c["k"]).collect();
                assert!(missing.is_empty(), "{label}: calls the host never got: {missing:?}");
                // Order: the immediate calls as recorded, then the deferred ones as recorded (per engine request; an event
                // with finish-check requests keeps the order within each kind).
                let recorded: Vec<&str> = app
                    .expected
                    .iter()
                    .map(|c| c["k"].as_str().unwrap())
                    .filter(|k| *k != CHECK_FINISH && *k != "$checkResolved")
                    .collect();
                let deferred = |k: &&str| DEFERRED_TURN_PORTS.contains(k);
                let got: Vec<&str> = app.seen.iter().map(|(k, _)| k.as_str()).collect();
                if requests == 1 {
                    let mut want: Vec<&str> = recorded.iter().copied().filter(|k| !deferred(k)).collect();
                    want.extend(recorded.iter().copied().filter(deferred));
                    assert_eq!(got, want, "{label}: host call order");
                } else {
                    let kind = |list: &[&str], d: bool| -> Vec<String> {
                        list.iter().filter(|k| deferred(k) == d).map(|k| k.to_string()).collect()
                    };
                    assert_eq!(kind(&got, false), kind(&recorded, false), "{label}: order of the immediate calls");
                    assert_eq!(kind(&got, true), kind(&recorded, true), "{label}: order of the deferred calls");
                }
            }
            // What the TypeScript side reads (the probe) is what the TypeScript loop held after the event.
            let want = &event["probe"];
            let probe = wire.client.request("runtime:turns.probe", json!({})).await["probe"].clone();
            let turn = want["turn"].as_str().unwrap_or("");
            let has = |section: &str| probe[section].as_array().unwrap().iter().any(|t| t == turn);
            assert_eq!(probe["running"].get(turn).map_or(Value::Null, |r| r["startedAt"].clone()), want["startedAt"], "{label}: startedAt");
            assert_eq!(json!(has("ended")), want["ended"], "{label}: ended");
            assert_eq!(json!(has("completing")), want["completing"], "{label}: completing");
            assert_eq!(probe["failed"], want["failed"], "{label}: failed turns");
            assert_eq!(probe["lastEventAt"].get(agent).cloned().unwrap_or(Value::Null), want["lastEventAt"], "{label}: lastEventAt");
            events_checked += 1;
        }
        {
            let app = wire.app.lock().unwrap();
            if !app.extras.is_empty() {
                eprintln!("{name}: announce-only calls the TypeScript loop did not make: {:?}", app.extras);
            }
            for (key, snap) in scenario["final"].as_object().unwrap() {
                let (agent, thread) = key.split_once('|').unwrap();
                let want = app.resolve(snap);
                let got = app
                    .snapshots
                    .get(&(agent.to_string(), thread.to_string()))
                    .unwrap_or_else(|| panic!("{name}: no snapshot {key}"));
                assert_eq!(got, &want, "{name}: final snapshot {key}");
            }
        }
        let probe = wire.client.request("runtime:turns.probe", json!({})).await;
        assert_eq!(probe["probe"]["checks"], json!([]), "{name}: a finish check still waits");
        let turn = first_turn.unwrap_or_else(|| "t1".to_string());
        let timing = wire.client.request("runtime:turns.takeTurnTiming", json!({ "turnId": turn })).await;
        assert_eq!(timing["result"], scenario["timing"], "{name}: turn timing");
        wire.stop.cancel();
    }
    assert!(scenarios_run >= 60 && events_checked >= 250, "only {scenarios_run} scenarios, {events_checked} events");
    assert!(checks_played >= 7 && timers_fired >= 5, "only {checks_played} check requests, {timers_fired} timers fired");
}

/// A wire with the first recorded scenario whose turn `t1` (client `c1`) has started.
async fn started_turn() -> Wire {
    let all = fixture();
    let scenario = &all["scenarios"].as_array().unwrap()[0];
    let wire = start(app_for(&all, scenario)).await;
    wire.client.request("runtime:turns.init", json!({ "home": "/home/tester" })).await;
    let started = &scenario["events"][0];
    {
        let mut app = wire.app.lock().unwrap();
        app.expected = started["calls"].as_array().unwrap().clone();
        app.used = vec![false; app.expected.len()];
    }
    let reply = wire.client.request("runtime:turns.handleNotification", json!({ "notification": started["n"], "source": source_of(&scenario["setup"], "c1"), "now": started["now"] })).await;
    assert_eq!(reply["status"], "ok", "{reply}");
    let probe = merged_probe(&wire, &reply);
    assert_eq!(probe["running"]["t1"]["clientId"], "c1", "{probe}");
    // What a hand-over to the TypeScript loop carries (`TurnLifecycle.adoptTurn`).
    let state = &probe["states"]["t1"];
    assert_eq!(state["turnId"], "t1", "{probe}");
    assert_eq!(state["running"]["client"]["$client"], "c1", "{probe}");
    assert_eq!(state["running"]["agentId"], "a1", "{probe}");
    assert!(
        state["running"]["openTools"].is_array() && state["marks"].is_array() && state["values"].is_object(),
        "{probe}"
    );
    {
        let mut app = wire.app.lock().unwrap();
        app.expected = Vec::new();
        app.used = Vec::new();
        // The paths below have no recording: the fake answers with the recorder's defaults.
        app.lenient = true;
    }
    wire
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_client_ends_its_running_turn() {
    let wire = started_turn().await;
    let reply =
        wire.client.request("runtime:turns.interruptTurnsOf", json!({ "ctx": "i1", "clientId": "c1", "now": 5 })).await;
    assert_eq!(reply["status"], "ok", "{reply}");
    assert_eq!(reply["result"], Value::Null, "{reply}");
    let probe = merged_probe(&wire, &reply);
    assert_eq!(probe["running"], json!({}), "{probe}");
    assert_eq!(probe["states"], json!({}), "{probe}");
    let calls = wire.app.lock().unwrap().all.clone();
    let at =
        |name: &str| calls.iter().position(|c| c == name).unwrap_or_else(|| panic!("{name} not called: {calls:?}"));
    assert!(at("attention.clearForTurn") < at("compaction.abandonCompaction"), "{calls:?}");
    let probe = wire.client.request("runtime:turns.probe", json!({})).await;
    assert!(probe["probe"]["ended"].as_array().unwrap().iter().any(|t| t == "t1"), "{probe}");
    // No timer fired and no finish check ran.
    assert!(wire.changed.lock().unwrap().is_empty());
    wire.stop.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handed_over_turn_is_forgotten_without_ending() {
    let wire = started_turn().await;
    let before = wire.app.lock().unwrap().all.len();
    let reply = wire.client.request("runtime:turns.dropTurn", json!({ "turnId": "t1", "markEnded": false })).await;
    assert_eq!(reply["status"], "ok", "{reply}");
    let probe = merged_probe(&wire, &reply);
    assert_eq!(probe["running"], json!({}), "{probe}");
    assert_eq!(probe["states"], json!({}), "{probe}");
    let probe = wire.client.request("runtime:turns.probe", json!({})).await;
    assert!(!probe["probe"]["ended"].as_array().unwrap().iter().any(|t| t == "t1"), "{probe}");
    // Nothing is announced or written: the TypeScript loop carries on with the turn.
    let after: Vec<String> = wire.app.lock().unwrap().all[before..].to_vec();
    assert!(after.iter().all(|c| c == "timers.clear"), "{after:?}");
    // A settled turn (settleOrphanedTurn on the TypeScript side) is marked ended.
    let wire2 = started_turn().await;
    let reply = wire2.client.request("runtime:turns.dropTurn", json!({ "turnId": "t1", "markEnded": true })).await;
    let probe = merged_probe(&wire2, &reply);
    assert!(probe["ended"].as_array().unwrap().iter().any(|t| t == "t1"), "{probe}");
    wire.stop.cancel();
    wire2.stop.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orphaned_turn_is_settled_by_the_engine() {
    let wire = started_turn().await;
    let reply = wire
        .client
        .request("runtime:turns.settleOrphanedTurn", json!({ "ctx": "s1", "agentId": "a1", "threadId": "ext-a1", "turnId": "t1", "terminal": "interrupted", "now": 9 }))
        .await;
    assert_eq!(reply["status"], "ok", "{reply}");
    assert_eq!(merged_probe(&wire, &reply)["running"], json!({}), "{reply}");
    let calls = wire.app.lock().unwrap().all.clone();
    assert!(calls.iter().any(|c| c == "mailbox.findDeliveriesByTurn"), "{calls:?}");
    let bad = wire
        .client
        .request_raw("runtime:turns.settleOrphanedTurn", json!({ "agentId": "a1", "turnId": "t1", "terminal": "done" }))
        .await;
    assert_eq!(bad["error"]["message"], "terminal must be failed or interrupted", "{bad}");
    wire.stop.cancel();
}

fn scenario_named<'a>(all: &'a Value, name: &str) -> &'a Value {
    all["scenarios"].as_array().unwrap().iter().find(|s| s["name"] == name).unwrap_or_else(|| panic!("no scenario {name}"))
}

/// A wire whose turn `t1` waits for its finish check (scenario `finish-check-done` up to `turn/completed`). The engine
/// polls the check every 20 ms; the fake app lets the check go on.
async fn waiting_check(deadline_ms: u64) -> (Wire, Value) {
    let all = fixture();
    let scenario = scenario_named(&all, "finish-check-done");
    let mut app = app_for(&all, scenario);
    app.lenient = true;
    let wire = start(app).await;
    wire.client
        .request("runtime:turns.init", json!({ "home": "/home/tester", "hasCheckFinish": true, "nativePlan": false, "checkPollMs": 20, "checkDeadlineMs": deadline_ms }))
        .await;
    let mut timers = HashMap::new();
    let events = scenario["events"].as_array().unwrap();
    let completed = events.iter().position(|e| e["n"]["method"] == "turn/completed").unwrap();
    let mut last = Value::Null;
    for index in 0..=completed {
        let (_, reply) = send_event(&wire, scenario, index, &mut timers).await;
        assert_clean(&reply, &format!("event {index}"));
        last = reply;
    }
    let checks = last["checks"].as_array().cloned().unwrap_or_default();
    assert_eq!(checks.len(), 1, "{last}");
    assert_eq!(checks[0]["turnId"], "t1", "{last}");
    assert_eq!(checks[0]["agentId"], "a1", "{last}");
    assert!(checks[0]["input"]["request"].is_array(), "{last}");
    let probe = merged_probe(&wire, &last);
    assert_eq!(probe["checks"], json!(["t1"]), "{probe}");
    (wire, probe)
}

/// The first `runtime:turns.changed` event (any cause) whose probe says that no finish check waits.
async fn check_ended_event(wire: &Wire, within: Duration) -> Option<Value> {
    let until = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < until {
        let found = wire.changed.lock().unwrap().iter().find(|e| e["reply"]["probe"]["checks"] == json!([])).cloned();
        if found.is_some() {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    None
}

async fn full_probe(wire: &Wire) -> Value {
    wire.client.request("runtime:turns.probe", json!({})).await["probe"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finish_check_that_never_answers_ends_at_its_deadline() {
    let started = tokio::time::Instant::now();
    let (wire, _) = waiting_check(400).await;
    let Some(event) = check_ended_event(&wire, Duration::from_secs(5)).await else {
        let stats = wire.client.request("runtime:turns.stats", json!({})).await;
        panic!("the deadline did not end the check: {stats} changed={:?}", wire.changed.lock().unwrap());
    };
    assert!(started.elapsed() >= Duration::from_millis(380), "ended after {:?}", started.elapsed());
    assert_eq!(event["reply"]["status"], "ok", "{event}");
    let probe = full_probe(&wire).await;
    assert_eq!(probe["checks"], json!([]), "{probe}");
    assert_eq!(probe["completing"], json!([]), "{probe}");
    assert!(probe["ended"].as_array().unwrap().iter().any(|t| t == "t1"), "{probe}");
    // The completion went on: the conversation of the ended turn was written and announced.
    let calls = wire.app.lock().unwrap().all.clone();
    assert!(calls.iter().any(|c| c == "hooks.conversationTurnEnded"), "{calls:?}");
    // The engine polled the check while it waited (the fake app said it may go on).
    let polls = calls.iter().filter(|c| *c == "planContinuation.waitsForCheck").count();
    assert!(polls >= 5, "only {polls} polls");
    // Each poll and the deadline are requests of their own, with their own request id: the app keeps one live snapshot
    // per request.
    // (The first poll runs in the app's request `e<n>` that started the check.)
    let contexts = wire.contexts.lock().unwrap().clone();
    let polled: Vec<&str> = contexts
        .iter()
        .filter(|(name, ctx)| name == "planContinuation.waitsForCheck" && !ctx.as_str().is_some_and(|c| c.starts_with('e')))
        .map(|(_, ctx)| ctx.as_str().unwrap_or_default())
        .collect();
    assert!(polled.len() + 1 >= polls && polled.iter().all(|ctx| ctx.starts_with("check-")), "{contexts:?}");
    let distinct: std::collections::HashSet<&str> = polled.iter().copied().collect();
    assert_eq!(distinct.len(), polled.len(), "{contexts:?}");
    let ended = contexts.iter().find(|(name, _)| name == "hooks.conversationTurnEnded").map(|(_, ctx)| ctx.clone());
    let ended = ended.and_then(|ctx| ctx.as_str().map(str::to_string)).unwrap_or_default();
    assert!(ended.starts_with("check-") && !distinct.contains(ended.as_str()), "{ended} {contexts:?}");
    let stats = wire.client.request("runtime:turns.stats", json!({})).await["result"].clone();
    assert_eq!(stats["checks"], 0, "{stats}");
    assert_eq!(stats["checksStarted"], 1, "{stats}");
    wire.stop.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answered_finish_check_ends_its_watch() {
    let (wire, _) = waiting_check(10_000).await;
    let reply = wire
        .client
        .request("runtime:turns.finishCheckDone", json!({ "turnId": "t1", "result": { "verdict": "done", "missing": [] } }))
        .await;
    assert_eq!(reply["status"], "ok", "{reply}");
    assert_eq!(reply["result"]["pending"], false, "{reply}");
    assert_eq!(merged_probe(&wire, &reply)["checks"], json!([]), "{reply}");
    let probe = full_probe(&wire).await;
    assert!(probe["ended"].as_array().unwrap().iter().any(|t| t == "t1"), "{probe}");
    assert_eq!(probe["completing"], json!([]), "{probe}");
    // The watch sees that the turn no longer waits at its next poll, and stops without an event.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let stats = wire.client.request("runtime:turns.stats", json!({})).await["result"].clone();
    assert_eq!(stats["checks"], 0, "{stats}");
    assert!(wire.changed.lock().unwrap().is_empty(), "{:?}", wire.changed.lock().unwrap());
    // A late answer for a turn that no longer waits changes nothing.
    let late = wire.client.request("runtime:turns.finishCheckDone", json!({ "turnId": "t1", "result": null })).await;
    assert_eq!(late["status"], "ok", "{late}");
    assert_eq!(late["result"]["pending"], false, "{late}");
    wire.stop.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disposed_engine_stops_its_check_watches() {
    let (wire, _) = waiting_check(10_000).await;
    let reply = wire.client.request("runtime:turns.dispose", json!({})).await;
    assert_eq!(reply["status"], "ok", "{reply}");
    let stats = wire.client.request("runtime:turns.stats", json!({})).await["result"].clone();
    assert_eq!(stats["checks"], 0, "{stats}");
    let polls = wire.app.lock().unwrap().all.len();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(wire.app.lock().unwrap().all.len(), polls, "no poll after dispose");
    wire.stop.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quiet_channel_turn_keeps_its_answers_when_asked() {
    let all = fixture();
    let scenario = scenario_named(&all, "quiet-channel-run");
    let wire = start(app_for(&all, scenario)).await;
    wire.client.request("runtime:turns.init", json!({ "home": "/home/tester", "nativePlan": false })).await;
    let mut timers = HashMap::new();
    let (_, started) = send_event(&wire, scenario, 0, &mut timers).await;
    assert_clean(&started, "turn/started");
    merged_probe(&wire, &started);
    let (method, reply) = send_event(&wire, scenario, 1, &mut timers).await;
    assert_eq!(method, "runtime:turns.requestNoUpdate");
    assert_clean(&reply, "requestNoUpdate");
    assert_eq!(reply["result"], scenario["events"][1]["result"], "{reply}");
    let probe = merged_probe(&wire, &reply);
    assert_eq!(probe["quietChannel"], json!(["t1"]), "{probe}");
    // The quiet-end timer of the channel run is armed in the engine.
    let stats = wire.client.request("runtime:turns.stats", json!({})).await["result"].clone();
    assert_eq!(stats["timers"], 1, "{stats}");
    let kept = wire.client.request("runtime:turns.keepChannelTurnAnswers", json!({ "turnId": "t1" })).await;
    assert_eq!(kept["status"], "ok", "{kept}");
    assert_eq!(merged_probe(&wire, &kept)["quietChannel"], json!([]), "{kept}");
    let bad = wire.client.request_raw("runtime:turns.requestNoUpdate", json!({ "agentId": "a1" })).await;
    assert!(bad["error"]["message"].as_str().unwrap().contains("threadId"), "{bad}");
    wire.stop.cancel();
}
