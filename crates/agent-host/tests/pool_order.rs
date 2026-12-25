//! The order of a provider's account pool, end to end on the real host: accounts are added through a sign-in (a fake
//! CLI whose `login` ends at once), the second one turns the pool on, turns run on the accounts in the set order, and a
//! turn that hits a usage limit goes on with the next account. The provider is a scripted Codex: each account is known
//! by its `CODEX_HOME`, and the test sets its usage reading, its limit and its sign-in.
#![cfg(unix)]
use async_trait::async_trait;
use codebot_agent_host::checkers;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::failover::pick_ordered_account;
use codebot_agent_host::providers::runtime::CliLookup;
use codebot_agent_host::providers::{account_use, service};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use codebot_bridge::server::{Registry, ServerConfig, serve};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 2100-01-01 and one day earlier.
const LATE_RESET: f64 = 4_102_444_800.0;
const SOON_RESET: f64 = LATE_RESET - 86_400.0;

/// What the fake provider knows about its accounts (`default`, or the folder name of an added account).
#[derive(Default)]
struct Provider {
    /// The used percent and reset time of the weekly window that a usage read gives.
    readings: Mutex<HashMap<String, (f64, f64)>>,
    /// How many usage reads there were.
    reads: AtomicU64,
    /// The accounts whose next turns fail at a usage limit, with the reset time that the limit names.
    limited: Mutex<HashMap<String, f64>>,
    /// The accounts whose turns run a command before they reach their limit.
    works_first: Mutex<HashSet<String>>,
    signed_out: Mutex<HashSet<String>>,
    /// The accounts that are an OpenAI key and no plan.
    keys: Mutex<HashSet<String>>,
    /// The accounts whose sign-in ends while a turn runs.
    expired: Mutex<HashSet<String>>,
    /// The account of each turn that was started, in order.
    turns: Mutex<Vec<String>>,
    next: AtomicU64,
    /// The sessions run background work.
    background: AtomicBool,
    /// The sessions that the app closed.
    released: Mutex<Vec<String>>,
    held: Mutex<HashSet<String>>,
    busy_threads: Mutex<HashSet<String>>,
    threads: Mutex<Vec<String>>,
}

struct FakeCodex {
    account: String,
    provider: Arc<Provider>,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
}

impl FakeCodex {
    fn run_turn(&self, thread: Value, turn: String) {
        let sender = self.sender.clone();
        let account = self.account.clone();
        let limit = lock(&self.provider.limited).get(&account).copied();
        let works_first = lock(&self.provider.works_first).contains(&account);
        let expired = lock(&self.provider.expired).contains(&account);
        let provider = Arc::clone(&self.provider);
        let thread_id = thread.as_str().unwrap_or_default().to_string();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let note = |method: &str, params: Value| {
                let _ = sender.send(RuntimeEvent::Notification { method: method.into(), params });
            };
            note("turn/started", json!({ "threadId": thread, "turn": { "id": turn } }));
            while lock(&provider.held).contains(&thread_id) {
                std::thread::sleep(Duration::from_millis(20));
            }
            if expired {
                let message = "Your ChatGPT sign-in expired. Sign in again to continue.";
                note("error", json!({ "threadId": thread, "turnId": turn, "message": message, "causeCode": "authentication" }));
                note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "failed", "error": { "message": message } } }));
                return;
            }
            if limit.is_some() {
                if works_first {
                    let command = json!({ "type": "commandExecution", "id": format!("cmd-{turn}"), "command": "ls",
                        "status": "completed", "exitCode": 0, "aggregatedOutput": "" });
                    note("item/started", json!({ "threadId": thread, "turnId": turn, "item": command }));
                    note("item/completed", json!({ "threadId": thread, "turnId": turn, "item": command }));
                }
                // As the Claude adapter does: the limit names its reset.
                note("codebot/usageLimit", json!({ "threadId": thread, "turnId": turn, "resetsAt": limit }));
                let error = json!({ "message": "You've hit your usage limit.", "codexErrorInfo": "usageLimitExceeded" });
                note("error", json!({ "threadId": thread, "turnId": turn, "willRetry": false, "error": error }));
                note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "failed", "error": error } }));
                return;
            }
            let item = json!({ "type": "agentMessage", "id": format!("msg-{turn}"), "text": format!("answer from {account}") });
            note("item/started", json!({ "threadId": thread, "turnId": turn, "item": item }));
            note("item/completed", json!({ "threadId": thread, "turnId": turn, "item": item }));
            note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }));
        });
    }
}

