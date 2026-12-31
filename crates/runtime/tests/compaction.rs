//! Replays `tests/fixtures/compaction.json`: random traces of the real `ContextCompaction` (`tools/record-compaction.ts`)
//! under a fake clock. The Rust runner gets the same ops with scripted fakes for the provider client, `loadSession` and
//! `rotateSession`; after every op its hook calls, return value, synchronous reads and pending timers must equal the recording.
use codebot_runtime::agent_client::{ClientError, ContextCompaction as Mode};
use codebot_runtime::compaction_runner::{
    CompactionHost, CompactionNotice, CompactionOptions, CompactionRunner,
};
use codebot_runtime::context_budget::{CompactionStatus, TokenComparison};
use codebot_runtime::provider_request::{BoxFuture, ClientId, ProviderDirectory, ProviderRequest};
use codebot_runtime::service_clock::ManualClock;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

fn fixture() -> Value {
    let path = format!(
        "{}/tests/fixtures/compaction.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}")))
        .expect("json")
}

fn text(v: &Value, key: &str) -> String {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing {key} in {v}"))
        .to_string()
}

fn opt_text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

struct Pending {
    kind: &'static str,
    n: u64,
    tx: oneshot::Sender<Result<Value, String>>,
}

#[derive(Clone)]
struct Modes {
    load: String,
    req: String,
    interrupt: String,
    rotate: String,
}

struct World {
    log: Mutex<Vec<Value>>,
    modes: Mutex<Modes>,
    counts: Mutex<[u64; 3]>,
    pending: Mutex<Vec<Pending>>,
    stopping: AtomicBool,
    ready: AtomicBool,
    rotates: bool,
    ids: AtomicU64,
}

impl World {
    fn push(&self, entry: Value) {
        self.log.lock().unwrap().push(entry);
    }

    fn count(&self, index: usize) -> u64 {
        let mut counts = self.counts.lock().unwrap();
        counts[index] += 1;
        counts[index]
    }

    fn wait(&self, kind: &'static str, n: u64) -> oneshot::Receiver<Result<Value, String>> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().push(Pending { kind, n, tx });
        rx
    }

    fn take_log(&self) -> Vec<Value> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
}

struct FakeClient {
    id: u64,
    name: String,
    provider: String,
    mode: Option<Mode>,
    on_demand: bool,
    ttl: Option<u64>,
    world: Arc<World>,
}

impl ProviderRequest for FakeClient {
    fn client_id(&self) -> ClientId {
        ClientId(self.id)
    }
    fn provider(&self) -> &str {
        &self.provider
    }
    fn context_compaction(&self) -> Option<Mode> {
        self.mode
    }
    fn compacts_on_demand(&self) -> bool {
        self.on_demand
    }
    fn prompt_cache_ttl_ms(&self, _thread: &str) -> Option<u64> {
        self.ttl
    }
    fn request<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        timeout: Option<Duration>,
    ) -> BoxFuture<'a, Result<Value, ClientError>> {
        let n = self.world.count(1);
        self.world.push(json!({
            "h": "req", "n": n, "client": self.name, "method": method, "params": params,
            "timeoutMs": timeout.map_or(Value::Null, |d| json!(d.as_millis() as u64)),
        }));
        let modes = self.world.modes.lock().unwrap().clone();
        let how = if method == "turn/interrupt" {
            modes.interrupt
        } else {
            modes.req
        };
        match how.as_str() {
            "ok" => Box::pin(async { Ok(json!({})) }),
            "fail" => Box::pin(async { Err(ClientError::Other("request failed".into())) }),
            _ => {
                let rx = self.world.wait("req", n);
                Box::pin(async move {
                    match rx.await {
                        Ok(Ok(value)) => Ok(value),
                        Ok(Err(cause)) => Err(ClientError::Other(cause)),
                        Err(_) => Err(ClientError::Other("dropped".into())),
                    }
                })
            }
        }
    }
}

struct Host {
    world: Arc<World>,
}

