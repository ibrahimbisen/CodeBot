//! Replays the answers of the Electron code of the group `hostBorrow` (`host-borrow-service.ts`,
//! `ipc/host-borrow-handlers.ts`), recorded over fake services by `tests/ts/record-srv1b.ts`
//! (`tests/fixtures/host_borrow.json`), against [`HostBorrowService`] and its handlers over the same fakes: each
//! result or error (text and reference), the calls to the agent service, the requests to joined servers and the
//! sharing file after each step.
use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, TimeZone};
use codebot_app_services::{
    AgentService, AppServices, Decoder, HostService, RemoteRequestInit, RemoteServers, ServiceError,
};
use codebot_servers::host_borrow::{HostBorrowConfig, HostBorrowService, Member, contract, handlers};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

fn fixture() -> Value {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/host_borrow.json")).unwrap();
    serde_json::from_str(&lone_surrogates_replaced(&text)).unwrap()
}

/// The JSON text with each lone surrogate escape (`"\ud83d"`: JavaScript's `slice` cut a pair) as `�`, as the
/// Rust port gives it: a Rust string cannot hold a lone surrogate.
fn lone_surrogates_replaced(text: &str) -> String {
    fn unit(text: &str, at: usize) -> Option<u32> {
        let escape = text.get(at..at + 6)?;
        escape.starts_with("\\u").then(|| u32::from_str_radix(&escape[2..], 16).ok()).flatten()
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(offset) = text[at..].find('\\') {
        out.push_str(&text[at..at + offset]);
        at += offset;
        match unit(text, at) {
            Some(0xd800..=0xdbff) if matches!(unit(text, at + 6), Some(0xdc00..=0xdfff)) => {
                out.push_str(&text[at..at + 12]);
                at += 12;
            }
            Some(0xd800..=0xdfff) => {
                out.push_str("\\ufffd");
                at += 6;
            }
            Some(_) => {
                out.push_str(&text[at..at + 6]);
                at += 6;
            }
            None => {
                out.push_str(&text[at..at + 2]);
                at += 2;
            }
        }
    }
    out.push_str(&text[at..]);
    out
}

fn js(value: &Value) -> String {
    codebot_team::js::stringify(value)
}

#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<Value>>,
    requests: Mutex<Vec<Value>>,
}

impl Recorder {
    fn call(&self, value: Value) {
        self.calls.lock().unwrap().push(value);
    }
}

struct FakeAgents {
    world: Value,
    recorder: Arc<Recorder>,
}

#[async_trait]
impl AgentService for FakeAgents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.world["agents"].as_array().unwrap().clone())
    }

    async fn update_agent(
        &self,
        input: Value,
        initiating_agent_id: Option<&str>,
        queue_while_busy: bool,
    ) -> Result<Value, ServiceError> {
        self.recorder.call(json!({ "updateAgent": { "input": input, "initiating": initiating_agent_id, "queue": queue_while_busy } }));
        if input["agentId"] == self.world["updateFails"]["agent"] {
            return Err(ServiceError::new(self.world["updateFails"]["message"].as_str().unwrap()));
        }
        Ok(json!({ "id": input["agentId"] }))
    }

    async fn remove_provider_account(&self, provider: &str, account_id: &str) -> Result<Value, ServiceError> {
        self.recorder.call(json!({ "removeProviderAccount": { "provider": provider, "accountId": account_id } }));
        if account_id == self.world["removeFails"]["account"] {
            return Err(ServiceError::new(self.world["removeFails"]["message"].as_str().unwrap()));
        }
        Ok(json!({ "providers": [] }))
    }

    async fn working_agent_ids(&self) -> Result<Vec<String>, ServiceError> {
        Ok(self.world["working"].as_array().unwrap().iter().map(|id| id.as_str().unwrap().to_string()).collect())
    }

    async fn stop_turns(&self, agent_ids: Vec<String>) -> Result<u32, ServiceError> {
        self.recorder.call(json!({ "stopTurns": agent_ids }));
        Ok(agent_ids.len() as u32)
    }

    async fn person_account_rows(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.world["rows"].as_array().unwrap().clone())
    }

    async fn people_changed(&self) -> Result<(), ServiceError> {
        self.recorder.call(json!("peopleChanged"));
        Ok(())
    }
}

struct FakeHost {
    world: Value,
}

#[async_trait]
impl HostService for FakeHost {
    async fn team_server_id(&self) -> Option<String> {
        self.world["serverId"].as_str().map(str::to_string)
    }

    async fn team_members(&self) -> Vec<Value> {
        self.world["members"].as_array().unwrap().clone()
    }

    async fn agent_access_levels(&self, _server_id: &str) -> Value {
        self.world["levels"].clone()
    }
}

struct FakeServers {
    world: Value,
    recorder: Arc<Recorder>,
}

