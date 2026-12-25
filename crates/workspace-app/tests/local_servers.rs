//! Replays `tests/fixtures/local-servers.json` (recorded from the real TypeScript `LocalServers` and its IPC handlers
//! by `tools/record-local-servers.test.ts`) against the Rust port: the same steps on fake children and fake ports, with
//! paused time; every effect, result and list file must be the same.
use base64::Engine;
use codebot_team_webrtc::relay::RelayAddress;
use codebot_workspace_app::local_servers::{self, service::*};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

type Log = Arc<Mutex<Vec<Value>>>;

struct Config {
    account_id: Option<String>,
    register_fails: bool,
    members_fail: bool,
    remove_fails: bool,
    attach_fails: u32,
    term_exits: bool,
    request_fails: bool,
    trash_hangs: bool,
    pages: Option<RelayAddress>,
}

struct World {
    log: Log,
    config: Mutex<Config>,
    children: Mutex<Vec<Arc<FakeChild>>>,
    uuids: AtomicUsize,
    secrets: AtomicU8,
    /// The values given to `registerSecretValue` (not part of the recorded trace).
    registered: Mutex<Vec<String>>,
    start_ms: i64,
    started: tokio::time::Instant,
}

impl World {
    fn push(&self, value: Value) {
        self.log.lock().unwrap().push(value);
    }
    fn config(&self) -> std::sync::MutexGuard<'_, Config> {
        self.config.lock().unwrap()
    }
}

struct Port(Arc<World>);

fn ready<T: Send + 'static>(value: T) -> Fut<'static, T> {
    Box::pin(async move { value })
}

impl ServersPort for Port {
    fn set_this_computer_servers(&self, server_ids: Vec<String>) {
        self.0.push(json!({ "setThisComputerServers": server_ids }));
    }
    fn set_registered_this_computer_servers(&self, server_ids: Vec<String>) {
        self.0.push(json!({ "setRegisteredThisComputerServers": server_ids }));
    }
    fn attach_local_server(&self, input: Value) -> Fut<'_, Result<Value, String>> {
        self.0.push(json!({ "attach": input }));
        let mut config = self.0.config();
        if config.attach_fails > 0 {
            config.attach_fails -= 1;
            return ready(Err("attach failed".to_owned()));
        }
        ready(Ok(json!({ "id": input["serverId"], "thisComputer": true })))
    }
    fn detach_local_server(&self, server_id: String, forget: bool) -> Fut<'_, Result<(), String>> {
        self.0.push(json!({ "detach": [server_id, forget] }));
        ready(Ok(()))
    }
}

impl AccountPort for Port {
    fn account_id(&self) -> Fut<'_, Option<String>> {
        ready(self.0.config().account_id.clone())
    }
    fn register(&self, input: Value) -> Fut<'_, Result<(), String>> {
        self.0.push(json!({ "register": input }));
        ready(if self.0.config().register_fails { Err("register failed".to_owned()) } else { Ok(()) })
    }
    fn credential(&self, host_id: String) -> Fut<'_, Option<String>> {
        self.0.push(json!({ "credential": host_id }));
        ready(Some(format!("token-{host_id}")))
    }
    fn list_members(&self, host_id: String) -> Fut<'_, Result<Vec<Value>, String>> {
        self.0.push(json!({ "listMembers": host_id }));
        ready(if self.0.config().members_fail {
            Err("members failed".to_owned())
        } else {
            Ok(vec![json!({ "membershipId": "m1", "role": "owner" })])
        })
    }
    fn remove(&self, host_id: String) -> Fut<'_, Result<(), String>> {
        self.0.push(json!({ "remove": host_id }));
        ready(if self.0.config().remove_fails { Err("remove failed".to_owned()) } else { Ok(()) })
    }
    fn api_origin(&self) -> Fut<'_, String> {
        ready("https://api.example.test".to_owned())
    }
    fn request_authorized(&self, path: String, init: Value) -> Fut<'_, Result<Value, String>> {
        self.0.push(json!({ "requestAuthorized": { "path": path, "init": init } }));
        ready(if self.0.config().request_fails {
            Err("request failed".to_owned())
        } else {
            Ok(json!({ "answered": path }))
        })
    }
    fn download_authorized(&self, path: String) -> Fut<'_, Result<Vec<u8>, String>> {
        self.0.push(json!({ "downloadAuthorized": path }));
        ready(if self.0.config().request_fails {
            Err("download failed".to_owned())
        } else {
            Ok(format!("bytes of {path}").into_bytes())
        })
    }
}

