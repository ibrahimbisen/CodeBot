//! A turn that the provider does not start: the reason decides what happens with the message (`startDelivery` and
//! `ensureThread` of the TypeScript app). The real request server, mailbox, drain and thread engine run on a scripted
//! provider that refuses one request of each scripted method.
use async_trait::async_trait;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::runtime::CliLookup;
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use serde_json::{Value, json};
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

struct FakeLookup;

impl CliLookup for FakeLookup {
    fn choose(
        &self,
        cli_provider: &str,
        _bundled: Option<String>,
        _prefer_installed: bool,
        _installed_chosen: bool,
    ) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        let cli = CliInfo {
            executable: format!("/fake/bin/{cli_provider}"),
            version: "9.9.9".into(),
            source: CliSource::System,
            launch_path: None,
            incomplete: false,
        };
        Box::pin(async move { Ok(InstalledFirstChoice { cli, passed_over: None }) })
    }
}

/// What the provider got and what it refuses.
#[derive(Default)]
struct Script {
    /// `(method, thread)` of each request.
    requests: Mutex<Vec<(String, String)>>,
    /// The next request of the method fails like this, once.
    refusals: Mutex<Vec<(String, ClientFailure)>>,
    turns: AtomicU64,
    threads: AtomicU64,
    /// The threads with a running turn.
    busy: Mutex<Vec<String>>,
}

impl Script {
    fn refuse(&self, method: &str, failure: ClientFailure) {
        lock(&self.refusals).push((method.to_string(), failure));
    }

    fn threads_of(&self, method: &str) -> Vec<String> {
        lock(&self.requests).iter().filter(|(name, _)| name == method).map(|(_, thread)| thread.clone()).collect()
    }
}

struct FakeCodex {
    provider: String,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
    script: Arc<Script>,
}

impl FakeCodex {
    fn run_turn(&self, thread: Value, turn: String) {
        let sender = self.sender.clone();
        let script = Arc::clone(&self.script);
        let busy = thread.as_str().unwrap_or_default().to_string();
        lock(&script.busy).push(busy.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let note = |method: &str, params: Value| {
                let _ = sender.send(RuntimeEvent::Notification { method: method.into(), params });
            };
            let text = format!("answer of {turn}");
            note("turn/started", json!({ "threadId": thread, "turn": { "id": turn } }));
            note(
                "item/completed",
                json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": format!("msg_{turn}"), "text": text } }),
            );
            lock(&script.busy).retain(|thread| *thread != busy);
            note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }));
        });
    }
}

#[async_trait]
impl RuntimeClient for FakeCodex {
    fn provider(&self) -> &str {
        &self.provider
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities { provider: self.provider.clone(), ..Capabilities::default() }
    }
    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    fn start(&self) -> Result<(), String> {
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn request(&self, method: &str, params: Value, _timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        let thread = params["threadId"].as_str().unwrap_or_default().to_string();
        lock(&self.script.requests).push((method.to_string(), thread.clone()));
        {
            let mut refusals = lock(&self.script.refusals);
            if let Some(at) = refusals.iter().position(|(name, _)| name == method) {
                return Err(refusals.remove(at).1);
            }
        }
        Ok(match method {
            "turn/steer" if !lock(&self.script.busy).contains(&thread) => return Err(rpc("no active turn to steer")),
            "initialize" => json!({ "userAgent": "fake-codex/0" }),
            "account/read" => json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } }),
            "model/list" => json!({ "data": [{ "id": "gpt-5.5", "model": "gpt-5.5", "displayName": "GPT-5.5" }], "nextCursor": null }),
            "thread/start" => json!({ "thread": { "id": format!("thr_{}", self.script.threads.fetch_add(1, Ordering::SeqCst) + 1) } }),
            "thread/resume" | "thread/unarchive" => json!({ "thread": { "id": params["threadId"] } }),
            "turn/start" => {
                let turn = format!("turn_{}", self.script.turns.fetch_add(1, Ordering::SeqCst) + 1);
                self.run_turn(params["threadId"].clone(), turn.clone());
                json!({ "turn": { "id": turn, "status": "inProgress" } })
            }
            _ => json!({}),
        })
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

#[derive(Default)]
struct FakeFactory {
    script: Arc<Script>,
}

impl ClientFactory for FakeFactory {
    fn create(
        &self,
        provider: &str,
        _cli: &CliInfo,
        _request_timeout: Duration,
        _context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        let (sender, receiver) = mpsc::unbounded_channel();
        Ok(Arc::new(FakeCodex {
            provider: provider.to_string(),
            sender,
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
            script: Arc::clone(&self.script),
        }))
    }
}

/// A client of the request server, as the app window is one.
struct Client {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    next_id: u64,
    events: Vec<Value>,
}

impl Client {
    fn start(registry: Registry) -> Self {
        let (client, server) = tokio::io::duplex(1 << 20);
        let (server_read, server_write) = tokio::io::split(server);
        tokio::spawn(serve(BufReader::new(server_read), server_write, registry, ServerConfig::default(), CancellationToken::new()));
        let (read, write) = tokio::io::split(client);
        Self { write, lines: BufReader::new(read).lines(), next_id: 0, events: Vec::new() }
    }