#[async_trait]
impl RemoteServers for FakeServers {
    async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        capability == "host-borrow-v1"
            && self.world["remote"]["capable"].as_array().unwrap().iter().any(|id| id == server_id)
    }

    async fn request_decoded(
        &self,
        server_id: &str,
        path: &str,
        init: RemoteRequestInit,
        decode: Decoder,
    ) -> Result<Value, ServiceError> {
        self.recorder.requests.lock().unwrap().push(json!({
            "serverId": server_id, "path": path, "method": init.method, "body": init.body, "timeoutMs": init.timeout_ms,
        }));
        let answer = self.world["remote"]["answers"].get(path).cloned().unwrap_or(Value::Null);
        decode(&answer).map_err(|_| {
            ServiceError::with_reference(codebot_app_services::servers::TEXT_UNSAFE_DATA, "code/protocol_error")
        })
    }
}

struct World {
    borrow: Arc<HostBorrowService>,
    services: AppServices,
    recorder: Arc<Recorder>,
    now_ms: Arc<AtomicI64>,
    idle: Arc<Mutex<Option<f64>>>,
    path: std::path::PathBuf,
    _folder: tempfile::TempDir,
}

fn utc(ms: i64) -> DateTime<FixedOffset> {
    FixedOffset::east_opt(0).unwrap().timestamp_millis_opt(ms).unwrap()
}

fn world(fixture: &Value, scenario: &Value) -> World {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(codebot_servers::host_borrow::HOST_BORROW_PREFERENCE_FILE);
    match scenario["initialFile"].as_str() {
        Some("<directory>") => std::fs::create_dir(&path).unwrap(),
        Some(text) => std::fs::write(&path, text).unwrap(),
        None => {}
    }
    let recorder = Arc::new(Recorder::default());
    let services = AppServices::not_ready();
    let world = fixture["world"].clone();
    services.install_agents(Arc::new(FakeAgents { world: world.clone(), recorder: Arc::clone(&recorder) }));
    services.install_host(Arc::new(FakeHost { world: world.clone() }));
    services.install_servers(Arc::new(FakeServers { world, recorder: Arc::clone(&recorder) }));
    let now_ms = Arc::new(AtomicI64::new(scenario["startMs"].as_i64().unwrap()));
    let idle = Arc::new(Mutex::new(None));
    let clock = Arc::clone(&now_ms);
    let seconds = Arc::clone(&idle);
    let borrow = HostBorrowService::new(HostBorrowConfig {
        path: path.clone(),
        services: services.clone(),
        idle_seconds: Arc::new(move || *seconds.lock().unwrap()),
        now: Some(Arc::new(move || utc(clock.load(Ordering::SeqCst)))),
    });
    World { borrow, services, recorder, now_ms, idle, path, _folder: folder }
}

fn member(value: &Value) -> Member {
    Member::new(value["id"].as_str().unwrap(), value["role"].as_str().unwrap())
}

fn str_arg(args: &Value, index: usize) -> &str {
    args[index].as_str().unwrap()
}

async fn source(borrow: &HostBorrowService, method: &str, args: &Value) -> Value {
    match method {
        "personOf" => json!(borrow.person_of(str_arg(args, 0)).await),
        "ownerOf" => json!(borrow.owner_of(str_arg(args, 0))),
        "fallback" => json!(borrow.fallback(str_arg(args, 0))),
        "hasOwnAccount" => json!(borrow.has_own_account(str_arg(args, 0), str_arg(args, 1)).await.unwrap()),
        "poolOn" => json!(borrow.pool_on(str_arg(args, 0), str_arg(args, 1))),
        "rule" => borrow.rule(args[0].as_str(), str_arg(args, 1)),
        "mayStart" => json!(borrow.may_start(str_arg(args, 0)).await),
        "pendingOwner" => json!(borrow.pending_owner(str_arg(args, 0))),
        "claimNew" => {
            borrow.claim_new(str_arg(args, 0), str_arg(args, 1), str_arg(args, 2));
            Value::Null
        }
        other => panic!("unknown source method {other}"),
    }
}

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
}