impl CompactionHost for Host {
    fn emit_error(&self, notice: CompactionNotice) {
        let context = notice.context.map_or(
            Value::Null,
            |c| json!({ "provider": c.provider, "turnId": c.turn_id, "severity": c.severity }),
        );
        self.world.push(json!({ "h": "emit", "code": notice.code, "text": notice.text, "agentId": notice.agent_id, "context": context }));
    }
    fn schedule_drain(&self, agent_id: &str) {
        self.world
            .push(json!({ "h": "drain", "agentId": agent_id }));
    }
    fn changed(&self) {
        self.world.push(json!({ "h": "changed" }));
    }
    fn compacted(&self, thread_id: &str) {
        self.world
            .push(json!({ "h": "compacted", "threadId": thread_id }));
    }
    fn compact_before_cache_expiry(&self, agent_id: &str, thread_id: &str) {
        self.world
            .push(json!({ "h": "cacheStart", "agentId": agent_id, "threadId": thread_id }));
    }
    fn is_stopping(&self) -> bool {
        self.world.stopping.load(Ordering::SeqCst)
    }
    fn rotates_session(&self, _agent_id: &str, _thread_id: &str) -> bool {
        self.world.rotates
    }
    fn working_directory(&self, agent_id: &str) -> Option<String> {
        Some(format!("/w/{agent_id}"))
    }
    fn new_compaction_id(&self) -> String {
        format!("id-{}", self.world.ids.fetch_add(1, Ordering::SeqCst) + 1)
    }
    fn load_session<'a>(
        &'a self,
        agent_id: &'a str,
        client: &'a dyn ProviderRequest,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        let n = self.world.count(0);
        let name = client.provider().trim_start_matches("p-").to_string();
        self.world.push(json!({ "h": "load", "n": n, "agentId": agent_id, "threadId": thread_id, "client": name }));
        let how = self.world.modes.lock().unwrap().load.clone();
        match how.as_str() {
            "ok" => Box::pin(async { Ok(true) }),
            "false" => Box::pin(async { Ok(false) }),
            "fail" => Box::pin(async { Err("load failed".to_string()) }),
            _ => {
                let rx = self.world.wait("load", n);
                Box::pin(async move {
                    match rx.await {
                        Ok(Ok(value)) => Ok(value.as_bool().unwrap_or(false)),
                        Ok(Err(cause)) => Err(cause),
                        Err(_) => Err("dropped".to_string()),
                    }
                })
            }
        }
    }
    fn rotate_session<'a>(
        &'a self,
        agent_id: &'a str,
        client: &'a dyn ProviderRequest,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        let n = self.world.count(2);
        let name = client.provider().trim_start_matches("p-").to_string();
        self.world.push(json!({ "h": "rotate", "n": n, "agentId": agent_id, "threadId": thread_id, "client": name }));
        let how = self.world.modes.lock().unwrap().rotate.clone();
        let next = format!("{thread_id}-r{n}");
        match how.as_str() {
            "ok" => Box::pin(async move { Ok(Some(next)) }),
            "null" => Box::pin(async { Ok(None) }),
            "fail" => Box::pin(async { Err("rotate failed".to_string()) }),
            _ => {
                let rx = self.world.wait("rotate", n);
                Box::pin(async move {
                    match rx.await {
                        Ok(Ok(value)) => Ok(value.as_str().map(str::to_string)),
                        Ok(Err(cause)) => Err(cause),
                        Err(_) => Err("dropped".to_string()),
                    }
                })
            }
        }
    }
}

struct Directory {
    clients: HashMap<String, Arc<FakeClient>>,
    world: Arc<World>,
}

impl ProviderDirectory for Directory {
    fn client_for_agent(&self, agent_id: &str) -> Option<Arc<dyn ProviderRequest>> {
        self.clients
            .get(agent_id)
            .map(|c| c.clone() as Arc<dyn ProviderRequest>)
    }
    fn is_ready(&self) -> bool {
        self.world.ready.load(Ordering::SeqCst)
    }
}

fn mode_of(v: &Value) -> Option<Mode> {
    match v.as_str() {
        Some("events") => Some(Mode::Events),
        Some("request") => Some(Mode::Request),
        Some("native") => Some(Mode::Native),
        Some("handoff") => Some(Mode::Handoff),
        Some("unsupported") => Some(Mode::Unsupported),
        _ => None,
    }
}

fn modes_of(v: &Value) -> Modes {
    Modes {
        load: text(v, "load"),
        req: text(v, "req"),
        interrupt: text(v, "interrupt"),
        rotate: text(v, "rotate"),
    }
}

async fn flush() {
    for _ in 0..40 {
        tokio::task::yield_now().await;
    }
}

