//! A chat of an agent sends a message to another chat of the same agent, through the real tool router, the real
//! mailbox and the real drain, on a fake Codex: thread -> main chat while the main chat is idle and while it is busy,
//! then the one reply back. A "TOOLCALL {json}" line in a message makes the fake Codex call that tool in its turn;
//! a delivered message that asks for a reply makes it answer with `send_message`, as the framing tells it.
use async_trait::async_trait;
use codebot_agent_host::attention::vault::AgentVault;
use codebot_agent_host::engine_routes::thread_ports::set_option_source;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::ports::Answer;
use codebot_agent_host::providers::runtime::{CliLookup, provider_for_agent};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::{AgentBrowser, AgentBrowserCall, AgentChat, AgentService, AppServices, ServiceError};
use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_db::endpoints::MainDb;
use codebot_db::memory::{AgentMemoryStore, SaveInput};
use codebot_runtime::agent_client::Capabilities;
use codebot_runtime::attention_approvals::registry::PortError;
use codebot_runtime::tools::net::BoxFuture as VaultFuture;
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

/// Every provider CLI is found.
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

/// The Codex app server of `fake-codex.rs`, in process.
struct FakeCodex {
    provider: String,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
    requests: Arc<Mutex<Vec<String>>>,
    /// Turns whose `turn/started` was sent: a process never ends a turn before it announced it.
    started: Arc<Mutex<Vec<String>>>,
    log: Arc<Log>,
}

/// What the tests read: the text of each turn and the answers of the tool calls.
#[derive(Default)]
pub struct Log {
    /// `(provider thread id, turn id, input text)` of each `turn/start`.
    turns: Mutex<Vec<(String, String, String)>>,
    /// The answers of `item/tool/call`, by call id.
    answers: Mutex<Vec<(String, Value)>>,
    steers: Mutex<Vec<String>>,
    next_call: AtomicU64,
    next_turn: AtomicU64,
    next_thread: AtomicU64,
}

fn input_text(params: &Value) -> String {
    let items = params["input"].as_array().into_iter().flatten();
    items.filter_map(|item| item["text"].as_str()).collect::<Vec<_>>().join("\n")
}

impl FakeCodex {
    /// The notifications of a turn, after its `turn/start` answer (a separate thread, as a process writes them later).
    /// A message with "please hang" starts a turn that runs until `turn/interrupt`.
    fn run_turn(&self, thread: Value, turn: String, hang: bool, subagent: bool, text: String) {
        let sender = self.sender.clone();
        let started = self.started.clone();
        let log = self.log.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let note = |method: &str, params: Value| {
                let _ = sender.send(RuntimeEvent::Notification { method: method.into(), params });
            };
            note("turn/started", json!({ "threadId": thread, "turn": { "id": turn } }));
            lock(&started).push(turn.clone());
            if hang {
                return;
            }
            // The tool calls of this turn: one a person asked for, or the reply that a framed message asks for.
            let mut calls: Vec<Value> = Vec::new();
            if let Some(at) = text.find("TOOLCALL ").filter(|_| !text.starts_with("This message comes from")) {
                let line = text[at + 9..].lines().next().unwrap_or_default();
                calls.push(serde_json::from_str(line).unwrap_or_else(|e| panic!("TOOLCALL not JSON {e}: {text}")));
            }
            if text.contains("The other chat asks for one reply.") {
                let find = |marker: &str| {
                    let at = text.find(marker).expect(marker) + marker.len();
                    text[at..].split(['"', '\n']).next().unwrap_or_default().to_string()
                };
                calls.push(json!({ "tool": "send_message", "arguments": {
                    "recipientAgentIds": ["agent-1"],
                    "taskId": find("taskId \""),
                    "replyToMessageId": find("Message ID: "),
                    "expectsReply": false,
                    "text": "the reply",
                } }));
            }
            for call in calls {
                let call_id = format!("call-{}", log.next_call.fetch_add(1, Ordering::SeqCst) + 1);
                let _ = sender.send(RuntimeEvent::Request {
                    id: json!(format!("req-{call_id}")),
                    method: "item/tool/call".into(),
                    params: json!({ "threadId": thread, "turnId": turn, "callId": call_id, "namespace": "codebot",
                        "tool": call["tool"], "arguments": call["arguments"] }),
                });
                for _ in 0..500 {
                    if lock(&log.answers).iter().any(|(id, _)| *id == call_id) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            if subagent {
                let subagents = json!([{
                    "id": "sub_1", "title": "Read the logs", "agentType": null, "prompt": null, "status": "running",
                    "startedAt": "2026-12-11T10:00:00.000Z", "endedAt": null, "steps": [], "error": null, "background": true
                }]);
                note("turn/subagents/updated", json!({ "threadId": thread, "turnId": turn, "subagents": subagents }));
                return;
            }
            note(
                "item/started",
                json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": "msg_1", "text": "" } }),
            );
            note("item/agentMessage/delta", json!({ "threadId": thread, "turnId": turn, "itemId": "msg_1", "delta": "hello" }));
            note(
                "item/completed",
                json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": "msg_1", "text": "hello" } }),
            );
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
        lock(&self.requests).push(method.to_string());
        Ok(match method {
            "initialize" => json!({ "userAgent": "fake-codex/0" }),
            "account/read" => json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } }),
            "model/list" => json!({
                "data": [{ "id": "gpt-5.5", "model": "gpt-5.5", "displayName": "GPT-5.5" }],
                "nextCursor": null,
            }),
            "thread/start" => json!({ "thread": { "id": format!("thr_{}", self.log.next_thread.fetch_add(1, Ordering::SeqCst) + 1) } }),
            "thread/resume" => json!({ "thread": { "id": params["threadId"] } }),
            "turn/start" => {
                let turn = format!("turn_{}", self.log.next_turn.fetch_add(1, Ordering::SeqCst) + 1);
                let hang = params.to_string().contains("please hang");
                let subagent = params.to_string().contains("fake-subagent-run");
                let text = input_text(&params);
                lock(&self.log.turns).push((params["threadId"].as_str().unwrap_or_default().into(), turn.clone(), text.clone()));
                self.run_turn(params["threadId"].clone(), turn.clone(), hang, subagent, text);
                json!({ "turn": { "id": turn, "status": "inProgress" } })
            }
            "turn/steer" => {
                lock(&self.log.steers).push(input_text(&params));
                json!({ "turnId": params["expectedTurnId"] })
            }
            "turn/interrupt" => {
                let note = json!({ "threadId": params["threadId"], "turn": { "id": params["turnId"], "status": "interrupted" } });
                let (sender, started, turn) = (self.sender.clone(), self.started.clone(), params["turnId"].as_str().unwrap_or_default().to_string());
                // The answer comes now; the turn ends after its `turn/started` (a stop right after `turn/start` arrives first).
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        if lock(&started).contains(&turn) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let _ = sender.send(RuntimeEvent::Notification { method: "turn/completed".into(), params: note });
                });
                json!({})
            }
            _ => json!({}),
        })
    }
    fn notify(&self, _method: &str, _params: Option<Value>) {}
    fn respond(&self, id: &Value, result: Value) {
        let call_id = id.as_str().unwrap_or_default().trim_start_matches("req-").to_string();
        lock(&self.log.answers).push((call_id, result));
    }
    fn respond_error(&self, _id: &Value, _code: i64, _message: &str, _data: Option<Value>) {}
    async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.receiver).take()
    }
}