impl CipherPort for Port {
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, String> {
        Ok(format!("enc:{plain}").into_bytes())
    }
    fn decrypt(&self, bytes: &[u8]) -> Result<String, String> {
        let text = String::from_utf8_lossy(bytes);
        text.strip_prefix("enc:").map(str::to_owned).ok_or_else(|| "cannot decrypt".to_owned())
    }
}

impl LogPort for Port {
    fn info(&self, message: &str) {
        self.0.push(json!({ "info": message }));
    }
    fn warn(&self, message: &str, detail: Option<Value>) {
        self.0.push(json!({ "warn": [message, detail] }));
    }
    fn register_secret(&self, value: &str) {
        self.0.registered.lock().unwrap().push(value.to_owned());
    }
}

/// The values under `key` anywhere in `value`.
fn values_of(value: &Value, key: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (name, entry) in map {
                match entry.as_str() {
                    Some(text) if name == key => out.push(text.to_owned()),
                    _ => values_of(entry, key, out),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| values_of(item, key, out)),
        _ => {}
    }
}

/// `new Date(ms).toISOString()`.
fn iso(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rest = ms.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1_000 % 60,
        rest % 1_000
    )
}

impl SystemPort for Port {
    fn trash(&self, path: PathBuf) -> Fut<'_, Result<(), String>> {
        self.0.push(json!({ "trash": path.to_string_lossy() }));
        if self.0.config().trash_hangs {
            return Box::pin(std::future::pending());
        }
        let _ = std::fs::remove_dir_all(&path);
        ready(Ok(()))
    }
    fn uuid(&self) -> String {
        let n = self.0.uuids.fetch_add(1, Ordering::SeqCst) + 1;
        format!("00000000-0000-4000-8000-{n:012}")
    }
    fn secret(&self) -> String {
        let byte = self.0.secrets.fetch_add(1, Ordering::SeqCst) + 1;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([byte; 32])
    }
    fn now_iso(&self) -> String {
        let elapsed = tokio::time::Instant::now().duration_since(self.0.started).as_millis() as i64;
        iso(self.0.start_ms + elapsed)
    }
}

struct FakeChild {
    n: usize,
    world: Arc<World>,
    events: mpsc::UnboundedSender<ChildEvent>,
    exited: AtomicBool,
}

impl FakeChild {
    fn finish(&self, code: Option<i32>, signal: Option<String>) {
        if !self.exited.swap(true, Ordering::SeqCst) {
            let _ = self.events.send(ChildEvent::Exit { code, signal });
        }
    }
}

impl ChildProcess for FakeChild {
    fn pid(&self) -> Option<u32> {
        Some(1000 + self.n as u32)
    }
    fn write(&self, data: String) {
        self.world.push(json!({ "write": { "child": self.n, "data": data } }));
    }
    fn end_input(&self) {
        self.world.push(json!({ "endInput": self.n }));
    }
    fn kill(&self, signal: &'static str) {
        self.world.push(json!({ "kill": { "child": self.n, "signal": signal } }));
        if signal == "SIGKILL" || self.world.config().term_exits {
            let child = self.world.children.lock().unwrap()[self.n - 1].clone();
            tokio::spawn(async move {
                tokio::task::yield_now().await;
                child.finish(None, Some(signal.to_owned()));
            });
        }
    }
}

const ENV_KEYS: [&str; 11] = [
    "KEEP_ME",
    "ELECTRON_RUN_AS_NODE",
    "CODEBOT_DEV_FLAG",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "GROK_HOME",
    "CODEBOT_LOCAL_SERVER_CHILD",
    "CODEBOT_LOCAL_SERVER_ROOT",
    "CODEBOT_LOCAL_SERVER_RUNTIMES",
    "CODEBOT_LOCAL_SERVER_NAME",
    "CODEBOT_LOCAL_SERVER_SECRET",
];