#[async_trait]
impl RuntimeClient for FakeCodex {
    fn provider(&self) -> &str {
        "codex"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities { provider: "codex".into(), ..Capabilities::default() }
    }
    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    fn start(&self) -> Result<(), String> {
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn request(&self, method: &str, params: Value, _timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        Ok(match method {
            "account/read" if lock(&self.provider.signed_out).contains(&self.account) => json!({ "account": null }),
            "account/read" if lock(&self.provider.keys).contains(&self.account) => json!({ "account": { "type": "apiKey" } }),
            "account/read" => {
                json!({ "account": { "type": "chatgpt", "email": format!("{}@example.com", self.account), "planType": "pro" } })
            }
            "account/rateLimits/read" => {
                self.provider.reads.fetch_add(1, Ordering::SeqCst);
                let (used, resets) = lock(&self.provider.readings).get(&self.account).copied().unwrap_or((10.0, LATE_RESET));
                json!({ "rateLimits": { "limitId": "codex", "primary": null,
                    "secondary": { "usedPercent": used, "windowDurationMins": 10_080, "resetsAt": resets } } })
            }
            "model/list" => json!({ "data": [{ "id": "gpt-5.5", "model": "gpt-5.5", "displayName": "GPT-5.5" }], "nextCursor": null }),
            "thread/start" => json!({ "thread": { "id": format!("thr_{}", self.provider.next.fetch_add(1, Ordering::SeqCst)) } }),
            "thread/resume" => json!({ "thread": { "id": params["threadId"] } }),
            "turn/start" => {
                let turn = format!("turn_{}", self.provider.next.fetch_add(1, Ordering::SeqCst));
                lock(&self.provider.turns).push(self.account.clone());
                lock(&self.provider.threads).push(params["threadId"].as_str().unwrap_or_default().to_string());
                self.run_turn(params["threadId"].clone(), turn.clone());
                json!({ "turn": { "id": turn, "status": "inProgress" } })
            }
            _ => json!({}),
        })
    }
    async fn holds_background_work(&self, thread_id: &str) -> Result<bool, ClientFailure> {
        Ok(self.provider.background.load(Ordering::SeqCst) || lock(&self.provider.busy_threads).contains(thread_id))
    }
    async fn release_thread(&self, thread_id: &str, _resumes: bool) -> Result<(), ClientFailure> {
        lock(&self.provider.released).push(thread_id.to_string());
        Ok(())
    }
    fn notify(&self, _method: &str, _params: Option<Value>) {}
    fn respond(&self, _id: &Value, _result: Value) {}
    fn respond_error(&self, _id: &Value, _code: i64, _message: &str, _data: Option<Value>) {}
    async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.receiver).take()
    }
}

struct Factory(Arc<Provider>);

impl ClientFactory for Factory {
    fn create(
        &self,
        _provider: &str,
        _cli: &CliInfo,
        _request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        let account = context
            .account_environment()
            .iter()
            .find(|(key, _)| key == "CODEX_HOME")
            .and_then(|(_, home)| Path::new(home).file_name().map(|name| name.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "default".to_string());
        let (sender, receiver) = mpsc::unbounded_channel();
        Ok(Arc::new(FakeCodex {
            account,
            provider: Arc::clone(&self.0),
            sender,
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
        }))
    }
}

/// The CLI is a script whose every command ends well at once: `codex login` and `codex logout` of an account.
struct Lookup(String);

impl CliLookup for Lookup {
    fn choose(&self, _: &str, _: Option<String>, _: bool, _: bool) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        let cli = CliInfo { executable: self.0.clone(), version: "9.9.9".into(), source: CliSource::System, launch_path: None, incomplete: false };
        Box::pin(async move { Ok(InstalledFirstChoice { cli, passed_over: None }) })
    }
}

struct World {
    host: Arc<AgentHost>,
    provider: Arc<Provider>,
    client: Client,
    folder: std::path::PathBuf,
}

/// A client of the request server, as the app's in-process core.
struct Client {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    next_id: u64,
}

impl Client {
    fn start(registry: Registry) -> Self {
        let (client, server) = tokio::io::duplex(1 << 20);
        let (server_read, server_write) = tokio::io::split(server);
        tokio::spawn(serve(BufReader::new(server_read), server_write, registry, ServerConfig::default(), CancellationToken::new()));
        let (read, write) = tokio::io::split(client);
        Self { write, lines: BufReader::new(read).lines(), next_id: 0 }
    }

    async fn call(&mut self, method: &str, payload: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({ "id": id, "method": method, "params": { "serverId": "local", "payload": payload } });
        self.write.write_all(format!("{request}\n").as_bytes()).await.expect("write");
        loop {
            let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line())
                .await
                .expect("an answer in time")
                .expect("read")
                .expect("the server is open");
            let frame: Value = serde_json::from_str(&line).expect("JSON");
            if frame.get("id") == Some(&json!(id)) {
                assert!(frame.get("error").is_none(), "{method}: {frame}");
                return frame["result"].clone();
            }
        }
    }
}

/// The engine ports whose owners register no answer in a test host (as `send_turn.rs`).
fn stand_in_ports(host: &Arc<AgentHost>) {
    let ports = host.ports();
    let gates: [(&'static str, &str, Value); 10] = [
        ("drain", "duplication.mayDrain", json!(true)),
        ("drain", "profileSave.mayDrain", json!(true)),
        ("drain", "routines.mayDrain", json!(true)),
        ("drain", "routines.linkedRunForDelivery", Value::Null),
        ("drain", "memory.mayDrain", json!(true)),
        ("drain", "memory.held", Value::Null),
        ("drain", "memory.turnLimit", Value::Null),
        ("drain", "memory.reserveTurn", Value::Null),
        ("drain", "memory.releaseTurn", Value::Null),
        ("threads", "mcpShapes.usableMcpServers", json!([])),
    ];
    for (scope, name, answer) in gates {
        if !ports.answered(scope).iter().any(|known| known == name) {
            ports.answer(scope, name, move |_| Ok(answer.clone()));
        }
    }
}

fn open(folder: &Path) -> World {
    use std::os::unix::fs::PermissionsExt;
    let cli = folder.join("codex");
    std::fs::write(&cli, "#!/bin/sh\nexit 0\n").expect("the fake CLI");
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("make it runnable");
    let config = AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    };
    let host = AgentHost::with_hooks(config, HostHooks { start_on_first_call: true, ..HostHooks::default() });
    stand_in_ports(&host);
    let provider = Arc::new(Provider::default());
    host.providers().set_cli_lookup(Arc::new(Lookup(cli.to_string_lossy().into_owned())));
    host.providers().set_client_factory(Arc::new(Factory(Arc::clone(&provider))));
    host.providers().set_accounts_folder(&folder.join("userData"));
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    World { host, provider, client: Client::start(registry), folder: folder.to_path_buf() }
}