async fn run_step(world: &World, step: &Value) -> Value {
    let op = step["op"].as_str().unwrap();
    match op {
        "ipc" => {
            let channel = step["channel"].as_str().unwrap();
            match handlers::answer(&world.services, &world.borrow, channel, &step["payload"]).await {
                Ok(result) => json!({ "result": result }),
                Err(error) => json!({ "error": {
                    "message": error.message,
                    "reference": error.data.as_ref().and_then(|data| data.get("reference")).cloned().unwrap_or(Value::Null),
                } }),
            }
        }
        "clock" => {
            world.now_ms.store(step["nowMs"].as_i64().unwrap(), Ordering::SeqCst);
            Value::Null
        }
        "idle" => {
            *world.idle.lock().unwrap() = step["seconds"].as_f64();
            Value::Null
        }
        "tick" => {
            world.borrow.tick().await;
            Value::Null
        }
        "beginSignIn" => {
            world.borrow.begin_sign_in(step["memberId"].as_str().unwrap(), step["provider"].as_str().unwrap());
            Value::Null
        }
        "endSignIn" => {
            world.borrow.end_sign_in(step["memberId"].as_str().unwrap());
            Value::Null
        }
        "source" => json!({ "result": source(&world.borrow, step["method"].as_str().unwrap(), &step["args"]).await }),
        "status" => json!({ "result": world.borrow.status(&member(&step["member"])).await.unwrap() }),
        "borrowableFor" => {
            let state = world.borrow.borrowable_for(step["memberId"].as_str().unwrap()).await;
            json!({ "result": { "borrowable": state.borrowable, "reason": state.reason } })
        }
        "setPool" => {
            let input = contract::parse_pool_input(&step["input"]).unwrap();
            match world.borrow.set_pool(&member(&step["member"]), &input).await {
                Ok(result) => json!({ "result": result }),
                Err(_) => json!({ "error": true }),
            }
        }
        "removeAccount" => {
            let outcome = world
                .borrow
                .remove_account(&member(&step["member"]), step["provider"].as_str().unwrap(), step["accountId"].as_str().unwrap())
                .await;
            match outcome {
                Ok(result) => json!({ "result": result }),
                Err(_) => json!({ "error": true }),
            }
        }
        other => panic!("unknown step {other}"),
    }
}

#[tokio::test]
async fn host_borrow_matches_the_recorded_electron_answers() {
    let fixture = fixture();
    let mut checked = 0;
    for scenario in fixture["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let world = world(&fixture, scenario);
        let loaded = world.borrow.load();
        assert_eq!(loaded.is_err(), !scenario["loadError"].is_null(), "{name}: load");
        if let (Err(failure), Some(reference)) = (&loaded, scenario["loadError"]["reference"].as_str()) {
            let reference = if cfg!(windows) { reference.replace("EISDIR", "EACCES") } else { reference.to_owned() };
            assert_eq!(failure.reference(), Some(reference), "{name}: load reference");
        }
        for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            world.recorder.calls.lock().unwrap().clear();
            world.recorder.requests.lock().unwrap().clear();
            let outcome = run_step(&world, step).await;
            settle().await;
            let label = format!("{name} step {index} {}", js(step).chars().take(160).collect::<String>());
            assert_eq!(js(&outcome), js(&step["outcome"]), "{label}: outcome");
            assert_eq!(js(&json!(*world.recorder.calls.lock().unwrap())), js(&step["calls"]), "{label}: calls");
            assert_eq!(js(&json!(*world.recorder.requests.lock().unwrap())), js(&step["requests"]), "{label}: requests");
            let file = std::fs::read_to_string(&world.path).ok();
            assert_eq!(file.as_deref(), step["file"].as_str(), "{label}: file");
            checked += 1;
        }
        world.borrow.close();
    }
    assert!(checked > 90, "only {checked} steps");
}

#[test]
fn the_decoders_of_the_hosts_answers_match_the_contract() {
    let fixture = fixture();
    let cases = fixture["decoders"].as_array().unwrap();
    assert!(cases.len() >= 20);
    for case in cases {
        let decode = match case["decoder"].as_str().unwrap() {
            "status" => contract::decode_status,
            "overview" => contract::decode_overview,
            "stop" => contract::decode_stop_result,
            other => panic!("unknown decoder {other}"),
        };
        let input = case.get("input").cloned().unwrap_or(Value::Null);
        match decode(&input) {
            Ok(result) => assert_eq!(js(&result), js(&case["result"]), "{}", js(case)),
            Err(error) => assert_eq!(Some(error.as_str()), case["error"].as_str(), "{}", js(case)),
        }
    }
}

#[tokio::test]
async fn the_check_runs_every_thirty_seconds_after_load_and_stops_at_close() {
    tokio::time::pause();
    let fixture = fixture();
    let scenario = json!({ "initialFile": null, "startMs": 0 });
    let world = world(&fixture, &scenario);
    world.borrow.load().unwrap();
    assert!(world.borrow.source_active());
    tokio::time::sleep(std::time::Duration::from_millis(29_999)).await;
    assert!(world.recorder.calls.lock().unwrap().is_empty());
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    settle().await;
    let first = world.recorder.calls.lock().unwrap().clone();
    assert_eq!(first.first(), Some(&json!("peopleChanged")), "{first:?}");
    world.borrow.close();
    assert!(!world.borrow.source_active());
    world.recorder.calls.lock().unwrap().clear();
    tokio::time::sleep(std::time::Duration::from_secs(120)).await;
    settle().await;
    assert!(world.recorder.calls.lock().unwrap().is_empty());
}