/// The same questions the recorder asks after every op. `shape` is the last recorded answer (it names the threads).
fn queries(
    runner: &CompactionRunner,
    clock: &ManualClock,
    shape: &Value,
    alias: &mut HashMap<String, String>,
) -> Value {
    use codebot_runtime::service_clock::Clock;
    let now = clock.now_ms();
    let mut threads = serde_json::Map::new();
    for (thread, entry) in shape["threads"].as_object().unwrap() {
        let agent = text(entry, "agentId");
        let snap = runner.context_state(&agent, thread).map(|s| {
            let compaction = s.compaction.as_ref().map_or(Value::Null, |c| {
                let mut j = c.to_json();
                let next = format!("c{}", alias.len() + 1);
                let name = alias.entry(c.id.clone()).or_insert(next).clone();
                j["id"] = json!(name);
                j
            });
            json!({ "usage": s.usage.as_ref().map_or(Value::Null, |u| u.to_json()), "compaction": compaction })
        });
        let turns: Vec<bool> = ["u1", "u2"]
            .iter()
            .map(|t| runner.is_compaction_turn(thread, t))
            .collect();
        threads.insert(thread.clone(), json!({ "agentId": agent, "requested": runner.requested(thread), "turns": turns, "percent": runner.used_percent(thread), "snap": snap }));
    }
    let mut agents = serde_json::Map::new();
    for (agent, _) in shape["agents"].as_object().unwrap() {
        agents.insert(
            agent.clone(),
            json!({ "held": runner.held_threads(agent), "mayDrain": runner.may_drain(agent) }),
        );
    }
    let timers: Vec<Value> = runner
        .timer_dues()
        .into_iter()
        .map(|d| json!((d - now) as i64))
        .collect();
    let cache = runner
        .cache_next_due()
        .map_or(Value::Null, |d| json!((d - now) as i64));
    json!({ "threads": threads, "agents": agents, "timers": timers, "cache": cache })
}