impl World {
    async fn start(&self) {
        let started = self.host.run(|host| async move { host.providers().ensure_provider("codex").await });
        started.await.expect("the agent thread").unwrap_or_else(|error| panic!("codex starts: {}", error.message()));
    }

    fn row(&self) -> Value {
        let status = self.host.providers().status();
        let rows = status["providers"].as_array().cloned().unwrap_or_default();
        rows.into_iter().find(|row| row["id"] == "codex").unwrap_or(Value::Null)
    }

    fn pool(&self) -> Value {
        self.row()["accountPool"].clone()
    }

    fn accounts(&self) -> Vec<(String, String)> {
        let rows = self.row()["accounts"].as_array().cloned().unwrap_or_default();
        rows.iter().map(|row| (row["id"].as_str().unwrap_or_default().into(), row["state"].as_str().unwrap_or_default().into())).collect()
    }

    /// Adds one account through its sign-in and gives its id.
    async fn add(&self) -> String {
        let before: Vec<String> = self.accounts().into_iter().map(|(id, _)| id).collect();
        let open: codebot_app_services::OpenExternal = Arc::new(|_| Box::pin(async { Ok(()) }));
        service::connect_provider_account(&self.host, "codex", None, open).await.expect("the sign-in starts");
        let mut added = None;
        wait("the account signs in", || {
            added = self.accounts().into_iter().find(|(id, state)| !before.contains(id) && state == "connected").map(|(id, _)| id);
            added.is_some()
        })
        .await;
        // The sign-in ends after the account is connected: the pool is changed then.
        tokio::time::sleep(Duration::from_millis(200)).await;
        added.expect("the added account")
    }

    async fn sign_in_again(&self, account: &str) {
        let open: codebot_app_services::OpenExternal = Arc::new(|_| Box::pin(async { Ok(()) }));
        service::connect_provider_account(&self.host, "codex", Some(account), open).await.expect("the sign-in starts");
    }

    async fn set(&self, enabled: bool, left_out: &[&str], order: Option<&[&str]>) {
        let owned = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        service::set_provider_account_pool(&self.host, "codex", enabled, owned(left_out), order.map(owned))
            .await
            .expect("the pool is saved");
    }

    async fn make_agent(&mut self) -> String {
        let input = json!({ "name": "Worker", "description": "Counts files", "avatarSeed": "0b8f0c1e-6f0d-4c57-9d0a-3f1c5b1d7a10",
            "avatarHue": null, "initialMessage": "hello", "provider": "codex", "model": "gpt-5.5", "reasoningEffort": "low" });
        let made = self.client.call("agent:create", input).await;
        made["id"].as_str().expect("the agent id").to_string()
    }