impl FakeCodex {
    fn crash(&self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.sender.send(RuntimeEvent::Exit { message: "The process ended.".into(), detail: None, process_exit: true });
    }
}

#[derive(Default)]
struct FakeFactory {
    requests: Arc<Mutex<Vec<String>>>,
    log: Arc<Log>,
    clients: Mutex<Vec<Arc<FakeCodex>>>,
}

impl FakeFactory {
    fn newest(&self) -> Arc<FakeCodex> {
        lock(&self.clients).iter().rev().find(|client| client.provider == "codex").cloned().expect("a client")
    }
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
        let client = Arc::new(FakeCodex {
            provider: provider.to_string(),
            sender,
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
            requests: Arc::clone(&self.requests),
            started: Arc::default(),
            log: self.log.clone(),
        });
        lock(&self.clients).push(client.clone());
        Ok(client)
    }
}

fn open(folder: &Path) -> (Arc<AgentHost>, Arc<FakeFactory>) {
    // As the app with a temp HOME (`crates/core/src/channels/agent.rs`): the service starts at the first call.
    let config = AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    };
    let host = AgentHost::with_hooks(config, HostHooks { start_on_first_call: true, ..HostHooks::default() });
    stand_in_ports(&host);
    let factory = Arc::new(FakeFactory::default());
    host.providers().set_cli_lookup(Arc::new(FakeLookup));
    host.providers().set_client_factory(factory.clone());
    (host, factory)
}

/// The engine ports whose owners have not registered their answers yet, with the TypeScript answer of an app with no
/// duplication, profile save, routine, memory hold, channel or MCP server (the names and owners are in
/// `agent-host.md`). An owner's answer makes its line here unneeded.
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
    // The drain reads the client of `providers.ensureAgentClient` as an id or `{id, provider}` and passes the id on;
    // the provider port answers the encoded client `{$client, provider, ...}`. Until one of them changes, the drain
    // gets `{id: <encoded client>, provider}` here (see integration-health, RT-WIRE3 2026-12-10).
    let weak = Arc::downgrade(host);
    ports.answer_async("drain", "providers.ensureAgentClient", move |request| {
        let agent = request.arg(0).clone();
        let Some(host) = weak.upgrade() else { return Answer::Now(Err("stopped".into())) };
        Answer::Later(Box::pin(async move {
            let client = host.providers().ensure_agent_client(&agent).await.map_err(|error| error.message())?;
            let provider = provider_for_agent(&agent);
            let encoded = host.ports().encode_client(&client, &provider, false);
            Ok(json!({ "id": encoded, "provider": provider }))
        }))
    });
}

/// A client of the request server (the Tauri shell's in-process core, `crates/tauri-shell/src/core.rs`).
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

    /// One request: its result (or its error object), keeping the `agent:event` payloads that came meanwhile.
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
                // The host sends `{ serverId, event }` (`ScopedAgentEvent`).
                self.events.push(frame["payload"]["event"].clone());
            } else if frame.get("id") == Some(&json!(id)) {
                return match frame.get("error") {
                    Some(error) => Err(error.clone()),
                    None => Ok(frame["result"].clone()),
                };
            }
        }
    }
}