#[tokio::test]
async fn traces_match_ts_under_fake_clock() {
    use codebot_runtime::service_clock::Clock;
    let all = fixture();
    let (mut ops_checked, mut logs_checked) = (0usize, 0usize);
    for trace in all["traces"].as_array().unwrap() {
        let seed = trace["seed"].clone();
        let config = &trace["config"];
        let world = Arc::new(World {
            log: Mutex::new(Vec::new()),
            modes: Mutex::new(modes_of(&config["modes"])),
            counts: Mutex::new([0; 3]),
            pending: Mutex::new(Vec::new()),
            stopping: AtomicBool::new(false),
            ready: AtomicBool::new(true),
            rotates: config["rotates"].as_bool().unwrap(),
            ids: AtomicU64::new(0),
        });
        let ttl = config["cacheTtl"].as_u64();
        let mut by_name: HashMap<String, Arc<FakeClient>> = HashMap::new();
        let mut clients = HashMap::new();
        for entry in config["clients"].as_array().unwrap() {
            let name = text(entry, "name");
            let client = by_name
                .entry(name.clone())
                .or_insert_with(|| {
                    Arc::new(FakeClient {
                        id: name.trim_start_matches('c').parse().unwrap(),
                        name: name.clone(),
                        provider: text(entry, "provider"),
                        mode: mode_of(&entry["mode"]),
                        on_demand: entry["compactsOnDemand"].as_bool().unwrap_or(false),
                        ttl,
                        world: world.clone(),
                    })
                })
                .clone();
            clients.insert(text(entry, "agentId"), client);
        }
        let clock = Arc::new(ManualClock::new(trace["first"]["now"].as_f64().unwrap()));
        let host = Arc::new(Host {
            world: world.clone(),
        });
        let directory = Arc::new(Directory {
            clients: clients.clone(),
            world: world.clone(),
        });
        let options = CompactionOptions {
            timeout_ms: trace["options"]["timeoutMs"].as_f64(),
            cache_expiry_delay_ms: trace["options"]["cacheExpiryDelayMs"].as_f64(),
            usage_change_delay_ms: None,
        };
        let runner = CompactionRunner::new(host, directory, clock.clone(), options);
        let mut shape = trace["first"]["queries"].clone();
        let mut alias = HashMap::new();
        assert_eq!(
            queries(&runner, &clock, &shape, &mut alias),
            shape,
            "seed {seed}: start"
        );
        let mut forks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
        for (n, op) in trace["ops"].as_array().unwrap().iter().enumerate() {
            let kind = op["op"].as_str().unwrap();
            let at = format!("seed {seed} op {n} {kind}");
            let thread = opt_text(op, "threadId").unwrap_or_default();
            let agent = opt_text(op, "agentId").unwrap_or_default();
            let mut ret = Value::Null;
            match kind {
                "updateBudget" => {
                    runner.update_budget(&thread, &op["params"], op["agentId"].as_str())
                }
                "observeUsage" => runner.observe_usage(
                    &thread,
                    op["used"].as_f64().unwrap(),
                    op["window"].as_f64().unwrap(),
                    op["nativeManaged"].as_bool().unwrap(),
                    op["autoCompactAt"].as_f64(),
                    op["estimated"].as_bool().unwrap(),
                    Some(op["categories"].clone()).filter(|c| !c.is_null()),
                ),
                "observeCompaction" => {
                    let status = match op["status"].as_str().unwrap() {
                        "running" => CompactionStatus::Running,
                        "completed" => CompactionStatus::Completed,
                        _ => CompactionStatus::Failed,
                    };
                    let comparison = if op["comparison"] == "none" {
                        TokenComparison::None
                    } else {
                        TokenComparison::Context
                    };
                    runner.observe_compaction(&thread, status, comparison);
                }
                "abandonCompaction" => runner.abandon_compaction(&thread),
                "beginTurn" => runner.begin_turn(&thread),
                "threadIdle" => runner.thread_idle(&agent, &thread, &*clients[&agent]),
                "retrying" => ret = json!(runner.retrying(&thread)),
                "expectInput" => runner.expect_input(&thread, op["characters"].as_f64().unwrap()),
                "repeatsCompaction" => ret = json!(runner.repeats_compaction(&thread)),
                "reserve" => {
                    ret = json!(runner.reserve(
                        &agent,
                        &thread,
                        op["manual"].as_bool().unwrap(),
                        op["turnId"].as_str(),
                        op["reason"].as_str()
                    ))
                }
                "dropReservation" => {
                    runner.drop_reservation(&agent, &thread, op["turnId"].as_str().unwrap())
                }
                "request" => {
                    let runner = runner.clone();
                    forks.push(tokio::spawn(async move {
                        runner.request(&agent, &thread).await
                    }));
                }
                "interruptRequest" => forks[op["index"].as_u64().unwrap() as usize].abort(),
                "claimTurn" => {
                    ret = json!(runner.claim_turn(&agent, &thread, op["turnId"].as_str().unwrap()))
                }
                "providerRetried" => {
                    ret = json!(runner.provider_retried(
                        &agent,
                        &thread,
                        op["turnId"].as_str().unwrap()
                    ))
                }
                "markCompacted" => runner.mark_compacted(&thread),
                "finish" => runner.finish(&agent, &thread, op["status"] == "completed"),
                "forgetThread" => runner.forget_thread(&thread),
                "endThread" => runner.end_thread(&thread),
                "forgetAgent" => runner.forget_agent(&agent),
                "holdForRefusal" => runner.hold_for_refusal(&agent, &thread, &*clients[&agent]),
                "threadTurnEnded" => runner.thread_turn_ended(&thread),
                "clientEnded" => runner.client_ended(ClientId(
                    text(op, "client").trim_start_matches('c').parse().unwrap(),
                )),
                "dispose" => runner.dispose(),
                "advance" => {
                    let target = op["to"].as_f64().unwrap();
                    let mut guard = 0;
                    while let Some(due) = runner.next_due().filter(|due| *due <= target) {
                        clock.set(clock.now_ms().max(due));
                        assert!(
                            runner.fire_one_due(),
                            "{at}: a timer is due but did not fire"
                        );
                        flush().await;
                        guard += 1;
                        assert!(guard < 10_000, "{at}: timers keep firing");
                    }
                    clock.set(target);
                }
                "resolve" => {
                    let kind_name = op["kind"].as_str().unwrap();
                    let number = op["n"].as_u64().unwrap();
                    let entry = {
                        let mut pending = world.pending.lock().unwrap();
                        let index = pending
                            .iter()
                            .position(|p| p.kind == kind_name && p.n == number)
                            .unwrap_or_else(|| panic!("{at}: nothing pending"));
                        pending.remove(index)
                    };
                    let answer = if op["fail"].as_bool().unwrap() {
                        Err(format!("{kind_name} failed"))
                    } else {
                        Ok(op["value"].clone())
                    };
                    let _ = entry.tx.send(answer);
                }
                "setModes" => *world.modes.lock().unwrap() = modes_of(&op["modes"]),
                "stopping" => world
                    .stopping
                    .store(op["stopping"].as_bool().unwrap(), Ordering::SeqCst),
                "ready" => world
                    .ready
                    .store(op["ready"].as_bool().unwrap(), Ordering::SeqCst),
                other => panic!("unknown op {other}"),
            }
            flush().await;
            let log = world.take_log();
            assert_eq!(Value::Array(log.clone()), op["log"], "{at}: hook calls");
            assert_eq!(ret, op["ret"], "{at}: return value");
            assert_eq!(clock.now_ms(), op["after"].as_f64().unwrap(), "{at}: clock");
            if let Some(q) = op.get("queries") {
                shape = q.clone();
            }
            let mut sorted_shape = shape.clone();
            for (_, agent) in sorted_shape["agents"].as_object_mut().unwrap() {
                agent["held"]
                    .as_array_mut()
                    .unwrap()
                    .sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            }
            assert_eq!(
                queries(&runner, &clock, &shape, &mut alias),
                sorted_shape,
                "{at}: reads and timers"
            );
            ops_checked += 1;
            logs_checked += log.len();
        }
    }
    assert!(ops_checked > 2_500, "{ops_checked}");
    assert!(logs_checked > 1_000, "{logs_checked}");
}