    /// Makes a Codex agent, waits for the answer to its welcome and gives its id.
    async fn agent(&mut self) -> String {
        let id = self.make_agent().await;
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.all_answers(&id).await.is_empty() {
            assert!(Instant::now() < deadline, "no welcome: turns {:?}", lock(&self.provider.turns));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.idle(&id).await;
        lock(&self.provider.turns).clear();
        id
    }

    async fn idle(&mut self, agent: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.client.call("agent:read-conversation", json!(agent)).await["activeTurnId"].is_null() {
            assert!(Instant::now() < deadline, "the turn does not end");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    async fn send(&mut self, agent: &str, text: &str) {
        let id = format!("client-{text}");
        self.client.call("agent:send-message", json!({ "agentId": agent, "text": text, "clientMessageId": id })).await;
    }

    /// The accounts that answered, without the welcome of the new agent.
    async fn answers(&mut self, agent: &str) -> Vec<String> {
        self.all_answers(agent).await.into_iter().skip(1).collect()
    }

    async fn all_answers(&mut self, agent: &str) -> Vec<String> {
        let conversation = self.client.call("agent:read-conversation", json!(agent)).await;
        conversation["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|message| message["text"].as_str())
            .filter(|text| text.starts_with("answer from "))
            .map(|text| text.trim_start_matches("answer from ").to_string())
            .collect()
    }

    /// Waits until the agent has `count` answers and gives them.
    async fn answered(&mut self, agent: &str, count: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let answers = self.answers(agent).await;
            if answers.len() >= count {
                // A message that is sent while the turn still runs joins it.
                self.idle(agent).await;
                return answers;
            }
            assert!(Instant::now() < deadline, "no answer {count}: {answers:?}, turns {:?}", lock(&self.provider.turns));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

async fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_second_account_turns_the_pool_on_and_the_order_is_kept() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = open(folder.path());
    world.start().await;
    assert_eq!(world.pool(), Value::Null, "one account has no pool");

    let second = world.add().await;
    let pool = world.pool();
    assert_eq!(pool["order"], json!(["default", second]), "the older account is first: {pool}");
    assert_eq!(pool["ask"], json!(true));

    // Closing the dialog: the pool stays on, the question ends.
    world.set(true, &[], Some(&[])).await;
    assert_eq!(world.pool()["order"], json!(["default", second]));
    assert_eq!(world.pool().get("ask"), None);

    // The third one asks again, with the new one last.
    let third = world.add().await;
    assert_eq!(world.pool()["order"], json!(["default", second, third]));
    assert_eq!(world.pool()["ask"], json!(true));
    world.set(true, &[], Some(&[&second, "default", &third])).await;
    assert_eq!(world.pool()["order"], json!([second, "default", third]));
    assert_eq!(world.pool().get("ask"), None);

    // An app that does not know the order leaves it, also over off and on.
    world.set(true, &["default"], None).await;
    world.set(false, &[], None).await;
    assert_eq!(world.pool(), Value::Null);
    world.set(true, &[], None).await;
    assert_eq!(world.pool()["order"], json!([second, "default", third]));

    // A removed account closes the gap.
    service::remove_provider_account(&world.host, "codex", &second).await.expect("the account is removed");
    assert_eq!(world.pool()["order"], json!(["default", third]));

    // With the pool off, a further account does not turn it on.
    world.set(false, &[], None).await;
    world.add().await;
    assert_eq!(world.pool(), Value::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_at_a_limit_goes_on_with_the_next_account() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    let third = world.add().await;
    world.set(true, &[], Some(&[&second, "default", &third])).await;
    let agent = &world.agent().await;

    world.send(agent, "one").await;
    assert_eq!(world.answered(agent, 1).await, vec![second.clone()], "the first in the order takes the work");

    // The reading of the first account is still low when its running turn hits the limit: the same message runs on the
    // second one.
    lock(&world.provider.limited).insert(second.clone(), SOON_RESET);
    world.send(agent, "two").await;
    assert_eq!(world.answered(agent, 2).await, vec![second.clone(), "default".to_string()]);
    assert_eq!(*lock(&world.provider.turns), vec![second.clone(), second.clone(), "default".to_string()]);

    // Also the second, after its turn already ran a command: the third goes on with the message.
    lock(&world.provider.limited).insert("default".into(), SOON_RESET);
    lock(&world.provider.works_first).insert("default".into());
    world.send(agent, "three").await;
    assert_eq!(world.answered(agent, 3).await.last(), Some(&third));

    // All used up: the message waits, and nothing is lost.
    lock(&world.provider.limited).insert(third.clone(), LATE_RESET);
    let turns = lock(&world.provider.turns).len();
    world.send(agent, "four").await;
    wait("the last account hits its limit", || lock(&world.provider.turns).len() > turns).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(world.answers(agent).await.len(), 3);
    let waiting = world.host.mailbox().with(|mailbox| mailbox.next_queued(agent, None)).ok().flatten();
    assert!(waiting.is_some(), "the message stays queued");
    let snapshot = world.client.call("agent:get-runtime-snapshot", Value::Null).await;
    assert_eq!(snapshot["usageLimits"][0]["resetsAt"].as_f64(), Some(SOON_RESET), "the first reset: {snapshot}");
}

/// The new account gets a new session, which cannot hear from work of the old one: the old one ends, not left running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_of_account_ends_the_session_that_runs_background_work() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    world.set(false, &[], None).await;
    let agent = &world.agent().await;
    world.provider.background.store(true, Ordering::SeqCst);

    world.client.call("agent:update", json!({ "agentId": agent, "provider": "codex", "model": "gpt-5.5", "providerAccountId": second })).await;
    wait("the old session ends", || !lock(&world.provider.released).is_empty()).await;
}

/// The own sign-in is an OpenAI key: each request costs money. In 0.81.36 the first account with a plan turned the pool
/// on with the key as its first account, and an agent went on with the key when the plans were used up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_own_key_is_used_only_after_the_person_added_it_to_the_pool() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    lock(&world.provider.keys).insert("default".into());
    world.start().await;
    let first = world.add().await;
    assert_eq!(world.pool(), Value::Null, "one plan and a key are no pool");
    let second = world.add().await;
    let pool = world.pool();
    assert_eq!(pool["order"], json!([first, second, "default"]), "the key is last: {pool}");
    assert_eq!((&pool["leftOut"], &pool["payPerUse"]), (&json!(["default"]), &json!(["default"])));
    assert_eq!(pool["ask"], json!(true));
    world.set(true, &["default"], Some(&[&first, &second])).await;

    // The new agent has the own sign-in as its account. Its first message already goes to a plan.
    let agent = &world.make_agent().await;
    wait("the welcome", || !lock(&world.provider.turns).is_empty()).await;
    world.idle(agent).await;
    lock(&world.provider.limited).extend([(first.clone(), LATE_RESET), (second.clone(), LATE_RESET)]);
    world.send(agent, "one").await;
    wait("both plans are at their limit", || lock(&world.provider.turns).len() == 3).await;

    // A further agent, made while no plan has room, waits too.
    world.make_agent().await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let turns = lock(&world.provider.turns).clone();
    assert!(!turns.contains(&"default".to_string()), "no turn on the key: {turns:?}");

    // A list with another change, from a page that did not know the key, does not add it. Neither does a saved order.
    world.set(true, &[&second], None).await;
    assert_eq!(world.pool()["leftOut"], json!([second, "default"]));
    world.set(true, &[], Some(&["default", &first, &second])).await;
    assert_eq!(world.pool()["leftOut"], json!(["default"]));
    world.set(true, &["default"], Some(&[&first, &second])).await;

    // The person adds it: it is the last one, and the waiting work goes on.
    world.set(true, &[], None).await;
    assert_eq!((&world.pool()["leftOut"], &world.pool()["order"]), (&json!([]), &json!([first, second, "default"])));
    wait("the waiting work goes on", || lock(&world.provider.turns).contains(&"default".to_string())).await;

    // Off and on is a new question.
    world.set(false, &[], None).await;
    world.set(true, &[], Some(&[&first, &second, "default"])).await;
    assert_eq!(world.pool()["leftOut"], json!(["default"]));
}

/// No account of the pool can work: the agent says so and does not go on with the key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_on_a_key_does_not_use_it_while_the_pool_needs_a_sign_in() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    lock(&world.provider.keys).insert("default".into());
    world.start().await;
    let plan = world.add().await;
    world.set(true, &[], Some(&[&plan, "default"])).await;
    lock(&world.provider.signed_out).insert(plan.clone());
    world.host.run({
        let plan = plan.clone();
        move |host| async move { host.providers().provider_instance_changed("codex", &plan) }
    })
    .await
    .expect("the agent thread");
    wait("the sign-in is missing", || world.accounts().contains(&(plan.clone(), "signed-out".into()))).await;
    let errors: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = Arc::clone(&errors);
    let _subscription = world.host.services().agent_events().subscribe(move |name, args| {
        if name == "event" && args[0]["type"] == "error" {
            lock(&sink).push(args[0].clone());
        }
    });
    let agent = world.make_agent().await;
    let said = || lock(&errors).iter().filter(|error| error["agentId"] == agent.as_str()).count();
    wait("the chat says what is wrong", || said() == 1).await;
    world.send(&agent, "one").await;
    wait("the chat says it again", || said() == 2).await;
    let messages: HashSet<String> = lock(&errors).iter().map(|error| error["message"].as_str().unwrap_or_default().into()).collect();
    assert_eq!(messages, HashSet::from(["This ChatGPT account is signed out. Sign in again.".to_string()]));
    assert_eq!(*lock(&world.provider.turns), Vec::<String>::new(), "no turn on the key");
}

/// A pool that 0.81.36 saved. The person never decided about the key, unless an order of their own has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_in_the_pool_of_an_older_version_stays_only_where_the_person_placed_it() {
    const PLAN: &str = "a00000000000000b1";
    let open_old = |order: Value, key: bool| async move {
        let folder = tempfile::tempdir().expect("a folder");
        let old = json!({ "version": 1, "accounts": [{ "id": PLAN, "provider": "codex", "label": null }], "defaultLabels": {},
            "pools": { "codex": { "leftOut": [] } }, "poolOrders": { "codex": order } });
        let user_data = folder.path().join("userData");
        std::fs::create_dir_all(user_data.join("provider-accounts").join(PLAN)).expect("the account folder");
        std::fs::write(user_data.join("codebot-provider-accounts-v1.json"), old.to_string()).expect("the old file");
        let world = open(folder.path());
        if key {
            lock(&world.provider.keys).insert("default".into());
        }
        world.start().await;
        wait("the account is read", || world.accounts().contains(&(PLAN.to_string(), "connected".into()))).await;
        let saved = std::fs::read_to_string(user_data.join("codebot-provider-accounts-v1.json")).expect("the file");
        (world.pool(), serde_json::from_str::<Value>(&saved).expect("JSON")["pools"]["codex"].clone())
    };
    // The question was closed, or not answered yet.
    let (pool, _) = open_old(json!({ "order": ["default", PLAN] }), true).await;
    assert_eq!(pool["leftOut"], json!(["default"]), "{pool}");
    let (pool, _) = open_old(json!({ "order": [PLAN, "default"], "ask": true }), true).await;
    assert_eq!(pool["leftOut"], json!(["default"]), "{pool}");
    // The person put the key behind the plan.
    let (pool, _) = open_old(json!({ "order": [PLAN, "default"] }), true).await;
    assert_eq!((&pool["leftOut"], &pool["payPerUse"]), (&json!([]), &json!(["default"])), "{pool}");
    // The own sign-in was a plan in that order: a key that comes later is not in the pool.
    let (pool, saved) = open_old(json!({ "order": [PLAN, "default"] }), false).await;
    assert_eq!((&pool["leftOut"], &saved["paidIn"]), (&json!([]), &json!([])), "{pool} {saved}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checker_goes_on_with_another_account_when_the_account_of_its_idle_agent_is_used_up() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    world.set(true, &[], Some(&[&second, "default"])).await;
    let watched = &world.agent().await;
    let other = &world.agent().await;
    world.send(watched, "one").await;
    assert_eq!(world.answered(watched, 1).await, vec![second.clone()]);

    lock(&world.provider.limited).insert(second.clone(), SOON_RESET);
    world.send(other, "two").await;
    assert_eq!(world.answered(other, 1).await, vec!["default".to_string()]);

    let input = checkers::StartInput {
        agent_id: watched.clone(),
        message: "go on".into(),
        interval_minutes: 1,
        on_done: false,
        hours: None,
        count: Some(1),
    };
    let now = codebot_db::schema::now_millis();
    let started = world.host.run(move |host| async move { checkers::start(&host, input, None, now) });
    started.await.expect("the agent thread").expect("the checker starts");
    world.host.run(move |host| async move { checkers::tick(&host, now + 61_000).await }).await.expect("a tick");

    assert_eq!(world.answered(watched, 2).await, vec![second.clone(), "default".to_string()]);
}

/// The settings and the usage of the accounts show the account that the agents use now, also when the provider reports
/// a used-up limit after a turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_account_in_use_follows_the_newest_reading() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    world.set(true, &[], Some(&["default", &second])).await;
    wait("the first account is in use", || world.pool()["inUse"] == "default").await;
    let (mut reads, mut since) = (0, Instant::now());
    wait("the end of the pool's own reads", || {
        let now = world.provider.reads.load(Ordering::SeqCst);
        if now != reads {
            (reads, since) = (now, Instant::now());
        }
        reads > 0 && since.elapsed() > Duration::from_millis(500)
    })
    .await;

    lock(&world.provider.readings).insert("default".into(), (100.0, LATE_RESET));
    let used_up = json!({ "rateLimits": { "limitId": "codex", "secondary": { "usedPercent": 100, "windowDurationMins": 10_080, "resetsAt": LATE_RESET } } });
    let client = world.host.providers().current_client("codex").expect("a client");
    world.host.providers().apply_pushed_usage(&client, &used_up);
    wait("the second account is in use", || world.pool()["inUse"] == *second).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_used_up_account_and_one_that_needs_a_sign_in_are_skipped() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let soon = || codebot_db::schema::now_millis() as f64 / 1000.0 + 6.0;
    let second = world.add().await;
    let third = world.add().await;
    world.set(true, &[], Some(&[&second, &third, "default"])).await;
    let agent = &world.agent().await;

    // The first account is used up by its reading (99% is not: it is used completely), the second needs a sign-in.
    lock(&world.provider.signed_out).insert(third.clone());
    world.host.run({
        let third = third.clone();
        move |host| async move { host.providers().provider_instance_changed("codex", &third) }
    })
    .await
    .expect("the agent thread");
    wait("the sign-in is missing", || world.accounts().contains(&(third.clone(), "signed-out".into()))).await;
    let reset = soon();
    lock(&world.provider.readings).insert(second.clone(), (100.0, reset));
    world.host.run({
        let second = second.clone();
        move |host| async move { host.providers().provider_instance_changed("codex", &second) }
    })
    .await
    .expect("the agent thread");
    wait("the second account is read again", || world.accounts().contains(&(second.clone(), "connected".into()))).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    world.send(agent, "one").await;
    assert_eq!(world.answered(agent, 1).await, vec!["default".to_string()]);

    // Its limit starts new: new work goes back to it.
    wait("the reset", || codebot_db::schema::now_millis() as f64 / 1000.0 > reset + 0.5).await;
    world.send(agent, "two").await;
    assert_eq!(world.answered(agent, 2).await, vec!["default".to_string(), second.clone()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_whose_sign_in_ends_during_a_turn_is_skipped() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    world.set(true, &[], Some(&[&second, "default"])).await;
    let agent = &world.agent().await;
    lock(&world.provider.expired).insert(second.clone());
    world.send(agent, "one").await;
    wait("the account is signed out", || world.accounts().contains(&(second.clone(), "signed-out".into()))).await;
    let default = || "default".to_string();
    assert_eq!(world.answered(agent, 1).await, vec![default()], "the next account answers");
    world.send(agent, "two").await;
    assert_eq!(world.answered(agent, 2).await, vec![default(), default()]);
    assert_eq!(*lock(&world.provider.turns), vec![second.clone(), default(), default()]);
}

/// A refused sign-in keeps the agents away from the account for ten minutes. A new sign-in ends that at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_goes_back_to_an_account_after_its_new_sign_in() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    world.set(true, &[], Some(&[&second, "default"])).await;
    let agent = &world.agent().await;
    lock(&world.provider.expired).insert(second.clone());
    world.send(agent, "one").await;
    assert_eq!(world.answered(agent, 1).await, vec!["default".to_string()]);

    lock(&world.provider.expired).clear();
    world.sign_in_again(&second).await;
    wait("the account is signed in", || world.accounts().contains(&(second.clone(), "connected".into()))).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    world.send(agent, "two").await;
    assert_eq!(world.answered(agent, 2).await, vec!["default".to_string(), second.clone()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_goes_back_to_the_first_account_after_the_reset_that_its_turn_named() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    world.set(true, &[], Some(&[&second, "default"])).await;
    let agent = &world.agent().await;

    let reset = codebot_db::schema::now_millis() as f64 / 1000.0 + 5.0;
    lock(&world.provider.limited).insert(second.clone(), reset);
    world.send(agent, "one").await;
    assert_eq!(world.answered(agent, 1).await, vec!["default".to_string()]);
    lock(&world.provider.limited).clear();

    // The gate releases a limit 30 seconds after its reset.
    wait_long("the reset", || codebot_db::schema::now_millis() as f64 / 1000.0 > reset + 33.0).await;
    world.send(agent, "two").await;
    assert_eq!(world.answered(agent, 2).await, vec!["default".to_string(), second.clone()]);
}

async fn wait_long(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(90);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn reading(used: f64, resets: f64) -> Option<Value> {
    Some(json!({ "primary": null, "secondary": { "usedPercent": used, "windowDurationMins": 10_080, "resetsAt": resets } }))
}

#[test]
fn a_limit_of_one_model_skips_the_account_for_that_model_only() {
    let window = |used: f64| json!({ "usedPercent": used, "windowDurationMins": 10_080, "resetsAt": LATE_RESET });
    let claude = |fable: f64| {
        Some(json!({ "primary": null, "secondary": window(20.0), "groups": [
            { "name": "All models", "models": [], "primary": null, "secondary": window(20.0) },
            { "name": "Fable", "models": [], "primary": null, "secondary": window(fable) },
        ] }))
    };
    let candidates = vec![("a".to_string(), claude(100.0)), ("b".to_string(), claude(40.0))];
    let order = vec!["a".to_string(), "b".to_string()];
    let pick = |model: &str| pick_ordered_account(&candidates, &order, "claude", Some(model), Some("a"), 0.0, false);
    assert_eq!(pick("claude-fable-5-2").as_deref(), Some("b"));
    assert_eq!(pick("claude-sonnet-5-6").as_deref(), Some("a"));
}

#[test]
fn all_used_up_tries_the_account_in_use_and_a_reset_returns_to_the_first() {
    let order = vec!["a".to_string(), "b".to_string()];
    let spent = vec![("b".to_string(), reading(100.0, LATE_RESET)), ("a".to_string(), reading(100.0, SOON_RESET))];
    let pick = |now: f64, open_only: bool| pick_ordered_account(&spent, &order, "codex", None, Some("b"), now, open_only);
    assert_eq!(pick(0.0, false).as_deref(), Some("b"));
    assert_eq!(pick(0.0, true), None);
    assert_eq!(pick(SOON_RESET + 1.0, false).as_deref(), Some("a"));
}

impl World {
    fn account_use(&self) -> Value {
        self.row()["accountUse"].clone()
    }

    fn waiting(&self) -> Vec<String> {
        let file = self.folder.join("userData").join("codebot-provider-accounts-v1.json");
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(file).expect("the file")).expect("JSON");
        let mut ids: Vec<String> = saved["uses"]["codex"]["waiting"]
            .as_object()
            .map(|waiting| waiting.keys().cloned().collect())
            .unwrap_or_default();
        ids.sort();
        let shown = self.account_use()["waiting"].as_array().cloned().unwrap_or_default();
        assert!(shown.iter().all(|name| name == "Worker"), "the status names the agents: {shown:?}");
        ids
    }

    fn account_of(&self, agent: &str) -> String {
        let stored = self.host.store().expect("the store").get(agent).expect("the agent");
        stored.get("providerAccountId").and_then(Value::as_str).unwrap_or("default").to_string()
    }

    async fn use_account(&self, account: &str, accept_cost: bool) -> Result<(), String> {
        account_use::use_provider_account(&self.host, "codex", account, accept_cost)
            .await
            .map(drop)
            .map_err(|error| error.message)
    }

    async fn thread_of(&mut self, agent: &str) -> String {
        let before = lock(&self.provider.threads).len();
        self.send(agent, &format!("thread-{before}")).await;
        wait("the turn starts", || lock(&self.provider.threads).len() > before).await;
        self.idle(agent).await;
        lock(&self.provider.threads)[before].clone()
    }
}

fn sorted(ids: &[&String]) -> Vec<String> {
    let mut ids: Vec<String> = ids.iter().map(|id| (*id).clone()).collect();
    ids.sort();
    ids
}

async fn three_agents_on_default(world: &mut World) -> ([String; 3], [String; 3]) {
    let agents = [world.agent().await, world.agent().await, world.agent().await];
    let mut threads = Vec::new();
    for agent in &agents {
        threads.push(world.thread_of(agent).await);
    }
    lock(&world.provider.turns).clear();
    (agents, threads.try_into().expect("three threads"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_agents_move_to_the_chosen_account_and_busy_ones_when_their_work_ends() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    let ([idle, working, background], [_, working_thread, background_thread]) = three_agents_on_default(&mut world).await;
    assert_eq!(world.account_use()["inUse"], json!("default"));

    lock(&world.provider.held).insert(working_thread.clone());
    world.send(&working, "long").await;
    wait("the long turn starts", || lock(&world.provider.turns).len() == 1).await;
    lock(&world.provider.busy_threads).insert(background_thread.clone());

    world.use_account(&second, false).await.expect("the account is used");
    assert_eq!(world.account_of(&idle), second);
    assert_eq!(world.account_of(&working), "default");
    assert_eq!(world.account_of(&background), "default");
    assert_eq!(world.waiting(), sorted(&[&working, &background]));
    assert_eq!(world.account_use()["inUse"], json!(second));
    assert_eq!(world.account_use()["moved"], json!(3));
    assert_eq!(world.pool()["order"], json!([second, "default"]));
    assert!(lock(&world.provider.released).is_empty(), "no session with work was closed");

    world.send(&idle, "after").await;
    wait("the idle agent answers", || lock(&world.provider.turns).len() == 2).await;
    assert_eq!(lock(&world.provider.turns)[1], second);
    world.idle(&idle).await;

    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(world.account_of(&working), "default", "a turn keeps its account");
    lock(&world.provider.held).clear();
    world.idle(&working).await;
    world.send(&working, "next").await;
    wait("the next message runs on the new account", || lock(&world.provider.turns).len() == 3).await;
    assert_eq!(lock(&world.provider.turns)[2], second);
    world.idle(&working).await;

    world.send(&background, "meanwhile").await;
    wait("the agent with background work answers", || lock(&world.provider.turns).len() == 4).await;
    assert_eq!(lock(&world.provider.turns)[3], "default", "background work keeps the old session");
    world.idle(&background).await;
    assert_eq!(world.waiting(), vec![background.clone()]);
    assert!(lock(&world.provider.released).is_empty());

    lock(&world.provider.busy_threads).clear();
    wait("the last agent changes", || world.waiting().is_empty()).await;
    assert_eq!(world.account_of(&background), second);
    world.send(&background, "later").await;
    wait("it answers", || lock(&world.provider.turns).len() == 5).await;
    assert_eq!(lock(&world.provider.turns)[4], second);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_change_survives_a_restart_and_another_choice_replaces_it() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    let ([first, deleted, kept], [first_thread, deleted_thread, kept_thread]) = three_agents_on_default(&mut world).await;
    lock(&world.provider.busy_threads).extend([first_thread.clone(), deleted_thread, kept_thread]);

    world.use_account(&second, false).await.expect("the account is used");
    assert_eq!(world.waiting(), sorted(&[&first, &deleted, &kept]));

    world.use_account("default", false).await.expect("the choice is taken back");
    assert!(world.waiting().is_empty(), "nobody has to change back");

    world.use_account(&second, false).await.expect("the account is used again");
    world.client.call("agent:delete", json!(deleted)).await;
    wait("a deleted agent is not waited for", || world.waiting() == sorted(&[&first, &kept])).await;

    let file = folder.path().join("userData").join("codebot-provider-accounts-v1.json");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(file).expect("the file")).expect("JSON");
    let waiting: Vec<&String> = saved["uses"]["codex"]["waiting"].as_object().expect("saved").keys().collect();
    assert_eq!(waiting.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_at_its_limit_signed_out_or_billed_per_request_is_not_taken_at_once() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = open(folder.path());
    lock(&world.provider.keys).insert("default".into());
    world.start().await;
    let second = world.add().await;
    let third = world.add().await;
    lock(&world.provider.readings).insert(second.clone(), (100.0, LATE_RESET));
    let changed = second.clone();
    world.host.run(move |host| async move { host.providers().provider_instance_changed("codex", &changed) }).await.expect("check");
    wait("the account is read again", || {
        world.accounts().iter().any(|(id, state)| *id == second && state == "connected")
    })
    .await;
    world.host.run(|host| async move { host.providers().read_pool_usage("codex").await }).await.expect("usage");

    let refused = world.use_account(&second, false).await.expect_err("at its limit");
    assert!(refused.contains("usage limit"), "{refused}");
    let blocked = world.account_use()["blocked"].clone();
    assert_eq!(blocked, json!([{ "accountId": second, "reason": "limit", "resetsAt": LATE_RESET }]));

    let refused = world.use_account("default", false).await.expect_err("it costs money");
    assert!(refused.contains("costs money"), "{refused}");
    assert_eq!(world.account_use()["paid"], json!(["default"]));
    world.use_account("default", true).await.expect("the person agreed");
    assert_eq!(world.account_use()["paid"], json!([]));
    assert_eq!(world.pool()["order"][0], json!("default"));
    let _ = third;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_pool_the_agents_and_new_ones_use_the_chosen_account() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    world.set(false, &[], None).await;
    let agent = world.agent().await;

    world.use_account(&second, false).await.expect("the account is used");
    assert_eq!(world.account_of(&agent), second);
    assert_eq!(world.pool(), Value::Null, "the pool stays off");
    assert_eq!(world.account_use()["inUse"], json!(second));

    world.send(&agent, "one").await;
    assert_eq!(world.answered(&agent, 1).await, vec![second.clone()]);

    let new = world.make_agent().await;
    wait("the new agent answers", || lock(&world.provider.turns).len() == 2).await;
    assert_eq!(world.account_of(&new), second);
    assert_eq!(lock(&world.provider.turns)[1], second);
}

impl World {
    async fn queue(&mut self, agent: &str, text: &str) {
        let input = json!({ "agentId": agent, "text": text, "clientMessageId": format!("client-{text}"), "busyMessageMode": "queue" });
        self.client.call("agent:send-message", input).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn messages_that_wait_in_the_queue_of_a_working_agent_run_on_the_chosen_account() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = open(folder.path());
    world.start().await;
    let second = world.add().await;
    let ([idle, working, _], [_, working_thread, _]) = three_agents_on_default(&mut world).await;

    lock(&world.provider.held).insert(working_thread);
    world.send(&working, "long").await;
    wait("the long turn starts", || lock(&world.provider.turns).len() == 1).await;
    world.queue(&working, "queued-one").await;
    world.queue(&working, "queued-two").await;
    world.use_account(&second, false).await.expect("the account is used");
    assert_eq!(world.account_of(&idle), second);
    assert_eq!(world.account_of(&working), "default", "a turn keeps its account");

    lock(&world.provider.held).clear();
    wait("the queued messages run", || lock(&world.provider.turns).len() >= 2).await;
    world.idle(&working).await;
    let turns = lock(&world.provider.turns).clone();
    assert_eq!(turns[0], "default");
    assert!(turns[1..].iter().all(|account| *account == second), "the queue runs on the chosen account: {turns:?}");
    wait("nothing waits", || world.waiting().is_empty()).await;
    assert_eq!(world.account_of(&working), second);
}