    async fn call(&mut self, method: &str, payload: Value) -> Result<Value, Value> {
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
            if frame.get("event").and_then(Value::as_str) == Some("agent:event") {
                self.events.push(frame["payload"]["event"].clone());
            } else if frame.get("id") == Some(&json!(id)) {
                return match frame.get("error") {
                    Some(error) => Err(error.clone()),
                    None => Ok(frame["result"].clone()),
                };
            }
        }
    }

    async fn conversation(&mut self) -> Value {
        self.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation")
    }

    fn errors(&self) -> Vec<&Value> {
        self.events.iter().filter(|event| event["type"] == "error").collect()
    }
}

struct App {
    _folder: tempfile::TempDir,
    host: Arc<AgentHost>,
    script: Arc<Script>,
    client: Client,
}

fn open_host(folder: &Path) -> (Arc<AgentHost>, Arc<Script>) {
    let config = AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    };
    let host = AgentHost::with_hooks(config, HostHooks { start_on_first_call: true, ..HostHooks::default() });
    let factory = Arc::new(FakeFactory::default());
    let script = Arc::clone(&factory.script);
    host.providers().set_cli_lookup(Arc::new(FakeLookup));
    host.providers().set_client_factory(factory);
    (host, script)
}

impl App {
    fn open() -> Self {
        let folder = tempfile::tempdir().expect("a temp folder");
        let (host, script) = open_host(folder.path());
        let mut registry = Registry::new();
        codebot_agent_host::register(&mut registry, &host);
        Self { _folder: folder, host, script, client: Client::start(registry) }
    }

    /// The id of the delivery of the message.
    async fn send(&mut self, text: &str) -> String {
        let receipt = self.client.call("agent:send-message", json!({ "agentId": "agent-1", "text": text })).await.expect("queued");
        receipt["deliveries"][0]["id"].as_str().expect("a delivery").to_string()
    }

    fn delivery(&self, id: &str) -> Value {
        self.host.mailbox().with(|mailbox| mailbox.get_delivery(id)).ok().flatten().unwrap_or(Value::Null)["delivery"].clone()
    }

    async fn until_status(&mut self, id: &str, status: &str, limit: Duration) -> Value {
        let deadline = Instant::now() + limit;
        loop {
            let conversation = self.client.conversation().await;
            let delivery = self.delivery(id);
            if delivery["status"] == status {
                return conversation;
            }
            assert!(
                Instant::now() < deadline,
                "the message is not {status}: {delivery}\nrequests: {:?}\nerrors: {:?}",
                lock(&self.script.requests),
                self.client.errors()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn first_answer(&mut self) {
        let first = self.send("first").await;
        self.until_status(&first, "completed", Duration::from_secs(20)).await;
    }
}

fn rpc(message: &str) -> ClientFailure {
    ClientFailure::Rpc { code: -32600, message: message.into(), data: None }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_goes_to_a_new_session_when_codex_lost_the_old_one() {
    let mut app = App::open();
    app.first_answer().await;
    app.script.refuse("turn/start", rpc("thread not found: thr_1"));
    app.script.refuse("thread/resume", rpc("no rollout found for thread id thr_1"));

    let second = app.send("second").await;
    app.until_status(&second, "completed", Duration::from_secs(20)).await;
    assert_eq!(app.script.threads_of("turn/start"), ["thr_1", "thr_1", "thr_2"]);
    assert!(app.client.errors().is_empty(), "{:?}", app.client.errors());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archived_session_opens_again() {
    let mut app = App::open();
    app.first_answer().await;
    app.script.refuse("turn/start", rpc("session thr_1 is archived"));

    let second = app.send("second").await;
    app.until_status(&second, "completed", Duration::from_secs(20)).await;
    assert_eq!(app.script.threads_of("turn/start"), ["thr_1", "thr_1", "thr_1"]);
    assert_eq!(app.script.threads_of("thread/resume"), ["thr_1"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_without_an_answer_in_time_does_not_fail_the_message_at_once() {
    let mut app = App::open();
    app.first_answer().await;
    app.script.refuse("turn/start", ClientFailure::Timeout { provider_name: "Codex".into(), method: "turn/start".into() });

    let second = app.send("second").await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.client.errors().is_empty() {
        assert!(Instant::now() < deadline, "no note about the start: {:?}", lock(&app.script.requests));
        app.client.conversation().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(app.client.errors()[0]["code"], "delivery_start_unconfirmed", "{:?}", app.client.errors());
    assert_ne!(app.delivery(&second)["status"], "failed", "the turn may still run");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_waits_when_the_provider_just_stopped() {
    let mut app = App::open();
    app.first_answer().await;
    app.script.refuse("turn/start", ClientFailure::Stopped("Codex App Server is not running.".into()));

    let second = app.send("second").await;
    app.until_status(&second, "completed", Duration::from_secs(40)).await;
    assert!(app.client.errors().is_empty(), "{:?}", app.client.errors());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_tries_again_when_the_session_still_ends_a_stopped_turn() {
    let mut app = App::open();
    app.first_answer().await;
    app.script.refuse("turn/start", ClientFailure::SessionBusy("Codex is still stopping another turn in this session.".into()));

    let second = app.send("second").await;
    app.until_status(&second, "completed", Duration::from_secs(40)).await;
    assert!(app.client.errors().is_empty(), "{:?}", app.client.errors());
}