impl SpawnPort for Port {
    fn spawn(
        &self,
        spec: SpawnSpec,
        events: mpsc::UnboundedSender<ChildEvent>,
    ) -> Result<Arc<dyn ChildProcess>, String> {
        let mut children = self.0.children.lock().unwrap();
        let n = children.len() + 1;
        let child = Arc::new(FakeChild { n, world: Arc::clone(&self.0), events, exited: AtomicBool::new(false) });
        children.push(Arc::clone(&child));
        let mut env = serde_json::Map::new();
        for key in ENV_KEYS {
            if let Some((_, value)) = spec.env.iter().find(|(name, _)| name == key) {
                env.insert(key.to_owned(), json!(value));
            }
        }
        self.0.push(json!({ "spawn": { "child": n, "executable": spec.executable, "args": spec.args, "env": env } }));
        Ok(child)
    }
}

fn normalize(value: &Value, root: &str) -> Value {
    serde_json::from_str(&serde_json::to_string(value).unwrap().replace(root, "<root>")).unwrap()
}

/// Lets the woken tasks run (time stands still). The service makes a server's folders on the blocking threads, which
/// run on real time (and tokio has no stable way to ask whether one is busy): give them a few real milliseconds, or a
/// slow runner (Linux CI) checks the effects before the spawn happened.
async fn settle() {
    for _ in 0..10 {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// `vi.advanceTimersByTimeAsync(ms)`: with paused time the runtime moves the clock from one timer to the next only
/// when every task waits, so each timer fires at its own time.
/// The fake child `n` (1-based). A start spawns its child on another task: on a slower runner the step can come first,
/// so wait (bounded) until the child exists.
async fn child_of(world: &World, n: usize) -> Arc<FakeChild> {
    for _ in 0..500 {
        if let Some(child) = world.children.lock().unwrap().get(n - 1) {
            return child.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the fake child {n} never started");
}

async fn advance(total: u64) {
    tokio::time::sleep(Duration::from_millis(total)).await;
    settle().await;
}

fn outcome(result: Result<Value, String>, root: &str) -> Value {
    match result {
        Ok(value) => json!({ "ok": normalize(&value, root) }),
        Err(error) => json!({ "error": error }),
    }
}

fn world_in(root: &Path, start_ms: i64) -> (Arc<World>, Arc<LocalServers>) {
    let world = Arc::new(World {
        log: Arc::default(),
        config: Mutex::new(Config {
            account_id: None,
            register_fails: false,
            members_fail: false,
            remove_fails: false,
            attach_fails: 0,
            term_exits: true,
            request_fails: false,
            trash_hangs: false,
            pages: None,
        }),
        children: Mutex::default(),
        uuids: AtomicUsize::new(0),
        secrets: AtomicU8::new(0),
        registered: Mutex::default(),
        start_ms,
        started: tokio::time::Instant::now(),
    });
    let port = Arc::new(Port(Arc::clone(&world)));
    let pages = Arc::clone(&world);
    let servers = LocalServers::new(LocalServersOptions {
        registry_path: root.join("codebot-local-servers-v1.json"),
        user_data_root: root.join("local-servers"),
        agent_root: root.join("agents"),
        runtime_root: root.join("runtimes"),
        executable: "/app/codebot".to_owned(),
        args: vec!["--flag".to_owned()],
        parent_env: vec![
            ("KEEP_ME".to_owned(), "kept".to_owned()),
            ("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned()),
            ("CODEBOT_DEV_FLAG".to_owned(), "dev".to_owned()),
        ],
        windows: false,
        servers: port.clone(),
        account: port.clone(),
        cipher: port.clone(),
        spawn: port.clone(),
        log: port.clone(),
        system: port.clone(),
        pages: Arc::new(move || ready(pages.config().pages.clone())),
    });
    (world, servers)
}

async fn run_scenario(scenario: &Value, start_ms: i64) -> Vec<String> {
    let name = scenario["name"].as_str().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = PathBuf::from(codebot_bridge::paths::plain(&dir.path().canonicalize().unwrap().to_string_lossy()));
    let root_text = root.to_string_lossy().into_owned();
    let (world, servers) = world_in(&root, start_ms);
    let registry_path = root.join("codebot-local-servers-v1.json");
    let mut pending: std::collections::HashMap<String, tokio::task::JoinHandle<Value>> = Default::default();
    let mut file_before: Option<String> = None;
    let mut differences = Vec::new();
    for (index, recorded) in scenario["steps"].as_array().unwrap().iter().enumerate() {
        world.log.lock().unwrap().clear();
        let step = &recorded["step"];
        let op = step["op"].as_str().unwrap();
        let text = |key: &str| step[key].as_str().unwrap_or_default().to_owned();
        let from_device = step["from"] == "device";
        let mut result: Option<Value> = None;
        let root_for = root_text.clone();
        macro_rules! run {
            ($future:expr) => {{
                let future = $future;
                let root_for = root_for.clone();
                let task = tokio::spawn(async move { outcome(future.await, &root_for) });
                match step["async"].as_str() {
                    Some(name) => {
                        pending.insert(name.to_owned(), task);
                    }
                    None => {
                        settle().await;
                        result = Some(task.await.unwrap());
                    }
                }
            }};
        }
        match op {
            "account" => world.config().account_id = step["id"].as_str().map(str::to_owned),
            "config" => {
                let mut config = world.config();
                let value = &step["value"];
                match step["key"].as_str().unwrap() {
                    "registerFails" => config.register_fails = value == true,
                    "membersFail" => config.members_fail = value == true,
                    "removeFails" => config.remove_fails = value == true,
                    "attachFails" => config.attach_fails = value.as_u64().unwrap() as u32,
                    "termExits" => config.term_exits = value == true,
                    "requestFails" => config.request_fails = value == true,
                    other => panic!("unknown config {other}"),
                }
            }
            "writeFile" => std::fs::write(&registry_path, text("contents")).unwrap(),
            "load" => {
                servers.load();
                result = Some(json!({ "ok": null }));
            }
            "initialize" => {
                let servers = servers.clone();
                run!(async move {
                    servers.initialize().await;
                    Ok(Value::Null)
                })
            }
            "accountChanged" => {
                let servers = servers.clone();
                run!(async move {
                    servers.account_changed().await;
                    Ok(Value::Null)
                })
            }
            "stop" => {
                let servers = servers.clone();
                run!(async move {
                    servers.stop().await;
                    Ok(Value::Null)
                })
            }
            "create" => {
                let (servers, name) = (servers.clone(), text("name"));
                run!(async move { servers.create(&name, from_device).await })
            }
            "restart" => {
                let (servers, id) = (servers.clone(), text("serverId"));
                run!(async move { servers.restart(&id).await.map(|()| Value::Null) })
            }
            "delete" => {
                let (servers, id) = (servers.clone(), text("serverId"));
                run!(async move { servers.delete(&id, from_device).await.map(|()| Value::Null) })
            }
            "startStopped" => {
                let (servers, id) = (servers.clone(), text("serverId"));
                run!(async move { servers.start_stopped(&id).await.map(|value| value.unwrap_or(Value::Null)) })
            }
            "ipc" => {
                let (servers, channel, payload) = (servers.clone(), text("channel"), step["payload"].clone());
                run!(async move { local_servers::call(Some(&servers), &channel, &payload).await })
            }
            "sendMembers" => servers.send_members(&text("serverId")),
            "list" => {
                let (listing, limit) = servers.list();
                let listing: Vec<Value> = listing
                    .into_iter()
                    .map(|server| json!({ "serverId": server.server_id, "name": server.name, "published": server.published }))
                    .collect();
                result = Some(json!({ "servers": listing, "limit": limit }));
            }
            "working" => result = Some(Value::Array(servers.working_agents())),
            "pids" => {
                let mut pids: Vec<u32> = servers.pids().into_iter().collect();
                pids.sort_unstable();
                result = Some(json!(pids));
            }
            "line" => {
                let child = child_of(&world, step["child"].as_u64().unwrap() as usize).await;
                let _ = child.events.send(ChildEvent::Line(text("line")));
            }
            "exit" => {
                let child = child_of(&world, step["child"].as_u64().unwrap() as usize).await;
                child.finish(step["code"].as_i64().map(|code| code as i32), step["signal"].as_str().map(str::to_owned));
            }
            "advance" => advance(step["ms"].as_u64().unwrap()).await,
            "await" => {
                settle().await;
                result = Some(pending.remove(step["name"].as_str().unwrap()).unwrap().await.unwrap());
            }
            other => panic!("unknown op {other}"),
        }
        settle().await;
        let effects = normalize(&Value::Array(world.log.lock().unwrap().clone()), &root_text);
        let label = format!("{name} step {index} ({op})");
        if effects != recorded["effects"] {
            differences.push(format!("{label}: effects\n  rust: {effects}\n  ts:   {}", recorded["effects"]));
        }
        let expected_result = recorded.get("result").cloned();
        if result.as_ref().map(|value| normalize(value, &root_text)) != expected_result {
            differences.push(format!("{label}: result\n  rust: {result:?}\n  ts:   {expected_result:?}"));
        }
        let file = std::fs::read_to_string(&registry_path).ok();
        if file != file_before {
            let file_value = file.as_ref().map_or(Value::Null, |text| json!(text.replace(&root_text, "<root>")));
            if recorded.get("file") != Some(&file_value) {
                differences.push(format!("{label}: file\n  rust: {file_value}\n  ts:   {:?}", recorded.get("file")));
            }
        } else if recorded.get("file").is_some() {
            differences.push(format!("{label}: file not written, ts: {:?}", recorded.get("file")));
        }
        file_before = file;
        let corrupt = std::fs::read_dir(&root)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("codebot-local-servers-v1.json.corrupt-")
            })
            .count();
        let expected_corrupt = recorded.get("corrupt").and_then(Value::as_u64).unwrap_or(0) as usize;
        if corrupt != expected_corrupt {
            differences.push(format!("{label}: corrupt files {corrupt}, ts {expected_corrupt}"));
        }
    }
    // RP-017: the server password (the attach) and each published machine token were registered for redaction first.
    let mut sent = Vec::new();
    for entry in world.log.lock().unwrap().iter() {
        values_of(entry, "machineToken", &mut sent);
        values_of(entry, "password", &mut sent);
    }
    let registered = world.registered.lock().unwrap().clone();
    for value in sent {
        if !registered.contains(&value) {
            differences.push(format!("{name}: {value:?} was sent but not registered for redaction"));
        }
    }
    servers.stop().await;
    differences
}

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/local-servers.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn local_servers_replay_the_typescript_recording() {
    let fixture = fixture();
    let start = fixture["start"].as_i64().unwrap();
    let mut differences = Vec::new();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        differences.extend(run_scenario(scenario, start).await);
    }
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

#[tokio::test(start_paused = true)]
async fn a_delete_that_gets_no_answer_ends_with_an_error_and_keeps_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let root = PathBuf::from(codebot_bridge::paths::plain(&dir.path().canonicalize().unwrap().to_string_lossy()));
    let (world, servers) = world_in(&root, 0);
    let creating = servers.clone();
    let created = tokio::spawn(async move { creating.create("Design studio", false).await });
    let child = child_of(&world, 1).await;
    let ready = json!({
        "serverId": "host-1", "serverName": "Design studio", "apiUrl": "http://127.0.0.1:4001", "fingerprint": "print-1",
        "publicKey": "key-1", "ownerMemberId": "owner-1",
    });
    child.events.send(ChildEvent::Line(format!("CODEBOT_LOCAL_SERVER_READY {ready}"))).unwrap();
    created.await.unwrap().unwrap();
    world.config().trash_hangs = true;
    let deleted = tokio::time::timeout(Duration::from_secs(90), servers.delete("host-1", false)).await;
    assert_eq!(deleted.expect("the delete ends"), Err(TEXT_DELETE_TIMEOUT.to_owned()));
    assert_eq!(servers.list().0.len(), 1);
    assert!(root.join("local-servers").join("00000000-0000-4000-8000-000000000001").is_dir());

    world.config().trash_hangs = false;
    servers.delete("host-1", false).await.unwrap();
    assert!(servers.list().0.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_server_that_was_stopped_or_deleted_has_no_agent_at_work() {
    let dir = tempfile::tempdir().unwrap();
    let root = PathBuf::from(codebot_bridge::paths::plain(&dir.path().canonicalize().unwrap().to_string_lossy()));
    let (world, servers) = world_in(&root, 0);
    let working = fixture()["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|scenario| scenario["steps"].as_array().unwrap().clone())
        .filter_map(|step| step["step"]["line"].as_str().map(str::to_owned))
        .find(|line| line.starts_with("CODEBOT_LOCAL_SERVER_WORKING") && line.contains("name"))
        .unwrap();
    let ready = json!({
        "serverId": "host-1", "serverName": "Design studio", "apiUrl": "http://127.0.0.1:4001", "fingerprint": "print-1",
        "publicKey": "key-1", "ownerMemberId": "owner-1",
    });
    let creating = servers.clone();
    let created = tokio::spawn(async move { creating.create("Design studio", false).await });
    let started = |n: usize| {
        let (world, ready, working) = (Arc::clone(&world), ready.clone(), working.clone());
        async move {
            let child = child_of(&world, n).await;
            child.events.send(ChildEvent::Line(format!("CODEBOT_LOCAL_SERVER_READY {ready}"))).unwrap();
            child.events.send(ChildEvent::Line(working)).unwrap();
        }
    };
    started(1).await;
    created.await.unwrap().unwrap();
    settle().await;
    assert_eq!(servers.working_agents().len(), 1);

    let restarting = servers.clone();
    let restarted = tokio::spawn(async move { restarting.restart("host-1").await });
    let next = child_of(&world, 2).await;
    settle().await;
    assert!(servers.working_agents().is_empty(), "the old process ended");
    drop(next);
    started(2).await;
    restarted.await.unwrap().unwrap();
    settle().await;
    assert_eq!(servers.working_agents().len(), 1);
    servers.delete("host-1", false).await.unwrap();
    settle().await;
    assert!(servers.working_agents().is_empty(), "the server is gone");
}

#[tokio::test(start_paused = true)]
async fn a_server_is_registered_later_when_the_account_does_not_answer_at_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let root = PathBuf::from(codebot_bridge::paths::plain(&dir.path().canonicalize().unwrap().to_string_lossy()));
    let (world, servers) = world_in(&root, 0);
    world.config().account_id = Some("user-1".to_owned());
    world.config().register_fails = true;
    let creating = servers.clone();
    let created = tokio::spawn(async move { creating.create("Design studio", false).await });
    let ready = json!({
        "serverId": "host-1", "serverName": "Design studio", "apiUrl": "http://127.0.0.1:4001", "fingerprint": "print-1",
        "publicKey": "key-1", "ownerMemberId": "owner-1",
    });
    let child = child_of(&world, 1).await;
    child.events.send(ChildEvent::Line(format!("CODEBOT_LOCAL_SERVER_READY {ready}"))).unwrap();
    created.await.unwrap().unwrap();
    advance(100).await;
    assert!(!servers.list().0[0].published);
    advance(31_000).await;
    assert!(!servers.list().0[0].published, "the account still does not answer");
    world.config().register_fails = false;
    advance(61_000).await;
    assert!(servers.list().0[0].published);
    servers.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_published_server_learns_where_the_page_for_its_connections_is() {
    let dir = tempfile::tempdir().unwrap();
    let root = PathBuf::from(codebot_bridge::paths::plain(&dir.path().canonicalize().unwrap().to_string_lossy()));
    let (world, servers) = world_in(&root, 0);
    world.config().account_id = Some("user-1".to_owned());
    world.config().pages = Some(RelayAddress { port: 4555, secret: "page-secret".to_owned() });
    let creating = servers.clone();
    let created = tokio::spawn(async move { creating.create("Design studio", false).await });
    let ready = json!({
        "serverId": "host-1", "serverName": "Design studio", "apiUrl": "http://127.0.0.1:4001", "fingerprint": "print-1",
        "publicKey": "key-1", "ownerMemberId": "owner-1",
    });
    let child = child_of(&world, 1).await;
    child.events.send(ChildEvent::Line(format!("CODEBOT_LOCAL_SERVER_READY {ready}"))).unwrap();
    created.await.unwrap().unwrap();
    advance(100).await;
    let written = world.log.lock().unwrap().iter().find_map(|entry| entry["write"]["data"].as_str().map(str::to_owned));
    let line = json!({
        "type": "publish", "machineToken": "token-host-1", "pages": { "port": 4555, "secret": "page-secret" },
    });
    assert_eq!(written, Some(format!("{line}\n")));
    assert!(world.registered.lock().unwrap().contains(&"page-secret".to_owned()), "the secret is kept out of the log");
    servers.stop().await;
}

#[test]
fn the_delete_text_is_the_catalog_text() {
    let texts: Value = serde_json::from_str(include_str!("../../host/src/source_texts.json")).unwrap();
    assert_eq!(texts["error.remote.localServerDeleteTimeout"], TEXT_DELETE_TIMEOUT);
}

#[test]
fn iso_dates_are_those_of_javascript() {
    assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso(1_767_323_045_678), "2026-01-02T03:04:05.678Z");
}