fn simple_world() -> Arc<World> {
    Arc::new(World {
        log: Mutex::new(Vec::new()),
        modes: Mutex::new(Modes {
            load: "ok".into(),
            req: "ok".into(),
            interrupt: "ok".into(),
            rotate: "ok".into(),
        }),
        counts: Mutex::new([0; 3]),
        pending: Mutex::new(Vec::new()),
        stopping: AtomicBool::new(false),
        ready: AtomicBool::new(true),
        rotates: true,
        ids: AtomicU64::new(0),
    })
}

fn codes(log: &[Value]) -> Vec<String> {
    log.iter()
        .map(|e| match e["h"].as_str().unwrap() {
            "emit" => format!("emit:{}", e["code"].as_str().unwrap()),
            "req" => format!("req:{}", e["method"].as_str().unwrap()),
            other => other.to_string(),
        })
        .collect()
}

/// The service body (`run`) with the real pump: the deadline fires after the run timeout, the stop request goes out, and the
/// grace timer abandons the compaction when the provider does not end the turn. Time is tokio's paused time.
#[tokio::test(start_paused = true)]
async fn pump_fires_deadline_and_grace_on_tokio_time() {
    use tokio_util::sync::CancellationToken;
    let world = simple_world();
    let client = Arc::new(FakeClient {
        id: 1,
        name: "c1".into(),
        provider: "p-c1".into(),
        mode: Some(Mode::Events),
        on_demand: false,
        ttl: None,
        world: world.clone(),
    });
    let mut clients = HashMap::new();
    clients.insert("a1".to_string(), client.clone());
    let directory = Arc::new(Directory {
        clients,
        world: world.clone(),
    });
    let runner = CompactionRunner::new(
        Arc::new(Host {
            world: world.clone(),
        }),
        directory,
        Arc::new(codebot_runtime::service_clock::TokioClock::new()),
        CompactionOptions::default(),
    );
    let cancel = CancellationToken::new();
    let pump = tokio::spawn({
        let runner = runner.clone();
        let cancel = cancel.clone();
        async move { runner.run(cancel).await }
    });
    runner.update_budget("t1", &json!({ "tokenUsage": { "last": { "totalTokens": 150_000 }, "modelContextWindow": 200_000 } }), Some("a1"));
    assert!(runner.reserve("a1", "t1", false, Some("u1"), None));
    runner.request("a1", "t1").await;
    assert!(runner.claim_turn("a1", "t1", "u1"));
    assert!(runner.is_compaction_turn("t1", "u1"));
    world.take_log();
    // the run timeout is ten times the 120 s compaction timeout
    tokio::time::advance(Duration::from_millis(1_199_000)).await;
    flush().await;
    assert!(world.take_log().is_empty(), "nothing before the deadline");
    tokio::time::advance(Duration::from_millis(2_000)).await;
    flush().await;
    assert_eq!(
        codes(&world.take_log()),
        vec!["emit:context_compaction_timeout", "req:turn/interrupt"]
    );
    assert!(
        runner.requested("t1"),
        "the provider has the grace time to end the turn"
    );
    // the provider answers the interrupt but never ends the turn: after the grace time (30 s) the runner gives up
    tokio::time::advance(Duration::from_millis(31_000)).await;
    flush().await;
    let log = codes(&world.take_log());
    assert!(log.contains(&"drain".to_string()), "{log:?}");
    assert!(!runner.requested("t1"));
    assert!(runner.may_drain("a1"));
    cancel.cancel();
    pump.await.unwrap();
}

