//! A chat of an agent sends a message to another chat of the same agent, through the real tool router, the real
//! mailbox and the real drain, on a fake Codex: thread -> main chat while the main chat is idle and while it is busy,
//! then the one reply back. A "TOOLCALL {json}" line in a message makes the fake Codex call that tool in its turn;
//! a delivered message that asks for a reply makes it answer with `send_message`, as the framing tells it.
use async_trait::async_trait;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::ports::Answer;
use codebot_agent_host::providers::runtime::{CliLookup, provider_for_agent};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::host::HostHooks;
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
    turns: AtomicU64,
    threads: AtomicU64,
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
    next_call: AtomicU64,
}

impl FakeCodex {
    /// The notifications of a turn, after its `turn/start` answer (a separate thread, as a process writes them later).
    /// A message with "hang" starts a turn that runs until `turn/interrupt`.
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
            "thread/start" => json!({ "thread": { "id": format!("thr_{}", self.threads.fetch_add(1, Ordering::SeqCst) + 1) } }),
            "thread/resume" => json!({ "thread": { "id": params["threadId"] } }),
            "turn/start" => {
                let turn = format!("turn_{}", self.turns.fetch_add(1, Ordering::SeqCst) + 1);
                let hang = params.to_string().contains("hang");
                let subagent = params.to_string().contains("fake-subagent-run");
                let text = params["input"]
                    .as_array()
                    .map(|items| items.iter().filter_map(|item| item["text"].as_str()).collect::<Vec<_>>().join("\n"))
                    .unwrap_or_default();
                lock(&self.log.turns).push((params["threadId"].as_str().unwrap_or_default().into(), turn.clone(), text.clone()));
                self.run_turn(params["threadId"].clone(), turn.clone(), hang, subagent, text);
                json!({ "turn": { "id": turn, "status": "inProgress" } })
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

#[derive(Default)]
struct FakeFactory {
    requests: Arc<Mutex<Vec<String>>>,
    log: Arc<Log>,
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
            turns: AtomicU64::new(0),
            requests: Arc::clone(&self.requests),
            started: Arc::default(),
            threads: AtomicU64::new(0),
            log: self.log.clone(),
        }))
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
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        if answer(&conversation).as_deref() == Some("hello") && conversation["activeTurnId"].is_null() {
            return;
        }
        assert!(Instant::now() < deadline, "the first turn of the main chat did not end: {conversation}");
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