/// The assistant's text in a conversation snapshot.
fn answer(snapshot: &Value) -> Option<String> {
    snapshot["messages"].as_array()?.iter().rev().find_map(|message| {
        let role = message.get("role").or_else(|| message.get("author")).and_then(Value::as_str)?;
        (role == "assistant").then(|| message.get("text").and_then(Value::as_str).unwrap_or_default().to_string())
    })
}


async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timeout: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The turns whose input is a framed message of another chat and has this text (the turn of the thread that
/// holds the tool call has the text too, but no frame).
fn turns_with(log: &Log, needle: &str) -> Vec<(String, String, String)> {
    lock(&log.turns)
        .iter()
        .filter(|(_, _, text)| text.contains(needle) && text.contains("comes from another chat of your own agent"))
        .cloned()
        .collect()
}

fn tool_calls_answered(log: &Log) -> Vec<Value> {
    lock(&log.answers).iter().map(|(_, answer)| answer.clone()).collect()
}

fn thread_call(arguments: Value) -> String {
    format!("TOOLCALL {}", json!({ "tool": "send_message", "arguments": arguments }))
}

async fn idle_main(client: &mut Client) {
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "hello" })).await.expect("queued");
    main_is_idle(client).await;
}

async fn main_is_idle(client: &mut Client) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        if answer(&conversation).as_deref() == Some("hello") && conversation["activeTurnId"].is_null() {
            return;
        }
        assert!(Instant::now() < deadline, "the turn of the main chat did not end: {conversation}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The thread asks the main chat for a reply; the main chat answers once; the thread gets the reply and stays quiet.
async fn one_exchange(client: &mut Client, factory: &Arc<FakeFactory>, task_id: &str) {
    let log = &factory.log;
    // The main chat gets the message, framed as from another chat of the agent and not from the user.
    until("the main chat gets the message", || !turns_with(log, "ping from the thread").is_empty()).await;
    let delivered = turns_with(log, "ping from the thread");
    let (main_thread, _, text) = &delivered[0];
    assert!(text.contains("This message comes from another chat of your own agent"), "{text}");
    assert!(text.contains("It is not from the user"), "{text}");
    assert!(text.contains(&format!("taskId \"{task_id}\"")), "{text}");
    assert!(text.contains("The other chat asks for one reply."), "{text}");
    let thread_provider = lock(&log.turns).iter().find(|(_, _, text)| text.contains("TOOLCALL")).expect("thread turn").0.clone();
    assert_ne!(main_thread, &thread_provider);

    // The reply goes back to the thread, as one message that asks for no answer.
    until("the thread gets the reply", || !turns_with(log, "the reply").is_empty()).await;
    let reply = turns_with(log, "the reply");
    let (thread_provider_id, _, reply_text) = &reply[0];
    assert!(reply_text.contains("This message comes from another chat of your own agent"), "{reply_text}");
    assert!(reply_text.contains("Send no reply and no acknowledgement"), "{reply_text}");
    assert!(!reply_text.contains("asks for one reply"), "{reply_text}");
    assert_eq!(thread_provider_id, &thread_provider);

    // The exchange ends: two tool calls (the message and the reply), both accepted, and no further turn follows.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let answers = tool_calls_answered(log);
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert!(answers.iter().all(|answer| answer["success"] == true), "{answers:?}");
    let turns_after = lock(&log.turns).len();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(lock(&log.turns).len(), turns_after, "a turn started after the reply");

    // The main chat shows the message as from the thread (what the screen reads).
    let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
    let shown = conversation["messages"].as_array().expect("messages").iter().find(|message| {
        message["exchange"]["senderChat"]["id"] == json!(task_id)
    });
    assert!(shown.is_some(), "no message with senderChat in the main chat: {conversation}");
    assert_ne!(shown.expect("message")["author"], "you");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_messages_an_idle_main_chat_and_gets_one_reply() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let text = thread_call(json!({ "recipientAgentIds": ["agent-1"], "taskId": "main", "text": "ping from the thread", "expectsReply": true }));
    let task = client.call("agent:tasks:start", json!({ "agentId": "agent-1", "text": text, "clientMessageId": "t1" })).await.expect("thread");
    let task_id = task["id"].as_str().expect("task id").to_string();
    one_exchange(&mut client, &factory, &task_id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_messages_a_busy_main_chat_and_the_message_waits_for_its_next_turn() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
    let turn_id = loop {
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        if let Some(turn) = conversation["activeTurnId"].as_str() {
            break turn.to_string();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let text = thread_call(json!({ "recipientAgentIds": ["agent-1"], "taskId": "main", "text": "ping from the thread", "expectsReply": true }));
    let task = client.call("agent:tasks:start", json!({ "agentId": "agent-1", "text": text, "clientMessageId": "t1" })).await.expect("thread");
    let task_id = task["id"].as_str().expect("task id").to_string();

    // The tool accepted the message, and the busy main chat has not started a turn for it.
    until("the tool answered", || !tool_calls_answered(&factory.log).is_empty()).await;
    let first = tool_calls_answered(&factory.log)[0].to_string();
    assert!(first.contains("queued"), "{first}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(turns_with(&factory.log, "ping from the thread").is_empty(), "the message must wait");

    // The turn of the main chat ends; the queued message then runs, and the exchange completes.
    client.call("agent:interrupt", json!({ "agentId": "agent-1", "turnId": turn_id })).await.expect("interrupt");
    one_exchange(&mut client, &factory, &task_id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_main_chat_messages_a_thread_that_the_user_opened() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let task = client
        .call("agent:tasks:start", json!({ "agentId": "agent-1", "text": "a quiet thread", "clientMessageId": "t1" }))
        .await
        .expect("thread");
    let task_id = task["id"].as_str().expect("task id").to_string();
    until("the thread ends its first turn", || !turns_with_any(&factory.log, "a quiet thread").is_empty()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let call = thread_call(json!({ "recipientAgentIds": ["agent-1"], "taskId": task_id, "text": "hello thread" }));
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": call })).await.expect("queued");
    until("the thread gets the message", || !turns_with(&factory.log, "hello thread").is_empty()).await;
    let text = &turns_with(&factory.log, "hello thread")[0].2;
    assert!(text.contains("\"Main chat\""), "{text}");
    assert!(text.contains("Send no reply and no acknowledgement"), "{text}");
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(tool_calls_answered(&factory.log).len(), 1, "no reply follows a message that asks for none");
}

fn turns_with_any(log: &Log, needle: &str) -> Vec<(String, String, String)> {
    lock(&log.turns).iter().filter(|(_, _, text)| text.contains(needle)).cloned().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_channel_result_returns_to_the_agent_that_asked_for_it() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let worker_id = make_worker(&mut client).await;
    let draft = json!({ "name": "room", "title": "Room", "instructions": "", "members": [{ "agentId": worker_id }], "leadAgentId": worker_id });
    client
        .call("agent:channels:command", json!({ "type": "save", "operationId": "s1", "channelId": "c1", "draft": draft }))
        .await
        .expect("a channel");
    let request = json!({ "operationId": "h1", "channelId": "c1", "text": "count the files", "recipientAgentIds": [worker_id],
        "senderAgentId": "agent-1" });
    host.run(move |host| async move { codebot_agent_host::tools::channel_agent::handoff(&host, &request).await })
        .await
        .expect("the host runs")
        .expect("the request is in the channel");

    let returned = "This answers your codebot.send_to_channel request.";
    until("the asking agent gets the result", || !turns_with_any(&factory.log, returned).is_empty()).await;
    let text = turns_with_any(&factory.log, returned)[0].2.clone();
    assert!(text.contains("Channel: room (c1)"), "{text}");
    assert!(text.contains("\nhello"), "{text}");
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(turns_with_any(&factory.log, returned).len(), 1, "the result came more than once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_waits_for_a_webhook_and_the_event_wakes_it() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let owner = json!({ "kind": "agent", "id": "agent-1" });
    let input = json!({ "name": "Build", "instruction": "A build ended", "active": true, "timezone": "UTC",
        "trigger": { "kind": "webhook", "eventType": "build", "filters": [], "secretCiphertext": "c2VjcmV0" } });
    let routine = agents.save_routine_record(owner.clone(), None, input).await.expect("a routine");
    let routine_id = routine["id"].as_str().expect("routine id").to_string();

    let call = json!({ "tool": "tool_call", "arguments": { "name": "codebot.await_event",
        "arguments": { "routineId": routine_id, "note": "look at the build log" } } });
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": format!("TOOLCALL {call}") })).await.expect("queued");
    until("the tool answers", || !tool_calls_answered(&factory.log).is_empty()).await;
    let answer = tool_calls_answered(&factory.log)[0].clone();
    assert_eq!(answer["success"], json!(true), "{answer}");
    let waits = client.call("agent:list-waits", json!("agent-1")).await.expect("the waits");
    assert_eq!(waits["waits"].as_array().map(Vec::len), Some(1), "{waits}");

    let event = json!({ "deliveryId": "d-1", "eventType": "build", "data": { "status": "green" },
        "occurredAt": "2026-12-01T10:00:00.000Z", "receivedAt": "2026-12-01T10:00:01.000Z" });
    agents.receive_routine_webhook(owner, &routine_id, event).await.expect("a delivery");
    let wakes = "--- open waits that this run wakes ---";
    until("the event wakes the agent", || !turns_with_any(&factory.log, wakes).is_empty()).await;
    let text = turns_with_any(&factory.log, wakes)[0].2.clone();
    assert!(text.contains("Your note: look at the build log"), "{text}");
    assert!(text.contains("green"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_windows_hear_that_a_question_got_its_answer() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let call = json!({ "tool": "ask_user", "arguments": { "questions": [{ "question": "Which one?" }] } });
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": format!("TOOLCALL {call}") })).await.expect("queued");
    let deadline = Instant::now() + Duration::from_secs(20);
    let prompt = loop {
        let prompts = client.call("agent:list-pending-prompts", Value::Null).await.expect("the prompts");
        if prompts[0].is_object() {
            break prompts[0].clone();
        }
        assert!(Instant::now() < deadline, "no question");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    client.events.clear();
    let question = prompt["questions"][0]["id"].as_str().expect("a question id").to_string();
    let answers = json!({ (question): ["the first"] });
    client
        .call("agent:respond-to-prompt", json!({ "requestId": prompt["requestId"], "answers": answers }))
        .await
        .expect("the answer is taken");
    until("the agent gets the answer", || !tool_calls_answered(&factory.log).is_empty()).await;
    client.call("agent:list-pending-prompts", Value::Null).await.expect("the prompts");
    let told = client.events.iter().any(|event| event["type"] == "runtime-snapshot" && event["snapshot"]["pendingPrompts"] == json!([]));
    assert!(told, "no snapshot without the question: {:?}", client.events.iter().map(|event| event["type"].clone()).collect::<Vec<_>>());
}

#[derive(Default)]
struct OneItemVault {
    filled: Mutex<Vec<(String, String, Vec<String>)>>,
}

impl AgentVault for OneItemVault {
    fn ready(&self) -> bool {
        true
    }
    fn status(&self) -> String {
        "ready".into()
    }
    fn list_for_agent(&self, _agent_id: &str) -> Result<Value, String> {
        Ok(json!({ "logins": [], "cards": [{ "id": "card-1", "label": "Main", "last4": "4242" }], "contacts": [] }))
    }
    fn password_connected(&self) -> bool {
        false
    }
    fn logins_for(&self, _origin: &str, _agent_id: Option<&str>) -> Result<Option<Vec<Value>>, PortError> {
        Ok(None)
    }
    fn secret_for(&self, _login: &str, _origin: &str, _kind: &str, _agent: Option<&str>) -> Result<Option<String>, PortError> {
        Ok(None)
    }
    fn save(&self, _change: &Value, _agent: &Value) -> Result<Value, PortError> {
        Err(PortError::plain("unused"))
    }
    fn save_login(&self, _login: &Value, _agent: &Value) -> Result<Value, PortError> {
        Err(PortError::plain("unused"))
    }
    fn save_api_key(&self, _api_key: &Value, _agent: &Value, _only: bool) -> Result<Value, PortError> {
        Err(PortError::plain("unused"))
    }
    fn add_entered(&self, _item: &Value, _agent: &Value) -> Result<Value, PortError> {
        Err(PortError::plain("unused"))
    }
    fn delete(&self, id: &str, _agent_id: &str) -> Result<Option<Value>, PortError> {
        Ok(Some(json!({ "id": id, "kind": "login", "name": "example.com" })))
    }
    fn card_secret(&self, card_id: &str, agent_id: &str) -> Option<Value> {
        (card_id == "card-1" && agent_id == "agent-1").then(|| {
            json!({ "number": "4242424242424242", "securityCode": "987", "expMonth": 4, "expYear": 2031, "nameOnCard": "Ada Lovelace" })
        })
    }
    fn card_fill_approved(&self, card_id: &str, page: &str, frames: &[String]) -> bool {
        lock(&self.filled).contains(&(card_id.into(), page.into(), frames.to_vec()))
    }
    fn approve_card_fill(&self, card_id: &str, page: &str, frames: &[String]) -> Result<(), PortError> {
        lock(&self.filled).push((card_id.into(), page.into(), frames.to_vec()));
        Ok(())
    }
    fn reload(&self) -> VaultFuture<'_, ()> {
        Box::pin(async {})
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_chat_shows_that_an_agent_deleted_a_vault_item() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    host.attention().set_vault(Some(Arc::new(OneItemVault::default())));
    let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
    let params = json!({ "ownerAgentId": "agent-1", "threadId": conversation["threadId"], "turnId": "turn_1",
        "arguments": { "id": "item-1" } });
    host.run(move |host| async move {
        codebot_agent_host::attention::step(&host, |registry, ports| registry.delete_vault_item_approved(ports, &params).is_ok())
    })
    .await
    .expect("the host runs")
    .expect("the item is deleted");
    let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
    let note = conversation["messages"].as_array().expect("messages").iter().find(|message| message["itemType"] == "vault-change");
    assert!(note.is_some_and(|note| note["text"].as_str().is_some_and(|text| text.contains("example.com"))), "{conversation}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_makes_a_new_agent_after_the_user_accepts() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let call = json!({ "tool": "tool_call", "arguments": { "name": "codebot.create_agent", "arguments": {
        "name": "Third", "description": "Helps", "initialMessage": "hello third", "provider": "codex", "model": "gpt-5.5" } } });
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": format!("TOOLCALL {call}") })).await.expect("queued");
    let deadline = Instant::now() + Duration::from_secs(20);
    let request = loop {
        let snapshot = client.call("agent:get-runtime-snapshot", Value::Null).await.expect("the snapshot");
        if snapshot["pendingApprovals"][0].is_object() {
            break snapshot["pendingApprovals"][0]["requestId"].clone();
        }
        assert!(Instant::now() < deadline, "no approval card");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    client.call("agent:respond-to-approval", json!({ "requestId": request, "decision": "accept" })).await.expect("accepted");
    until("the tool answers", || !tool_calls_answered(&factory.log).is_empty()).await;
    let answer = tool_calls_answered(&factory.log)[0].to_string();
    assert!(answer.contains("Third"), "{answer}");
    until("the new agent starts", || !turns_with_any(&factory.log, "hello third").is_empty()).await;
}

struct ShopBrowser;

#[async_trait]
impl AgentBrowser for ShopBrowser {
    async fn handle_dynamic_tool(&self, call: AgentBrowserCall) -> Result<Value, ServiceError> {
        let shop = "https://shop.example.com";
        let frames = [shop.to_string()];
        let cards = call.cards.expect("the cards of the Vault");
        let id = call.args["cardId"].as_str().unwrap_or_default();
        let card = cards.card(id).map(|card| format!("{} {}/{} {} {}", card.number, card.exp_month, card.exp_year, card.name_on_card, card.security_code));
        let known = cards.approved(id, shop, &frames);
        let agreed = match (&card, known) {
            (Some(_), false) => cards.approve(id, shop, &frames).await.map_err(|error| error.message),
            _ => Ok(known),
        };
        let memories = call.site_memories.expect("the memories of the agent")("shop.example.com");
        let expected = card.as_deref() == Some("4242424242424242 4/2031 Ada Lovelace 987");
        let text = json!({ "card": expected, "known": known, "agreed": agreed.ok(), "memories": memories }).to_string();
        Ok(json!({ "success": true, "contentItems": [{ "type": "inputText", "text": text }] }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_browser_tool_gets_the_card_that_the_owner_allows_and_the_memories_of_the_website() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    host.services().install_browser(Arc::new(ShopBrowser));
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    host.attention().set_vault(Some(Arc::new(OneItemVault::default())));
    for (text, site) in [("The cart is under the bag icon", "example.com"), ("Another website", "other.test")] {
        let memory = SaveInput { text: text.into(), origin: "automatic".into(), site: Some(Some(site.into())), ..SaveInput::default() };
        host.with_db(|db| AgentMemoryStore::new(db).save("agent-1", &memory)).expect("the database").expect("a memory");
    }
    let fill = json!({ "tool": "tool_call", "arguments": { "name": "codebot_browser.fill_card", "arguments": {
        "tabId": "tab-1", "cardId": "card-1", "targets": { "number": { "kind": "css", "selector": "#number" } } } } });

    for (round, decision) in [(1, "decline"), (2, "accept"), (3, "")] {
        client.call("agent:send-message", json!({ "agentId": "agent-1", "text": format!("TOOLCALL {fill}") })).await.expect("queued");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !decision.is_empty() {
            let snapshot = client.call("agent:get-runtime-snapshot", Value::Null).await.expect("the snapshot");
            let card = &snapshot["pendingApprovals"][0];
            if card.is_object() {
                assert!(!card.to_string().contains("4242424242424242"), "{card}");
                let answer = json!({ "requestId": card["requestId"], "decision": decision });
                client.call("agent:respond-to-approval", answer).await.expect("the answer is taken");
                break;
            }
            assert!(Instant::now() < deadline, "no approval card: {:?}", tool_calls_answered(&factory.log));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        until("the tool answers", || tool_calls_answered(&factory.log).len() == round).await;
        let answer = tool_calls_answered(&factory.log)[round - 1].clone();
        let text = answer["contentItems"][0]["text"].as_str().unwrap_or_default().to_string();
        let result: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{answer}"));
        assert_eq!((&result["card"], &result["known"], &result["agreed"]), (&json!(true), &json!(round == 3), &json!(round > 1)), "{answer}");
        assert_eq!(result["memories"].as_array().map(Vec::len), Some(1), "{answer}");
        assert_eq!(result["memories"][0]["text"], "The cart is under the bag icon", "{answer}");
        main_is_idle(&mut client).await;
    }
}

#[derive(Default)]
struct TabBrowser {
    shared: Mutex<Vec<String>>,
}

#[async_trait]
impl AgentBrowser for TabBrowser {
    fn tagged_tab(&self, tab_id: &str, agent_id: &str, thread_id: Option<&str>) -> Option<(String, String)> {
        lock(&self.shared).push(format!("{tab_id} {agent_id} {}", thread_id.unwrap_or("none")));
        (tab_id == "tab-1").then(|| ("Cart".to_string(), "https://shop.example.com/cart".to_string()))
    }
    fn unshare_thread(&self, thread_id: &str) {
        lock(&self.shared).push(format!("unshare {thread_id}"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_browser_tab_that_the_user_names_goes_to_the_chat() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let browser = Arc::new(TabBrowser::default());
    host.services().install_browser(browser.clone());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let main_thread = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation")["threadId"].as_str().expect("a thread").to_string();
    let text = "Read @[Old name](tab:tab-1) and @[Gone](tab:tab-2)";
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": text })).await.expect("queued");
    until("the turn starts", || !turns_with_any(&factory.log, "Read ").is_empty()).await;
    let told = turns_with_any(&factory.log, "Read ")[0].2.clone();
    assert!(told.contains("\"Cart\" (browser tabId tab-1, shop.example.com/cart)"), "{told}");
    assert!(told.contains("\"Gone\" (closed browser tab)"), "{told}");
    assert!(lock(&browser.shared).contains(&format!("tab-1 agent-1 {main_thread}")), "{:?}", lock(&browser.shared));

    let task = client
        .call("agent:tasks:start", json!({ "agentId": "agent-1", "text": "a quiet thread", "clientMessageId": "t1" }))
        .await
        .expect("thread");
    until("the thread ends its first turn", || !turns_with_any(&factory.log, "a quiet thread").is_empty()).await;
    let (task_id, thread_id) = (task["id"].as_str().expect("task id"), task["threadId"].as_str().expect("thread id"));
    assert_eq!(host.agent_chat(&main_thread), Some(AgentChat { agent_id: "agent-1".into(), side_thread: None }));
    let side = host.agent_chat(thread_id).expect("the chat of the thread");
    assert_eq!((side.agent_id.as_str(), side.side_thread.map(|(id, _)| id).as_deref()), ("agent-1", Some(task_id)));
    assert_eq!(host.agent_chat("another-thread"), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_that_the_user_sends_into_a_running_turn_brings_its_waits() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let owner = json!({ "kind": "agent", "id": "agent-1" });
    let input = json!({ "name": "Build", "instruction": "A build ended", "active": true, "timezone": "UTC",
        "trigger": { "kind": "webhook", "eventType": "build", "filters": [], "secretCiphertext": "c2VjcmV0" } });
    let routine = agents.save_routine_record(owner.clone(), None, input).await.expect("a routine");
    let routine_id = routine["id"].as_str().expect("routine id").to_string();
    let call = json!({ "tool": "tool_call", "arguments": { "name": "codebot.await_event",
        "arguments": { "routineId": routine_id, "note": "look at the build log" } } });
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": format!("TOOLCALL {call}") })).await.expect("queued");
    until("the tool answers", || !tool_calls_answered(&factory.log).is_empty()).await;
    main_is_idle(&mut client).await;

    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    let event = json!({ "deliveryId": "d-1", "eventType": "build", "data": { "status": "green" },
        "occurredAt": "2026-12-01T10:00:00.000Z", "receivedAt": "2026-12-01T10:00:01.000Z" });
    agents.receive_routine_webhook(owner, &routine_id, event).await.expect("a delivery");
    let deadline = Instant::now() + Duration::from_secs(20);
    let (delivery, turn) = loop {
        let queue = client.call("agent:list-queue", json!("agent-1")).await.expect("the queue");
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        let waiting = queue["deliveries"].as_array().into_iter().flatten().find(|item| item["sender"]["kind"] == "routine" && item["status"] == "queued");
        if let (Some(waiting), true) = (waiting, conversation["activeTurnId"].is_string()) {
            break (waiting["id"].clone(), conversation["activeTurnId"].clone());
        }
        assert!(Instant::now() < deadline, "the event does not wait: {queue}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let steer = json!({ "agentId": "agent-1", "deliveryId": delivery, "expectedTurnId": turn });
    client.call("agent:steer-queued-message", steer).await.expect("steered");
    let told = lock(&factory.log.steers)[0].clone();
    assert!(told.contains("Run type: webhook run") && told.contains("green"), "{told}");
    assert!(told.contains("open waits that this run wakes") && told.contains("Your note: look at the build log"), "{told}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_of_a_workflow_tells_the_agent_how_its_run_started() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let rows = "PRAGMA foreign_keys = OFF;
        INSERT INTO workflow_runs (run_id, workflow_id, number, source, idempotency_key, graph_revision, graph_json, status, started_at, updated_at)
        VALUES ('wf-run-1', 'workflow-1', 1, 'webhook', 'k', 0, '{}', 'running', '2026-12-15T10:00:00.000Z', '2026-12-15T10:00:00.000Z');
        PRAGMA foreign_keys = ON;";
    host.with_db(|db| db.connection().execute_batch(rows)).expect("the database").expect("a workflow run");
    let handoff = json!({
        "run": { "id": "wf-run-1", "routineId": "workflow-1", "routineName": "Weekly report", "scheduledFor": "2026-12-15T10:00:00.000Z" },
        "agentId": "agent-1",
        "text": "Write the weekly report",
        "idempotencyKey": "workflow-step:s1",
    });
    services.agents().enqueue_routine_handoff(handoff).await.expect("the handoff is queued");
    until("the step starts", || !turns_with_any(&factory.log, "Write the weekly report").is_empty()).await;
    let told = turns_with_any(&factory.log, "Write the weekly report")[0].2.clone();
    assert!(told.contains("Run type: webhook run"), "{told}");
}

async fn make_worker(client: &mut Client) -> String {
    let worker = client
        .call(
            "agent:create",
            json!({ "name": "Worker", "description": "Counts files", "avatarSeed": "0b8f0c1e-6f0d-4c57-9d0a-3f1c5b1d7a10", "avatarHue": null,
                "initialMessage": "hello", "provider": "codex", "model": "gpt-5.5", "reasoningEffort": "low" }),
        )
        .await
        .expect("an agent");
    worker["id"].as_str().expect("agent id").to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_over_the_limit_waits_until_a_place_is_free() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let worker_id = make_worker(&mut client).await;
    until("the first turn of the worker", || turns_with_any(&factory.log, "hello").len() == 2).await;
    set_option_source(&host, "turnLimit", Arc::new(|_| json!(1)));

    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    let turn = turn_runs(&mut client).await;
    client.call("agent:send-message", json!({ "agentId": worker_id, "text": "count the files" })).await.expect("queued");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(turns_with_any(&factory.log, "count the files").is_empty(), "two chats work with a limit of one");

    client.call("agent:interrupt", json!({ "agentId": "agent-1", "turnId": turn })).await.expect("interrupt");
    until("the waiting chat starts", || !turns_with_any(&factory.log, "count the files").is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_that_waits_starts_after_the_limit_is_higher() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let worker_id = make_worker(&mut client).await;
    until("the first turn of the worker", || turns_with_any(&factory.log, "hello").len() == 2).await;
    let limit = Arc::new(AtomicU64::new(1));
    let chosen = limit.clone();
    set_option_source(&host, "turnLimit", Arc::new(move |_| json!(chosen.load(Ordering::SeqCst))));

    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    turn_runs(&mut client).await;
    client.call("agent:send-message", json!({ "agentId": worker_id, "text": "count the files" })).await.expect("queued");
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(turns_with_any(&factory.log, "count the files").is_empty(), "two chats work with a limit of one");
    limit.store(2, Ordering::SeqCst);
    until("the waiting chat starts", || !turns_with_any(&factory.log, "count the files").is_empty()).await;
}

async fn turn_runs(client: &mut Client) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        if let Some(turn) = conversation["activeTurnId"].as_str() {
            return turn.to_string();
        }
        assert!(Instant::now() < deadline, "no turn: {conversation}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

const SECOND_ACCOUNT: &str = "a0123456789abcdef";

fn add_second_account(folder: &Path) {
    let accounts = json!({ "version": 1, "accounts": [{ "id": SECOND_ACCOUNT, "provider": "codex", "label": "Second" }], "defaultLabels": {} });
    std::fs::create_dir_all(folder.join("userData")).expect("the data folder");
    std::fs::write(folder.join("userData/codebot-provider-accounts-v1.json"), accounts.to_string()).expect("the accounts");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_goes_on_after_the_own_process_of_its_agent_ended() {
    let folder = tempfile::tempdir().expect("a temp folder");
    add_second_account(folder.path());
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let shared = lock(&factory.clients).len();
    client
        .call("agent:update", json!({ "agentId": "agent-1", "providerAccountId": SECOND_ACCOUNT }))
        .await
        .expect("the agent takes the second account");
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    turn_runs(&mut client).await;
    assert!(lock(&factory.clients).len() > shared, "the agent has no own process");

    factory.newest().crash();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        if conversation["activeTurnId"].is_null() {
            break;
        }
        assert!(Instant::now() < deadline, "the chat still works after its process ended: {conversation}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "after the end" })).await.expect("queued");
    until("the next message starts", || !turns_with_any(&factory.log, "after the end").is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_work_in_a_channel_does_not_stay_open_after_its_process_ended() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let draft = json!({ "name": "room", "title": "Room", "instructions": "", "members": [{ "agentId": "agent-1" }], "leadAgentId": "agent-1" });
    client
        .call("agent:channels:command", json!({ "type": "save", "operationId": "s1", "channelId": "c1", "draft": draft }))
        .await
        .expect("a channel");
    client
        .call("agent:channels:command", json!({ "type": "send", "operationId": "m1", "channelId": "c1", "text": "please hang", "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] }))
        .await
        .expect("a message");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    let tasks = |host: &Arc<AgentHost>| {
        let host = host.clone();
        async move { host.run(|host| async move { codebot_agent_host::channels::store::store(&host).tasks("c1").expect("the tasks") }).await.expect("the host runs") }
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while tasks(&host).await[0]["state"] != "running" {
        assert!(Instant::now() < deadline, "the task does not run");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    factory.newest().crash();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let now = tasks(&host).await;
        if now[0]["state"] == "paused" {
            assert!(now[0]["error"].as_str().is_some_and(|text| !text.is_empty()), "{now:?}");
            break;
        }
        assert!(Instant::now() < deadline, "the task stays open: {now:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn codex_row(status: &Value) -> Value {
    status["providers"].as_array().into_iter().flatten().find(|row| row["id"] == "codex").cloned().unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_that_works_restarts_after_its_turn() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    let turn = turn_runs(&mut client).await;
    let before = lock(&factory.clients).len();

    let status = AgentService::restart_provider(host.as_ref(), "codex").await.expect("the restart waits");
    assert_eq!(codex_row(&status)["restartPending"], true, "{status}");
    let status = AgentService::cancel_provider_restart(host.as_ref(), "codex").await.expect("the restart ends");
    assert!(codex_row(&status)["restartPending"].is_null(), "{status}");
    AgentService::restart_provider(host.as_ref(), "codex").await.expect("the restart waits again");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(lock(&factory.clients).len(), before, "the provider restarted during a turn");

    client.call("agent:interrupt", json!({ "agentId": "agent-1", "turnId": turn })).await.expect("interrupt");
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "after the restart" })).await.expect("queued");
    until("the next message starts", || !turns_with_any(&factory.log, "after the restart").is_empty()).await;
    assert!(lock(&factory.clients).len() > before, "the message went to the old process");
    let status = host.providers().status();
    assert!(codex_row(&status)["restartPending"].is_null(), "{status}");
}