/// Aborting a `request` that waits for the provider runs the interrupt clean up of the TS fiber.
#[tokio::test(start_paused = true)]
async fn aborted_request_releases_the_reservation() {
    let world = simple_world();
    world.modes.lock().unwrap().load = "pending".into();
    let client = Arc::new(FakeClient {
        id: 1,
        name: "c1".into(),
        provider: "p-c1".into(),
        mode: Some(Mode::Events),
        on_demand: false,
        ttl: None,
        world: world.clone(),
    });
    let mut clients = HashMap::new();
    clients.insert("a1".to_string(), client);
    let directory = Arc::new(Directory {
        clients,
        world: world.clone(),
    });
    let runner = CompactionRunner::new(
        Arc::new(Host {
            world: world.clone(),
        }),
        directory,
        Arc::new(ManualClock::new(1_000.0)),
        CompactionOptions::default(),
    );
    assert!(runner.reserve("a1", "t1", true, None, None));
    let task = tokio::spawn({
        let runner = runner.clone();
        async move { runner.request("a1", "t1").await }
    });
    flush().await;
    assert!(runner.requested("t1"));
    world.take_log();
    task.abort();
    flush().await;
    assert_eq!(codes(&world.take_log()), vec!["changed", "drain"]);
    assert!(!runner.requested("t1"));
}

#[tokio::test(start_paused = true)]
async fn many_token_counts_make_one_status_change() {
    use tokio_util::sync::CancellationToken;
    let world = simple_world();
    let directory = Arc::new(Directory { clients: HashMap::new(), world: world.clone() });
    let runner = CompactionRunner::new(
        Arc::new(Host { world: world.clone() }),
        directory,
        Arc::new(codebot_runtime::service_clock::TokioClock::new()),
        CompactionOptions { usage_change_delay_ms: Some(5_000.0), ..CompactionOptions::default() },
    );
    let cancel = CancellationToken::new();
    let pump = tokio::spawn({
        let runner = runner.clone();
        let cancel = cancel.clone();
        async move { runner.run(cancel).await }
    });
    let changes = |log: Vec<Value>| codes(&log).iter().filter(|code| *code == "changed").count();
    for count in 0..20 {
        let usage = json!({ "tokenUsage": { "last": { "totalTokens": 10_000 + count }, "modelContextWindow": 200_000 } });
        runner.update_budget("t1", &usage, Some("a1"));
        tokio::time::advance(Duration::from_millis(100)).await;
        flush().await;
    }
    assert_eq!(changes(world.take_log()), 0);
    tokio::time::advance(Duration::from_millis(3_100)).await;
    flush().await;
    assert_eq!(changes(world.take_log()), 1);
    cancel.cancel();
    pump.await.unwrap();
}

/// Claude manages its own compaction (`native`): `/compact` of a person reaches it, the automatic path does not.
#[tokio::test(start_paused = true)]
async fn a_person_can_compact_a_provider_that_manages_its_own_compaction() {
    let world = simple_world();
    let client = Arc::new(FakeClient {
        id: 1,
        name: "c1".into(),
        provider: "claude".into(),
        mode: Some(Mode::Native),
        on_demand: true,
        ttl: None,
        world: world.clone(),
    });
    let mut clients = HashMap::new();
    clients.insert("a1".to_string(), client);
    let directory = Arc::new(Directory {
        clients,
        world: world.clone(),
    });
    let runner = CompactionRunner::new(
        Arc::new(Host {
            world: world.clone(),
        }),
        directory,
        Arc::new(ManualClock::new(1_000.0)),
        CompactionOptions::default(),
    );
    assert!(!runner.reserve("a1", "t1", false, None, None));
    assert!(!runner.reserve("a1", "t1", true, None, None));
    assert!(runner.reserve_manual("a1", "t1"));
    runner.request("a1", "t1").await;
    assert!(codes(&world.take_log()).contains(&"req:thread/compact/start".to_string()));
}
