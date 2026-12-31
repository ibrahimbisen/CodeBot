//! A chat of an agent sends a message to another chat of the same agent, through the real tool router, the real
//! mailbox and the real drain, on a fake Codex: thread -> main chat while the main chat is idle and while it is busy,
//! then the one reply back. A "TOOLCALL {json}" line in a message makes the fake Codex call that tool in its turn;
//! a delivered message that asks for a reply makes it answer with `send_message`, as the framing tells it.
use async_trait::async_trait;
use codebot_agent_host::attention::vault::AgentVault;
use codebot_agent_host::delivery::{parse_send_message, send_message};
use codebot_agent_host::dev_servers::dev_servers;
use codebot_agent_host::engine_routes::thread_ports::set_option_source;
use codebot_agent_host::lifecycle::removal::{AgentPlaces, delete_released_folders};
use codebot_agent_host::mailbox::service::prepare_attachments;
use codebot_agent_host::mailbox::{EnqueueInput, Io};
use codebot_agent_host::member_rules::MemberRules;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::ports::Answer;
use codebot_agent_host::tools::app::{AppCalls, set_app_calls};
use codebot_agent_host::tools::projects::{ProjectTools, set_project_tools};
use codebot_agent_host::providers::runtime::{CliLookup, provider_for_agent};
use codebot_agent_host::providers::{AccountSetup, BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::{AgentBrowser, AgentBrowserCall, AgentChat, AgentService, AppServices, ServiceError};
use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_db::endpoints::MainDb;
use codebot_db::memory::{AgentMemoryStore, SaveInput};
use codebot_runtime::agent_client::{Capabilities, ClientMembers, ContextCompaction};
use codebot_runtime::attention_prompts::plan_approval_question;
use codebot_runtime::attention_approvals::registry::PortError;
use codebot_runtime::tools::net::browser::client::{ClientAgent, ClientBrowser, ClientBrowserFailed, ClientBrowserResult, SharedChrome};
use codebot_runtime::tools::net::BoxFuture as VaultFuture;
use serde_json::{Value, json};
use std::collections::HashSet;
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
    /// The text and the permission mode of each `turn/start` and `turn/steer`.
    modes: Mutex<Vec<(String, Value)>>,
    /// The answer of `account/rateLimits/read`.
    rate_limits: Mutex<Option<Value>>,
    /// The settings of the CLI (`config/read`).
    config: Mutex<Value>,
    /// The turns that the provider lost right after their start ("please vanish").
    lost: Mutex<Vec<String>>,
    /// The reads of the provider's history; `None`: it has no history reader.
    history: Mutex<Option<Vec<Value>>>,
    /// The models are not ready yet, so a start of the provider goes on.
    slow_start: AtomicBool,
    /// The provider tells when it compacts a session.
    tells_compactions: AtomicBool,
    /// The provider compacts a session within the request for it, which has no answer while `slow_compact` is set.
    compacts_in_request: AtomicBool,
    slow_compact: AtomicBool,
    /// The steps of the plan (null: no plan) and the answer (or none) of each next turn.
    plans: Mutex<Vec<(Value, &'static str)>>,
    /// The provider was restarted: "please hang" is a normal message now.
    never_hangs: AtomicBool,
    /// A turn with "please open slowly" gets no answer to its start while this is set.
    slow_open: AtomicBool,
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
            if text.contains("please show the plan") {
                let call_id = format!("card-{}", log.next_call.fetch_add(1, Ordering::SeqCst) + 1);
                let mut question = plan_approval_question(&json!("1. Read. 2. Move."));
                question["id"] = json!("plan");
                let _ = sender.send(RuntimeEvent::Request {
                    id: json!(format!("req-{call_id}")),
                    method: "item/tool/requestUserInput".into(),
                    params: json!({ "threadId": thread, "turnId": turn, "itemId": call_id, "questions": [question] }),
                });
                for _ in 0..500 {
                    if lock(&log.answers).iter().any(|(id, _)| *id == call_id) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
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
            let planned = {
                let mut plans = lock(&log.plans);
                (!plans.is_empty()).then(|| plans.remove(0))
            };
            let said = planned.as_ref().map_or("hello", |(_, said)| *said);
            if let Some((steps, _)) = planned.filter(|(steps, _)| !steps.is_null()) {
                note("turn/plan/updated", json!({ "threadId": thread, "turnId": turn, "plan": steps }));
            }
            if !said.is_empty() {
                let item = |text: &str| json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": format!("msg_{turn}"), "text": text } });
                note("item/started", item(""));
                note("item/agentMessage/delta", json!({ "threadId": thread, "turnId": turn, "itemId": format!("msg_{turn}"), "delta": said }));
                note("item/completed", item(said));
            }
            if text.contains("please end late") {
                std::thread::sleep(Duration::from_millis(600));
            }
            if text.contains("please fill the chat") {
                let usage = json!({ "last": { "totalTokens": 9_000 }, "total": { "totalTokens": 9_000 }, "modelContextWindow": 10_000 });
                note("thread/tokenUsage/updated", json!({ "threadId": thread, "turnId": turn, "tokenUsage": usage }));
            }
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
        let on = |flag: &AtomicBool| flag.load(Ordering::SeqCst);
        let context_compaction = on(&self.log.tells_compactions)
            .then_some(ContextCompaction::Events)
            .or(on(&self.log.compacts_in_request).then_some(ContextCompaction::Request));
        Capabilities { provider: self.provider.clone(), context_compaction, ..Capabilities::default() }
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
        while method == "model/list" && self.log.slow_start.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(match method {
            "initialize" => json!({ "userAgent": "fake-codex/0" }),
            "account/read" => json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } }),
            "model/list" if self.provider == "claude" => json!({
                "data": [{ "id": "claude-haiku-5-5", "model": "claude-haiku-5-5", "displayName": "Haiku 5.5", "defaultReasoningEffort": "low",
                    "supportedReasoningEfforts": [{ "reasoningEffort": "low" }, { "reasoningEffort": "high" }] }],
                "nextCursor": null,
            }),
            "model/list" => json!({
                "data": [{ "id": "gpt-5.5", "model": "gpt-5.5", "displayName": "GPT-5.5", "defaultReasoningEffort": "low",
                    "supportedReasoningEfforts": [{ "reasoningEffort": "low" }, { "reasoningEffort": "high" }] }],
                "nextCursor": null,
            }),
            "thread/start" => json!({ "thread": { "id": format!("thr_{}", self.log.next_thread.fetch_add(1, Ordering::SeqCst) + 1) } }),
            "account/rateLimits/read" => lock(&self.log.rate_limits).clone().unwrap_or_else(|| json!({})),
            "config/read" => json!({ "config": *lock(&self.log.config) }),
            "thread/resume" => json!({ "thread": { "id": params["threadId"] } }),
            "turn/start" => {
                let turn = format!("turn_{}", self.log.next_turn.fetch_add(1, Ordering::SeqCst) + 1);
                let hang = params.to_string().contains("please hang") && !self.log.never_hangs.load(Ordering::SeqCst);
                let subagent = params.to_string().contains("fake-subagent-run");
                let text = input_text(&params);
                lock(&self.log.modes).push((text.clone(), params["permissionMode"].clone()));
                lock(&self.log.turns).push((params["threadId"].as_str().unwrap_or_default().into(), turn.clone(), text.clone()));
                let give_up = Instant::now() + Duration::from_secs(30);
                while text.contains("please open slowly") && self.log.slow_open.load(Ordering::SeqCst) && Instant::now() < give_up {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                if text.contains("please vanish") {
                    lock(&self.log.lost).push(turn.clone());
                } else {
                    self.run_turn(params["threadId"].clone(), turn.clone(), hang, subagent, text.clone());
                }
                if text.contains("please confirm late") {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                if let Some((_, wait)) = text.rsplit_once("please confirm after ") {
                    let wait = wait.split(' ').next().and_then(|wait| wait.parse().ok()).expect("milliseconds");
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                }
                json!({ "turn": { "id": turn, "status": "inProgress" } })
            }
            "thread/compact/start" => {
                let give_up = Instant::now() + Duration::from_secs(30);
                while self.log.slow_compact.load(Ordering::SeqCst) && Instant::now() < give_up {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                json!({})
            }
            "turn/steer" => {
                lock(&self.log.modes).push((input_text(&params), params["permissionMode"].clone()));
                lock(&self.log.steers).push(input_text(&params));
                if input_text(&params).contains("please never confirm") {
                    return Err(ClientFailure::TimedOut("The turn gave no answer.".into()));
                }
                if input_text(&params).contains("please refuse") {
                    return Err(ClientFailure::Rpc { code: -32600, message: "The turn takes no more messages.".into(), data: None });
                }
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
    fn members(&self) -> ClientMembers {
        ClientMembers { read_history: lock(&self.log.history).is_some(), ..ClientMembers::default() }
    }
    fn runs_turn(&self, _external_thread_id: &str, turn_id: &str) -> Option<bool> {
        lock(&self.log.lost).iter().any(|lost| lost == turn_id).then_some(false)
    }
    async fn read_history(&self, request: Value) -> Result<Value, ClientFailure> {
        lock(&self.log.history).get_or_insert_default().push(request);
        Ok(json!([]))
    }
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

    /// The provider no longer waits for the answer of a tool call, as after a stop.
    fn cancel_call(&self, call_id: &str) {
        lock(&self.log.answers).push((call_id.to_string(), json!("cancelled")));
        let _ = self.sender.send(RuntimeEvent::RequestCancelled { id: json!(format!("req-{call_id}")), provider_stopped_waiting: false });
    }

    /// The thread has work in the background (or no more) after its turn ended.
    fn background_work(&self, thread: &str, running: bool) {
        let params = json!({ "threadId": thread, "running": running });
        let _ = self.sender.send(RuntimeEvent::Notification { method: "codebot/background-work".into(), params });
    }
}

/// How a client was asked for: its CLI, the arguments and the variables of the CLI.
type Launch = (String, Vec<String>, Vec<(String, String)>);

#[derive(Default)]
struct FakeFactory {
    requests: Arc<Mutex<Vec<String>>>,
    log: Arc<Log>,
    clients: Mutex<Vec<Arc<FakeCodex>>>,
    launches: Mutex<Vec<Launch>>,
}

impl FakeFactory {
    fn newest(&self) -> Arc<FakeCodex> {
        self.newest_of("codex")
    }

    fn newest_of(&self, provider: &str) -> Arc<FakeCodex> {
        lock(&self.clients).iter().rev().find(|client| client.provider == provider).cloned().expect("a client")
    }
}

impl ClientFactory for FakeFactory {
    fn create(
        &self,
        provider: &str,
        cli: &CliInfo,
        _request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        lock(&self.launches).push((cli.executable.clone(), context.launch_arguments(), context.provider_environment(provider)));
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

/// Each save of a chat writes its new messages, not all messages of the chat again. The copies that older versions
/// saved go while the app runs.
fn with_routines(host: &AgentHost) {
    host.tools().set_gate(Arc::new(|| {
        let mut gate = codebot_agent_host::tools::default_gate();
        gate.features.insert("routines".into(), true);
        gate
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_saves_only_the_messages_that_changed() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    for number in 1..=6 {
        chat_until(&mut client, &format!("question {number}"), "hello").await;
    }
    let sizes = "SELECT json_array_length(payload_json, '$.changedMessages') FROM orchestration_events WHERE payload_json LIKE '%changedMessages%'";
    let sizes: Vec<i64> = host
        .with_db(|db| {
            let mut rows = db.connection().prepare(sizes)?;
            rows.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()
        })
        .expect("the database")
        .expect("the events of the chat");
    assert!(sizes.len() >= 6 && sizes.iter().all(|size| *size <= 4), "the messages in each save: {sizes:?}");
    assert!(host.engine_routes().history().compacts_thread_events());
}

fn live_chat(host: &Arc<AgentHost>, agent_id: &str) -> Value {
    let live = host.conversation().with(host, |runtime| runtime.loaded_snapshot(agent_id).cloned());
    live.expect("the conversation runtime").expect("the live chat")
}

/// The agent has no work, and the app has processed the end of its last turn.
fn is_idle(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    !host.mailbox().with(|store| store.has_unfinished_delivery(agent_id)) && live_chat(host, agent_id)["activeTurnId"].is_null()
}

/// Waits until the turn of the first message ("hello") of [`make_worker`] ended.
async fn worker_is_idle(host: &Arc<AgentHost>, log: &Log, worker: &str) {
    until("the first turn of the worker", || turns_with_any(log, "hello").len() == 2 && is_idle(host, worker)).await;
}

/// The app and its agents may read a chat at any time, also between two steps of a turn. No message goes by that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_that_is_read_all_the_time_keeps_every_message_and_answer() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let reads = Arc::new(AtomicBool::new(true));
    let reader = {
        let (host, reads) = (Arc::clone(&host), Arc::clone(&reads));
        tokio::spawn(async move {
            while reads.load(Ordering::SeqCst) {
                let read = host.run(|host| async move { codebot_agent_host::conversation::read(&host, "agent-1").map(|_| ()) });
                read.await.expect("the agent thread").expect("the chat");
            }
        })
    };
    let mut wanted = page_texts(&mut client).await;
    for number in 1..=10 {
        let text = format!("question {number}");
        client.call("agent:send-message", json!({ "agentId": "agent-1", "text": text })).await.expect("queued");
        until("the turn", || !host.mailbox().with(|store| store.has_unfinished_delivery("agent-1"))).await;
        wanted.extend([text, "hello".to_string()]);
    }
    reads.store(false, Ordering::SeqCst);
    reader.await.expect("the reader");

    assert_eq!(page_texts(&mut client).await, wanted, "the stored chat");
    let live = live_chat(&host, "agent-1");
    let live_texts: Vec<&str> = live["messages"].as_array().into_iter().flatten().filter_map(|message| message["text"].as_str()).collect();
    assert_eq!(live_texts, wanted, "the live chat");
    assert!(live["activeTurnId"].is_null(), "{live}");
    let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
    assert!(conversation["activeTurnId"].is_null(), "{conversation}");
    assert!(conversation["messages"].as_array().into_iter().flatten().all(|message| message["status"] == "completed"), "{conversation}");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_still_works_while_its_background_work_runs() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let start = json!({ "agentId": "agent-1", "text": "a quiet thread", "clientMessageId": "t1" });
    let task = client.call("agent:tasks:start", start).await.expect("thread");
    let task_id = task["id"].as_str().expect("task id").to_string();
    until("the thread has its turn", || !turns_with_any(&factory.log, "a quiet thread").is_empty()).await;
    let works = || host.mailbox().with(|mailbox| mailbox.task_still_works("agent-1", &task_id));
    until("the turn of the thread ends", || !works()).await;

    let thread = turns_with_any(&factory.log, "a quiet thread")[0].0.clone();
    factory.newest().background_work(&thread, true);
    until("the thread works in the background", works).await;
    factory.newest().background_work(&thread, false);
    until("the background work ends", || !works()).await;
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
async fn a_channel_result_that_could_not_be_saved_is_sent_again_once() {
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
    let full = "CREATE TRIGGER full_disk BEFORE INSERT ON projection_mailbox_messages WHEN NEW.text LIKE '%send_to_channel request%'
        BEGIN SELECT RAISE(ABORT, 'disk full'); END";
    host.with_db(|db| db.connection().execute_batch(full)).expect("the database").expect("a full disk");
    let request = json!({ "operationId": "h1", "channelId": "c1", "text": "count the files", "recipientAgentIds": [worker_id],
        "senderAgentId": "agent-1" });
    host.run(move |host| async move { codebot_agent_host::tools::channel_agent::handoff(&host, &request).await })
        .await
        .expect("the host runs")
        .expect("the request is in the channel");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let read = |host: Arc<AgentHost>| async move { codebot_agent_host::channels::store::store(&host).tasks("c1").expect("the tasks") };
        if host.run(read).await.expect("the host runs")[0]["state"] == "completed" {
            break;
        }
        assert!(Instant::now() < deadline, "the work in the channel does not end");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let returned = "This answers your codebot.send_to_channel request.";
    assert!(turns_with_any(&factory.log, returned).is_empty(), "the result could not be saved");

    host.with_db(|db| db.connection().execute_batch("DROP TRIGGER full_disk")).expect("the database").expect("space again");
    let restart = |host: Arc<AgentHost>| async move {
        codebot_agent_host::channels::returns::restore(&host).expect("the results are read");
        codebot_agent_host::channels::returns::send_late(&host);
        codebot_agent_host::channels::returns::send_late(&host);
    };
    host.run(restart).await.expect("the host runs");
    until("the asking agent gets the result", || !turns_with_any(&factory.log, returned).is_empty()).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let forget = |host: Arc<AgentHost>| async move {
        host.mailbox().with(|mailbox| {
            for key in mailbox.idempotency_keys().into_iter().filter(|key| key.starts_with("channel-request-result:")) {
                mailbox.forget_idempotency_key(&key);
            }
        });
    };
    host.run(forget).await.expect("the host runs");
    host.run(restart).await.expect("the host runs");
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(turns_with_any(&factory.log, returned).len(), 1, "the result came more than once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_waits_for_a_webhook_and_the_event_wakes_it() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    with_routines(&host);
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

async fn accept_next_card(client: &mut Client) {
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
}

fn tool_message(tool: &str, arguments: Value) -> Value {
    let call = json!({ "tool": "tool_call", "arguments": { "name": format!("codebot.{tool}"), "arguments": arguments } });
    json!({ "agentId": "agent-1", "text": format!("TOOLCALL {call}") })
}

fn new_agent_call(arguments: Value) -> Value {
    tool_message("create_agent", arguments)
}

async fn agent_named(client: &mut Client, name: &str) -> Option<Value> {
    let agents = client.call("agent:list", Value::Null).await.expect("the agents");
    agents.as_array().into_iter().flatten().find(|agent| agent["name"] == name).cloned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_makes_a_new_agent_after_the_user_accepts() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let call = new_agent_call(json!({
        "name": "Third", "description": "Helps", "initialMessage": "hello third", "provider": "codex", "model": "gpt-5.5" }));
    client.call("agent:send-message", call).await.expect("queued");
    accept_next_card(&mut client).await;
    until("the tool answers", || !tool_calls_answered(&factory.log).is_empty()).await;
    let answer = tool_calls_answered(&factory.log)[0].to_string();
    assert!(answer.contains("Third"), "{answer}");
    until("the new agent starts", || !turns_with_any(&factory.log, "hello third").is_empty()).await;
}

async fn leaves_the_unlisted_model(client: &mut Client) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let agents = client.call("agent:list", Value::Null).await.expect("the agents");
        if agents.as_array().into_iter().flatten().any(|agent| agent["id"] == "agent-1" && agent["model"] == "gpt-5.5") {
            return;
        }
        assert!(Instant::now() < deadline, "the agent keeps a model that is not in the list: {agents}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct ApprovalSetting(Mutex<Vec<Value>>);

impl AppCalls for ApprovalSetting {
    fn call(&self, method: &str, params: Value) -> BoxFuture<Result<Value, String>> {
        assert_eq!(method, "agent:admin:update-settings");
        lock(&self.0).push(params["payload"].clone());
        Box::pin(async { Ok(Value::Null) })
    }
    fn has(&self, method: &str) -> bool {
        method == "agent:admin:update-settings"
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_agent_keeps_the_limits_and_the_section_of_the_agent_that_makes_it() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let approvals = Arc::new(ApprovalSetting(Mutex::default()));
    set_app_calls(&host, Some(approvals.clone()));
    let asked = approvals.clone();
    set_option_source(
        &host,
        "autoApproves",
        Arc::new(move |args: &[Value]| json!(args[0] != "agent-1" && !lock(&asked.0).iter().any(|set| set["agentId"] == args[0]))),
    );
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let limits = json!({ "agentId": "agent-1", "access": "workspace", "computerUse": false, "reasoningEffort": "high" });
    leaves_the_unlisted_model(&mut client).await;
    let maker = client.call("agent:update", limits).await.expect("the limits of the first agent");
    assert_eq!((&maker["model"], &maker["reasoningEffort"]), (&json!("gpt-5.5"), &json!("high")), "{maker}");
    let section = json!({ "type": "create", "name": "Team", "agentId": "agent-1" });
    client.call("agent:mutate-sidebar-layout", section).await.expect("a section");

    let call = new_agent_call(json!({ "name": "Fourth", "title": "Helper", "description": "Helps", "initialMessage": "hello fourth" }));
    client.call("agent:send-message", call).await.expect("queued");
    accept_next_card(&mut client).await;
    until("the new agent starts", || !turns_with_any(&factory.log, "hello fourth").is_empty()).await;

    let made = agent_named(&mut client, "Fourth").await.expect("the new agent");
    assert_eq!((&made["access"], &made["computerUse"]), (&json!("workspace"), &json!(false)), "{made}");
    assert_eq!((&made["title"], &made["reasoningEffort"]), (&json!("Helper"), &json!("high")), "{made}");
    assert_eq!(*lock(&approvals.0), [json!({ "agentId": made["id"], "autoApprove": false })]);
    let layout = client.call("agent:get-sidebar-layout", Value::Null).await.expect("the layout");
    let assigned = &layout["agentAssignments"];
    assert!(assigned["agent-1"].is_string() && assigned["agent-1"] == assigned[made["id"].as_str().unwrap()], "{layout}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_agent_with_an_unknown_model_is_refused_before_the_user_sees_a_card() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let call = new_agent_call(json!({ "name": "Fifth", "description": "", "initialMessage": "hello fifth", "model": "no-such-model" }));
    client.call("agent:send-message", call).await.expect("queued");
    until("the tool answers", || !tool_calls_answered(&factory.log).is_empty()).await;
    let answer = tool_calls_answered(&factory.log)[0].clone();
    assert!(answer["success"] == false && answer.to_string().contains("no-such-model"), "{answer}");
    assert!(agent_named(&mut client, "Fifth").await.is_none());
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
struct SlowBrowser(Arc<AtomicU64>);

struct AtWork(Arc<AtomicU64>);

impl Drop for AtWork {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl AgentBrowser for SlowBrowser {
    async fn handle_dynamic_tool(&self, _call: AgentBrowserCall) -> Result<Value, ServiceError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let _at_work = AtWork(self.0.clone());
        std::future::pending().await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_call_that_the_provider_cancels_stops_and_its_card_goes() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let browser = Arc::new(SlowBrowser::default());
    host.services().install_browser(browser.clone());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let look = json!({ "tool": "tool_call", "arguments": { "name": "codebot_browser.snapshot", "arguments": { "tabId": "tab-1" } } });
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": format!("TOOLCALL {look}") })).await.expect("queued");
    until("the browser works", || browser.0.load(Ordering::SeqCst) == 1).await;
    factory.newest().cancel_call("call-1");
    until("the browser stops", || browser.0.load(Ordering::SeqCst) == 0).await;
    main_is_idle(&mut client).await;

    client.call("agent:send-message", new_agent_call(json!({ "name": "Sixth", "description": "Tests", "initialMessage": "hello sixth" }))).await.expect("queued");
    for (what, cards) in [("the card comes", 1), ("the card goes", 0)] {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let snapshot = client.call("agent:get-runtime-snapshot", Value::Null).await.expect("the snapshot");
            if snapshot["pendingApprovals"].as_array().map(Vec::len) == Some(cards) {
                break;
            }
            assert!(Instant::now() < deadline, "timeout: {what}: {:?}", tool_calls_answered(&factory.log));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if cards == 1 {
            factory.newest().cancel_call("call-2");
        }
    }
    assert_eq!(tool_calls_answered(&factory.log), [json!("cancelled"), json!("cancelled")]);
}

#[derive(Default)]
struct TabBrowser {
    shared: Mutex<Vec<String>>,
    cleared: Mutex<Vec<String>>,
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
    async fn clear_agent_session(&self, agent_id: &str) -> Result<(), ServiceError> {
        lock(&self.cleared).push(agent_id.to_string());
        Ok(())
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

struct NoTabs;

#[async_trait]
impl AgentBrowser for NoTabs {
    async fn handle_dynamic_tool(&self, _call: AgentBrowserCall) -> Result<Value, ServiceError> {
        Ok(json!({ "success": true, "contentItems": [{ "type": "inputText", "text": "{\"tabs\":[]}" }] }))
    }
}

/// The Chrome that the owner shares, and the commands that came to it.
#[derive(Default)]
struct OwnChrome(Mutex<Vec<Value>>);

impl ClientBrowser for OwnChrome {
    fn tabs(&self, member_id: &str) -> Option<Vec<SharedChrome>> {
        let tab = json!({ "id": 7, "url": "https://shop.example.com/", "title": "Shop", "active": true });
        (member_id == "local").then(|| vec![SharedChrome { chrome: "c1".into(), tabs: tab.as_object().cloned().into_iter().collect() }])
    }
    fn call<'a>(
        &'a self,
        _member_id: &'a str,
        _chrome: &'a str,
        _agent: &'a ClientAgent,
        command: &'a Value,
    ) -> VaultFuture<'a, Result<ClientBrowserResult, ClientBrowserFailed>> {
        lock(&self.0).push(command.clone());
        Box::pin(async { Ok(ClientBrowserResult { text: Some("the page of the shop".into()), ..ClientBrowserResult::default() }) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_uses_the_chrome_that_the_person_shares_with_the_message() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    host.services().install_browser(Arc::new(NoTabs));
    let chrome = Arc::new(OwnChrome::default());
    host.set_client_browser(chrome.clone());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let mut answers = Vec::new();
    let tools = [("list_tabs", false), ("list_tabs", true), ("snapshot", true)];
    for (tool, from_chrome) in tools {
        let shared = answers.last().map(String::as_str).unwrap_or_default();
        let tab_id = shared.find("chrome:").map(|at| shared[at..].split(['"', '\\']).next().unwrap_or_default());
        let arguments = if tool == "snapshot" { json!({ "tabId": tab_id.expect("a tab of Chrome") }) } else { json!({}) };
        let call = json!({ "tool": "tool_call", "arguments": { "name": format!("codebot_browser.{tool}"), "arguments": arguments } });
        let message = json!({ "agentId": "agent-1", "text": format!("TOOLCALL {call}") });
        send_message(&host, parse_send_message(&message).expect("the message"), None, None, from_chrome).await.expect("queued");
        until("the tool answers", || tool_calls_answered(&factory.log).len() > answers.len()).await;
        answers.push(tool_calls_answered(&factory.log)[answers.len()].to_string());
        main_is_idle(&mut client).await;
    }
    assert!(!answers[0].contains("chromeTabs"), "a message from elsewhere shows the tabs of Chrome: {}", answers[0]);
    assert!(answers[1].contains("chromeTabs") && answers[1].contains("shop.example.com"), "{}", answers[1]);
    assert!(answers[2].contains("the page of the shop"), "{}", answers[2]);
    assert_eq!(lock(&chrome.0).iter().map(|command| command["kind"].clone()).collect::<Vec<_>>(), ["snapshot"]);
}

#[derive(Default)]
struct Places {
    changed: Mutex<Vec<String>>,
    settled: Mutex<Vec<(Vec<String>, HashSet<String>)>>,
}

impl AgentPlaces for Places {
    fn copy_agent_access(&self, _source_agent_id: &str, _agent_id: &str) {}
    fn remove_library_folders(&self, _agent_id: &str) {}
    fn settle_library_folders(&self, agent_ids: &HashSet<String>, file_ids: &HashSet<String>) {
        let mut agents: Vec<String> = agent_ids.iter().cloned().collect();
        agents.sort();
        lock(&self.settled).push((agents, file_ids.clone()));
    }
    fn revoke_approval(&self, _agent_id: &str, _known_agent_ids: &[String]) -> Result<(), String> {
        Ok(())
    }
    fn end_approval_delete(&self, _agent_id: &str, _remaining_agent_ids: &[String]) {}
    fn workflows_of_agent(&self, agent_id: &str) -> Vec<String> {
        vec![format!("workflow of {agent_id}")]
    }
    fn workflows_changed(&self, workflow_ids: &[String]) {
        lock(&self.changed).extend(workflow_ids.iter().cloned());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_agent_leaves_no_browser_data_and_its_workflows_show_it() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let (browser, places) = (Arc::new(TabBrowser::default()), Arc::new(Places::default()));
    host.services().install_browser(browser.clone());
    host.lifecycle().set_places(places.clone());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let worker = make_worker(&mut client).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while let Err(error) = client.call("agent:delete", json!(worker)).await {
        assert!(Instant::now() < deadline, "the agent does not go: {error}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(*lock(&places.changed), [format!("workflow of {worker}")]);
    assert_eq!(*lock(&browser.cleared), [worker], "the browser data of the deleted agent stays");
}

/// The Library hears at each start of the app which agents and files there are, so it can forget the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_library_hears_at_the_start_which_agents_and_files_there_are() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let start = |folder: &Path| {
        let (host, factory) = open(folder);
        let places = Arc::new(Places::default());
        host.lifecycle().set_places(places.clone());
        let mut registry = Registry::new();
        codebot_agent_host::register(&mut registry, &host);
        (Client::start(registry), host, factory, places)
    };
    let (worker, sent) = {
        let (mut client, host, factory, _places) = start(folder.path());
        idle_main(&mut client).await;
        let worker = make_worker(&mut client).await;
        worker_is_idle(&host, &factory.log, &worker).await;
        let note = folder.path().join("note.txt");
        std::fs::write(&note, "a note").expect("a file");
        let drafts = prepare_attachments(&host, vec![note.display().to_string()]).await.expect("a draft");
        let message = json!({ "agentId": worker, "text": "See the file", "attachmentDraftIds": [drafts[0]["id"]] });
        client.call("agent:send-message", message).await.expect("queued");
        until("the agent answers", || !turns_with_any(&factory.log, "See the file").is_empty() && is_idle(&host, &worker)).await;
        let stored = host.mailbox().with(|mailbox| mailbox.list_stored_files());
        let sent: HashSet<String> = stored.iter().filter_map(|file| file["attachment"]["id"].as_str().map(str::to_string)).collect();
        assert_eq!(sent.len(), 1, "{stored:?}");
        host.run(|host| async move { codebot_agent_host::startup::stop(&host).await }).await.expect("the app closes");
        (worker, sent)
    };
    let (mut client, _host, _factory, places) = start(folder.path());
    client.call("agent:list", Value::Null).await.expect("the app starts");
    until("the app has started", || !lock(&places.settled).is_empty()).await;
    let mut agents = vec!["agent-1".to_string(), worker];
    agents.sort();
    assert_eq!(*lock(&places.settled), [(agents, sent)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_that_waited_for_the_folder_of_the_agent_runs_when_the_folder_is_free() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let worker = make_worker(&mut client).await;
    until("the worker is idle", || {
        turns_with_any(&factory.log, "hello").len() == 2 && !host.mailbox().with(|store| store.has_unfinished_delivery(&worker))
    })
    .await;
    host.lifecycle().set_held_folder(&worker, true);
    host.run(|host| async move { delete_released_folders(&host).await }).await.expect("the check");
    let store = host.store().expect("the store");
    assert!(!store.has(&worker) && store.has("agent-1"), "only the agent whose folder is free goes");
    assert!(host.lifecycle().held_folders().is_empty(), "the delete still waits");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_that_the_user_sends_into_a_running_turn_brings_its_waits() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    with_routines(&host);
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
    worker_is_idle(&host, &factory.log, &worker_id).await;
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
    worker_is_idle(&host, &factory.log, &worker_id).await;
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

fn plan(steps: &[(&str, &str)]) -> Value {
    steps.iter().map(|(step, status)| json!({ "step": step, "status": status })).collect()
}

/// Sends `text` and waits until the chat ends on `last`; the texts after the message.
async fn chat_until(client: &mut Client, text: &str, last: &str) -> Vec<String> {
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": text })).await.expect("queued");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        let messages = conversation["messages"].as_array().into_iter().flatten();
        let texts = messages.filter_map(|message| message["text"].as_str()).skip_while(|shown| *shown != text).skip(1);
        let shown: Vec<String> = texts.map(str::to_string).collect();
        if conversation["activeTurnId"].is_null() && shown.last().is_some_and(|text| text == last) {
            return shown;
        }
        assert!(Instant::now() < deadline, "the chat does not end on \"{last}\": {shown:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// An agent that answers another agent sees its answer as a marker in its own chat, also after the end of its turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_open_chat_keeps_the_marker_of_an_answer_to_another_agent() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let worker = make_worker(&mut client).await;
    let idle = |agent: &str| !host.mailbox().with(|store| store.has_unfinished_delivery(agent));
    until("the first turn of the worker", || turns_with_any(&factory.log, "hello").len() == 2 && idle(&worker)).await;

    let text = thread_call(json!({ "recipientAgentIds": [worker], "text": "how many cups", "expectsReply": true }));
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": text })).await.expect("queued");
    let asked = || live_chat(&host, &worker)["messages"].as_array().into_iter().flatten().any(|message| message["text"] == "how many cups");
    until("the worker answers", || asked() && idle(&worker) && live_chat(&host, &worker)["activeTurnId"].is_null()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let live = live_chat(&host, &worker);
    let markers = live["messages"].as_array().into_iter().flatten().filter(|message| message["id"].as_str().is_some_and(|id| id.starts_with("outbox-")));
    assert_eq!(markers.count(), 1, "{live}");
}

const NOTE: &str = "CodeBot note, not a message from the user";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_goes_on_by_itself_while_its_plan_has_open_steps() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let earlier = lock(&factory.log.turns).len();
    lock(&factory.log.plans).extend([
        (plan(&[("Write the code", "completed"), ("Run the tests", "pending")]), "The code is written."),
        (plan(&[("Write the code", "completed"), ("Run the tests", "completed")]), "The tests pass."),
    ]);
    let shown = chat_until(&mut client, "Build it.", "The tests pass.").await;

    tokio::time::sleep(Duration::from_millis(500)).await;
    let turns = lock(&factory.log.turns)[earlier..].to_vec();
    assert_eq!(turns.len(), 2, "{turns:?}");
    assert_eq!(turns[0].0, turns[1].0, "the agent goes on in the same session");
    assert!(turns[1].2.contains(NOTE) && turns[1].2.contains("[pending] Run the tests"), "{}", turns[1].2);
    assert!(!turns[1].2.contains("Write the code"), "{}", turns[1].2);
    assert!(shown.iter().any(|text| text == "The code is written."), "{shown:?}");
    assert!(!shown.iter().any(|text| text.contains(NOTE) || text.contains("stopped")), "{shown:?}");
}

/// The plan and the answer of a turn may come before the provider confirms the start of the turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_an_agent_sends_before_its_start_is_confirmed_stays_in_the_chat() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    lock(&factory.log.plans).extend([
        (plan(&[("Write the code", "completed"), ("Run the tests", "pending")]), "The code is written."),
        (plan(&[("Write the code", "completed"), ("Run the tests", "completed")]), "The tests pass."),
    ]);
    let shown = chat_until(&mut client, "please confirm late, please end late", "The tests pass.").await;
    assert!(shown.iter().any(|text| text.contains("[ ] Run the tests")), "{shown:?}");

    lock(&factory.log.plans).push((Value::Null, "This was quick."));
    chat_until(&mut client, "please confirm late", "This was quick.").await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
    assert_eq!(answer(&conversation).as_deref(), Some("This was quick."), "{conversation}");
}

/// A short turn may end while the engine that started it still writes that it runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_ends_while_its_start_is_confirmed_does_not_stay_active() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut wrong = Vec::new();
    for wait in (30..150).step_by(2) {
        client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        client.events.clear();
        let text = format!("please confirm after {wait} ms");
        client.call("agent:send-message", json!({ "agentId": "agent-1", "text": text })).await.expect("queued");
        let ended = |event: &&Value| event["type"] == "turn-completed";
        let deadline = Instant::now() + Duration::from_secs(20);
        while client.events.iter().filter(ended).count() == 0 {
            assert!(Instant::now() < deadline, "the turn with {wait} ms does not end; {wrong:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
            client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        let ends: Vec<String> =
            client.events.iter().filter(ended).map(|event| event["status"].as_str().unwrap_or_default().to_string()).collect();
        let last = conversation["messages"].as_array().and_then(|messages| messages.iter().rev().find(|message| message["author"] == "user"));
        let status = last.map(|message| message["delivery"]["status"].clone()).unwrap_or_default();
        if !conversation["activeTurnId"].is_null() || ends != ["completed"] || status != "completed" {
            wrong.push((wait, conversation["activeTurnId"].clone(), ends, status));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The provider of one agent needs long to start its turn, or never answers. The other agents work meanwhile, and the
/// person can stop and delete them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_starts_slowly_does_not_hold_back_the_others() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let worker = make_worker(&mut client).await;
    let idle = |agent: &str| is_idle(&host, agent);
    worker_is_idle(&host, &factory.log, &worker).await;

    factory.log.slow_open.store(true, Ordering::SeqCst);
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please open slowly" })).await.expect("queued");
    until("the slow start", || !turns_with_any(&factory.log, "please open slowly").is_empty()).await;
    client.call("agent:send-message", json!({ "agentId": worker, "text": "are you there" })).await.expect("queued");
    until("the other agent works", || !turns_with_any(&factory.log, "are you there").is_empty() && idle(&worker)).await;
    client.call("agent:send-message", json!({ "agentId": worker, "text": "please hang" })).await.expect("queued");
    until("a turn to stop", || live_chat(&host, &worker)["activeTurnId"].is_string()).await;
    let turn = live_chat(&host, &worker)["activeTurnId"].clone();
    client.call("agent:interrupt", json!({ "agentId": worker, "turnId": turn })).await.expect("interrupt");
    until("the end of the stopped turn", || idle(&worker)).await;
    let deleted = tokio::time::timeout(Duration::from_secs(10), client.call("agent:delete", json!(worker))).await;
    deleted.expect("the delete does not wait for the slow agent").expect("the other agent goes");
    assert!(!idle("agent-1"));

    factory.log.slow_open.store(false, Ordering::SeqCst);
    until("the slow agent works too", || idle("agent-1")).await;
}

/// Some providers compact a session within one long request. The other agents work meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_compacts_its_chat_does_not_hold_back_the_others() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    factory.log.compacts_in_request.store(true, Ordering::SeqCst);
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let worker = make_worker(&mut client).await;
    worker_is_idle(&host, &factory.log, &worker).await;

    factory.log.slow_compact.store(true, Ordering::SeqCst);
    let compactions = || lock(&factory.requests).iter().filter(|method| *method == "thread/compact/start").count();
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please fill the chat" })).await.expect("queued");
    until("the compaction", || compactions() == 1).await;
    client.call("agent:send-message", json!({ "agentId": worker, "text": "are you there" })).await.expect("queued");
    until("the other agent works", || !turns_with_any(&factory.log, "are you there").is_empty() && is_idle(&host, &worker)).await;
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "go on" })).await.expect("queued");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(turns_with_any(&factory.log, "go on").is_empty(), "a turn starts during the compaction of its session");

    factory.log.slow_compact.store(false, Ordering::SeqCst);
    until("the chat goes on after its compaction", || !turns_with_any(&factory.log, "go on").is_empty() && is_idle(&host, "agent-1")).await;
    assert_eq!(compactions(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_during_a_compaction_waits_for_it_and_starts_no_second_one() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    factory.log.compacts_in_request.store(true, Ordering::SeqCst);
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    until("the chat is free", || is_idle(&host, "agent-1")).await;
    let compact = || {
        let host = host.clone();
        let input = codebot_agent_host::delivery::SendMessageInput {
            agent_id: "agent-1".into(),
            text: "/compact".into(),
            client_message_id: Some("c1".into()),
            ..Default::default()
        };
        tokio::spawn(async move {
            let sent = host.run(move |host| async move { codebot_agent_host::delivery::send_message(&host, input, None, None, false).await });
            sent.await.expect("the host runs").map_err(|error| error.message)
        })
    };
    let compactions = || lock(&factory.requests).iter().filter(|method| *method == "thread/compact/start").count();

    factory.log.slow_compact.store(true, Ordering::SeqCst);
    let first = compact();
    until("the compaction", || compactions() == 1).await;
    let repeat = compact();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!repeat.is_finished(), "the repeat does not wait");
    factory.log.slow_compact.store(false, Ordering::SeqCst);
    let receipt = first.await.expect("the first send").expect("compacted");
    assert_eq!(receipt["messageId"], "c1");
    assert_eq!(repeat.await.expect("the repeat").expect("the receipt"), receipt);
    assert_eq!(compact().await.expect("a later repeat").expect("the receipt"), receipt);
    assert_eq!(compactions(), 1);
}

/// A message that is sent while the turn of the message before it starts joins that turn, in the chat and in a thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_sent_while_a_turn_starts_joins_it() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let started = json!({ "agentId": "agent-1", "text": "hello thread", "clientMessageId": "t1" });
    let task = client.call("agent:tasks:start", started).await.expect("a thread");
    let idle = || !host.mailbox().with(|store| store.has_unfinished_delivery("agent-1"));
    until("the first turn of the thread", idle).await;

    for (number, task_id) in [None, task["id"].as_str()].into_iter().enumerate() {
        let message = |text: &str, mode: &str| {
            let mut message = json!({ "agentId": "agent-1", "text": text, "busyMessageMode": mode });
            if let Some(task_id) = task_id {
                message["taskId"] = json!(task_id);
            }
            message
        };
        let steers = || lock(&factory.log.steers).clone();
        factory.log.slow_open.store(true, Ordering::SeqCst);
        client.call("agent:send-message", message("please open slowly, please hang", "steer")).await.expect("queued");
        until("the slow start", || turns_with_any(&factory.log, "please open slowly").len() == number + 1).await;
        client.call("agent:send-message", message("read this too", "steer")).await.expect("queued");
        client.call("agent:send-message", message("this can wait", "queue")).await.expect("queued");
        assert_eq!(steers().len(), number);
        factory.log.slow_open.store(false, Ordering::SeqCst);
        until("the turn takes the message", || steers().len() == number + 1).await;

        let (thread, turn, _) = turns_with_any(&factory.log, "please open slowly")[number].clone();
        end_turn(&factory.newest_of("codex"), &thread, &turn, None, "I read both.");
        until("the last message has its own turn", || turns_with_any(&factory.log, "this can wait").len() == number + 1 && idle()).await;
        assert!(steers()[number].contains("read this too"), "{:?}", steers());
        assert_eq!(steers().len(), number + 1);
        assert!(turns_with_any(&factory.log, "read this too").is_empty(), "the message has a turn of its own");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_whose_plan_does_not_move_stops_and_says_so() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let earlier = lock(&factory.log.turns).len();
    let stuck = plan(&[("Read", "completed"), ("Fix", "inProgress")]);
    lock(&factory.log.plans).extend([(stuck.clone(), ""), (stuck.clone(), ""), (stuck, "")]);
    chat_until(&mut client, "Fix it.", "The agent stopped with open steps in its plan. Send a message to continue.").await;

    tokio::time::sleep(Duration::from_millis(500)).await;
    let turns = lock(&factory.log.turns)[earlier..].to_vec();
    assert_eq!(turns.len(), 2, "{turns:?}");
    assert!(turns[1].2.contains("[in progress] Fix"), "{}", turns[1].2);
}

/// The permission mode of each turn (or steer) with this text.
fn modes_with(log: &Log, needle: &str) -> Vec<Value> {
    lock(&log.modes).iter().filter(|(text, _)| text.contains(needle)).map(|(_, mode)| mode.clone()).collect()
}

/// An agent with Claude that did its first turn.
async fn make_claude_worker(client: &mut Client) -> String {
    let worker = client
        .call(
            "agent:create",
            json!({ "name": "Mover", "description": "Moves data", "avatarSeed": "0b8f0c1e-6f0d-4c57-9d0a-3f1c5b1d7a11", "avatarHue": null,
                "initialMessage": "hello", "provider": "claude", "model": "claude-haiku-5-5", "reasoningEffort": "low" }),
        )
        .await
        .expect("an agent");
    let id = worker["id"].as_str().expect("agent id").to_string();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let conversation = client.call("agent:read-conversation", json!(id)).await.expect("conversation");
        if answer(&conversation).is_some() && conversation["activeTurnId"].is_null() {
            return id;
        }
        assert!(Instant::now() < deadline, "the first turn did not end: {conversation}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The user turned plan mode on and sent a message while the agent worked; then the app closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_keeps_its_plan_mode_in_the_queue_and_after_a_restart() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let start = |folder: &Path| {
        let (host, factory) = open(folder);
        let mut registry = Registry::new();
        codebot_agent_host::register(&mut registry, &host);
        (Client::start(registry), host, factory)
    };
    let sent = {
        let (mut client, host, factory) = start(folder.path());
        let worker = make_claude_worker(&mut client).await;
        client.call("agent:send-message", json!({ "agentId": worker, "text": "please hang" })).await.expect("queued");
        until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
        assert_eq!(modes_with(&factory.log, "please hang"), [json!("default")]);
        let plan = json!({ "agentId": worker, "text": "Move the data", "planMode": true, "busyMessageMode": "queue" });
        let sent = client.call("agent:send-message", plan).await.expect("queued");
        host.run(|host| async move { codebot_agent_host::startup::stop(&host).await }).await.expect("the app closes");
        assert!(modes_with(&factory.log, "Move the data").is_empty());
        sent
    };
    let (mut client, host, factory) = start(folder.path());
    factory.log.never_hangs.store(true, Ordering::SeqCst);
    client.call("agent:list", Value::Null).await.expect("the app starts");
    until("the message runs", || !modes_with(&factory.log, "Move the data").is_empty()).await;
    assert_eq!(modes_with(&factory.log, "Move the data"), [json!("plan")]);

    let mut taken_over = json!({ "clientUserMessageId": sent["deliveries"][0]["id"], "input": [{ "type": "text", "text": "Move the data" }] });
    codebot_agent_host::plan_mode::prepare_turn(&host, "codex", &mut taken_over);
    assert_eq!(taken_over["input"][1]["text"], codebot_agent_host::plan_mode::NOTE, "{taken_over}");
}

/// The end of a turn that waited ("please hang"), with this answer and (when given) these steps of its plan.
fn end_turn(client: &FakeCodex, thread: &str, turn: &str, steps: Option<Value>, said: &str) {
    let note = |method: &str, params: Value| {
        let _ = client.sender.send(RuntimeEvent::Notification { method: method.into(), params });
    };
    if let Some(steps) = steps {
        note("turn/plan/updated", json!({ "threadId": thread, "turnId": turn, "plan": steps }));
    }
    note("item/completed", json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": "msg_end", "text": said } }));
    note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_in_plan_mode_that_joins_a_turn_takes_its_plan_mode_along() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    let worker = make_claude_worker(&mut client).await;
    client.call("agent:send-message", json!({ "agentId": worker, "text": "please hang" })).await.expect("queued");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    let (thread, turn, _) = turns_with_any(&factory.log, "please hang")[0].clone();
    let message = json!({ "agentId": worker, "text": "Plan the rest first", "planMode": true, "busyMessageMode": "steer" });
    client.call("agent:send-message", message).await.expect("queued");
    until("the turn takes the message", || !modes_with(&factory.log, "Plan the rest first").is_empty()).await;
    assert_eq!(lock(&factory.log.steers).len(), 1);
    assert_eq!(modes_with(&factory.log, "Plan the rest first"), [json!("plan")]);

    tokio::time::sleep(Duration::from_millis(300)).await;
    factory.log.never_hangs.store(true, Ordering::SeqCst);
    end_turn(&factory.newest_of("claude"), &thread, &turn, Some(plan(&[("Read", "completed"), ("Move", "pending")])), "I read it.");
    until("the agent goes on with its plan", || !modes_with(&factory.log, NOTE).is_empty()).await;
    assert_eq!(modes_with(&factory.log, NOTE)[0], json!("plan"), "the user did not approve a plan");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_work_goes_on_without_plan_mode_only_after_the_user_approved_the_plan() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    let worker = make_claude_worker(&mut client).await;
    for (answer, mode) in [("Read more first.", "plan"), ("Approve", "default")] {
        let earlier = lock(&factory.log.modes).len();
        lock(&factory.log.plans).extend([
            (plan(&[("Read", "completed"), ("Move", "pending")]), "I read it."),
            (plan(&[("Read", "completed"), ("Move", "completed")]), "All is done."),
        ]);
        let message = json!({ "agentId": worker, "text": "Move it, please show the plan", "planMode": true });
        client.call("agent:send-message", message).await.expect("queued");
        let deadline = Instant::now() + Duration::from_secs(20);
        let prompt = loop {
            let prompts = client.call("agent:list-pending-prompts", Value::Null).await.expect("the prompts");
            if prompts[0].is_object() {
                break prompts[0].clone();
            }
            assert!(Instant::now() < deadline, "no plan card");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let reply = json!({ "requestId": prompt["requestId"], "answers": { "plan": [answer] } });
        client.call("agent:respond-to-prompt", reply).await.expect("the answer is taken");
        until("the agent goes on", || lock(&factory.log.modes).len() == earlier + 2).await;
        let modes = lock(&factory.log.modes)[earlier..].to_vec();
        assert_eq!(modes[0].1, json!("plan"), "{modes:?}");
        assert!(modes[1].0.contains(NOTE), "{modes:?}");
        assert_eq!(modes[1].1, json!(mode), "after the answer {answer}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Waits until the goal of the agent has this status; the goal.
async fn goal_is(client: &mut Client, factory: &FakeFactory, status: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let goal = client.call("agent:goal:get", json!({ "agentId": "agent-1" })).await.expect("the goal");
        if goal["status"] == status {
            return goal;
        }
        assert!(Instant::now() < deadline, "the goal is not {status}: {goal}\nturns: {}", lock(&factory.log.turns).len());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_goal_goes_on_until_the_agent_says_that_it_is_met() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let earlier = lock(&factory.log.turns).len();
    lock(&factory.log.plans).extend([(Value::Null, "One of two tests passes."), (Value::Null, "Both tests pass.\n\nGOAL_MET")]);
    client.call("agent:goal:set", json!({ "agentId": "agent-1", "text": "Fix the tests", "maxTurns": 4 })).await.expect("the goal is set");
    let goal = goal_is(&mut client, &factory, "met").await;
    assert_eq!(goal["turnsUsed"], 1, "{goal}");

    tokio::time::sleep(Duration::from_millis(500)).await;
    let turns = lock(&factory.log.turns)[earlier..].to_vec();
    assert_eq!(turns.len(), 2, "{turns:?}");
    assert!(turns[1].2.contains("Continue working toward the goal: Fix the tests"), "{}", turns[1].2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_goal_stops_when_the_agent_needs_the_user() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    for (said, reason, detail) in [
        ("GOAL_BLOCKED: I need the address of the server.", "blocked", json!("I need the address of the server.")),
        ("Which database do you use?", "question", Value::Null),
    ] {
        let earlier = lock(&factory.log.turns).len();
        lock(&factory.log.plans).push((Value::Null, said));
        client.call("agent:goal:set", json!({ "agentId": "agent-1", "text": "Move the data", "maxTurns": 4 })).await.expect("the goal is set");
        let goal = goal_is(&mut client, &factory, "stopped").await;
        assert_eq!((&goal["stopReason"], &goal["detail"]), (&json!(reason), &detail), "{goal}");
        assert_eq!(lock(&factory.log.turns).len(), earlier + 1);
    }
}

/// The answer of another chat comes while the agent works on its goal: the agent reads it in a turn of its own, and
/// then goes on with the goal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_goal_goes_on_after_a_message_of_another_chat() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    client.call("agent:goal:set", json!({ "agentId": "agent-1", "text": "Count, please hang", "maxTurns": 4 })).await.expect("the goal is set");
    turn_runs(&mut client).await;
    let (thread, turn, _) = lock(&factory.log.turns).last().cloned().expect("the turn of the goal");
    let text = thread_call(json!({ "recipientAgentIds": ["agent-1"], "taskId": "main", "text": "ping from the thread", "expectsReply": false }));
    client.call("agent:tasks:start", json!({ "agentId": "agent-1", "text": text, "clientMessageId": "t1" })).await.expect("thread");
    until("the tool answered", || !tool_calls_answered(&factory.log).is_empty()).await;
    end_turn(&factory.newest(), &thread, &turn, None, "I counted to ten.");
    until("the agent reads the message", || !turns_with(&factory.log, "ping from the thread").is_empty()).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while turns_with_any(&factory.log, "Continue working toward the goal").is_empty() {
        let goal = client.call("agent:goal:get", json!({ "agentId": "agent-1" })).await.expect("the goal");
        assert!(Instant::now() < deadline, "the agent does not go on: {goal}\n{:#?}\n{:#?}", lock(&factory.log.turns), lock(&factory.log.steers));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The app closes while an agent works on its goal: after the start the goal says that it stopped, and no turn starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_goal_whose_turn_the_app_cut_off_stops_and_says_so() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let start = |folder: &Path| {
        let (host, factory) = open(folder);
        let mut registry = Registry::new();
        codebot_agent_host::register(&mut registry, &host);
        (Client::start(registry), host, factory)
    };
    {
        let (mut client, host, _factory) = start(folder.path());
        idle_main(&mut client).await;
        client.call("agent:goal:set", json!({ "agentId": "agent-1", "text": "Count, please hang" })).await.expect("the goal is set");
        turn_runs(&mut client).await;
        host.run(|host| async move { codebot_agent_host::startup::stop(&host).await }).await.expect("the app closes");
    }
    let (mut client, _host, factory) = start(folder.path());
    client.call("agent:list", Value::Null).await.expect("the app starts");
    let goal = goal_is(&mut client, &factory, "stopped").await;
    assert_eq!(goal["stopReason"], "interrupted", "{goal}");
    assert!(lock(&factory.log.turns).is_empty(), "{:?}", lock(&factory.log.turns));
}

/// The texts of a chat, as the page reads them.
async fn page_texts(client: &mut Client) -> Vec<String> {
    let input = json!({ "agentId": "agent-1", "anchor": { "type": "latest" }, "limit": 50 });
    let page = client.call("agent:read-conversation-page", input).await.expect("the page");
    page["messages"].as_array().into_iter().flatten().filter_map(|message| message["text"].as_str()).map(str::to_string).collect()
}

/// The app closes while the agent works in its chat and in a thread, and while a second message waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_says_that_the_app_closed_during_its_turn() {
    const LINE: &str = "CodeBot closed before the agent finished. Send a message to continue.";
    let folder = tempfile::tempdir().expect("a temp folder");
    let start = |folder: &Path, number: u64| {
        let (host, factory) = open(folder);
        factory.log.next_turn.store(number * 100, Ordering::SeqCst);
        let mut registry = Registry::new();
        codebot_agent_host::register(&mut registry, &host);
        (Client::start(registry), host, factory)
    };
    let task = {
        let (mut client, host, factory) = start(folder.path(), 0);
        idle_main(&mut client).await;
        client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
        turn_runs(&mut client).await;
        client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "the next one", "busyMessageMode": "queue" })).await.expect("queued");
        let input = json!({ "agentId": "agent-1", "text": "please hang in the thread", "clientMessageId": "t1" });
        let task = client.call("agent:tasks:start", input).await.expect("thread");
        until("the thread works", || !turns_with_any(&factory.log, "please hang in the thread").is_empty()).await;
        host.run(|host| async move { codebot_agent_host::startup::stop(&host).await }).await.expect("the app closes");
        task["id"].as_str().expect("the thread").to_string()
    };
    for number in 1..=2 {
        let (mut client, host, factory) = start(folder.path(), number);
        factory.log.never_hangs.store(true, Ordering::SeqCst);
        client.call("agent:list", Value::Null).await.expect("the app starts");
        let deadline = Instant::now() + Duration::from_secs(20);
        let shown = loop {
            let shown = page_texts(&mut client).await;
            if shown.iter().skip_while(|text| *text != "the next one").any(|text| text == "hello") {
                break shown;
            }
            assert!(Instant::now() < deadline, "the waiting message does not run: {shown:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let of_the_chat = |text: &&str| !text.contains("is no longer available. Switched to");
        let end: Vec<&str> = shown.iter().map(String::as_str).skip_while(|text| *text != "please hang").filter(of_the_chat).collect();
        assert_eq!(end, ["please hang", LINE, "the next one", "hello"], "start {number}");
        let live = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        let live: Vec<&str> = live["messages"].as_array().into_iter().flatten().filter_map(|message| message["text"].as_str()).collect();
        let live: Vec<&str> = live.into_iter().filter(of_the_chat).collect();
        let kept: Vec<&str> = shown.iter().map(String::as_str).filter(of_the_chat).collect();
        assert_eq!(live, kept, "start {number}");
        let thread = client.call("agent:tasks:read", json!({ "agentId": "agent-1", "taskId": task })).await.expect("the thread");
        let told = thread["messages"].as_array().into_iter().flatten().filter(|message| message["text"] == LINE).count();
        assert_eq!(told, 1, "{thread}");
        host.run(|host| async move { codebot_agent_host::startup::stop(&host).await }).await.expect("the app closes");
    }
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_chat_shows_a_message_that_the_running_turn_refused_as_waiting() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
    turn_runs(&mut client).await;
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please refuse" })).await.expect("queued");
    until("the provider refuses", || lock(&factory.log.steers).len() == 1).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let queue = client.call("agent:list-queue", json!("agent-1")).await.expect("the queue");
        let row = queue["deliveries"].as_array().into_iter().flatten().find(|row| row["text"] == "please refuse").cloned();
        let shown = client.events.iter().rev().filter(|event| event["type"] == "conversation").find_map(|event| {
            let messages = event["snapshot"]["messages"].as_array()?;
            messages.iter().find(|message| message["text"] == "please refuse").cloned()
        });
        if row.as_ref().is_some_and(|row| row["steerFallback"] == "steer-failed")
            && shown.as_ref().is_some_and(|message| message["delivery"]["status"] == "queued" && message.get("turnId").is_none())
        {
            break;
        }
        assert!(Instant::now() < deadline, "queue {row:?}, chat {shown:?}");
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
async fn a_limit_without_a_time_gets_the_time_that_the_provider_tells() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let resets_at = 4_102_444_800.0;
    let window = json!({ "usedPercent": 100, "windowDurationMins": 300, "resetsAt": resets_at });
    *lock(&factory.log.rate_limits) = Some(json!({ "rateLimits": { "limitId": "codex", "primary": window } }));
    host.usage_limits().reached("agent-1", None, None);
    until("the limit has its time", || host.usage_limits().limited_agents() == [("agent-1".to_string(), Some(resets_at))]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_sees_the_accounts_of_a_provider_and_takes_one_as_its_backup() {
    let folder = tempfile::tempdir().expect("a temp folder");
    add_second_account(folder.path());
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    client.call("agent:send-message", tool_message("list_models", json!({ "provider": "codex" }))).await.expect("queued");
    until("the models are listed", || !tool_calls_answered(&factory.log).is_empty()).await;
    let listed = tool_calls_answered(&factory.log)[0].to_string();
    assert!(listed.contains(SECOND_ACCOUNT) && listed.contains("Second"), "{listed}");
    main_is_idle(&mut client).await;

    let order = json!([{ "provider": "codex", "model": "gpt-5.5", "providerAccountId": SECOND_ACCOUNT }]);
    let change = json!({ "agentId": "agent-1", "backupModels": { "automatic": true, "order": order } });
    client.call("agent:send-message", tool_message("update_profile", change)).await.expect("queued");
    until("the agent changes", || tool_calls_answered(&factory.log).len() == 2).await;
    let answer = tool_calls_answered(&factory.log)[1].to_string();
    let agents = client.call("agent:list", Value::Null).await.expect("the agents");
    let agent = agents.as_array().into_iter().flatten().find(|agent| agent["id"] == "agent-1").cloned().expect("the agent");
    assert_eq!(agent["backupModels"]["order"], order, "{answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routine_takes_the_time_zone_of_the_person_who_asks_for_it() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    with_routines(&host);
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let routine = json!({ "name": "Morning", "instruction": "Say hello", "schedule": { "kind": "daily", "time": "09:00" } });
    let message = parse_send_message(&tool_message("create_routine", routine)).expect("the message");
    send_message(&host, message, None, Some("Asia/Tokyo".into()), false).await.expect("queued");
    until("the routine is made", || !tool_calls_answered(&factory.log).is_empty()).await;
    let answer = tool_calls_answered(&factory.log)[0].to_string();
    assert!(answer.contains("Morning") && answer.contains("Asia/Tokyo"), "{answer}");
}

/// The settings of the app: the setup of the second account, and the accounts whose setup was removed.
#[derive(Default)]
struct AccountSettings {
    revision: AtomicU64,
    removed: Mutex<Vec<String>>,
}

impl ProviderContext for AccountSettings {
    fn account_setup(&self, provider: &str, account_id: &str) -> Option<AccountSetup> {
        (provider == "codex" && account_id == SECOND_ACCOUNT).then(|| AccountSetup {
            variables: vec![("TEAM".into(), "blue".into())],
            cli_path: Some("/own/codex".into()),
            launch_arguments: vec!["--own".into()],
            revision: self.revision.load(Ordering::SeqCst).to_string(),
        })
    }
    fn account_removed(&self, _provider: &str, account_id: &str) -> BoxFuture<()> {
        lock(&self.removed).push(account_id.to_string());
        Box::pin(async {})
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_added_account_runs_with_its_own_setup() {
    let folder = tempfile::tempdir().expect("a temp folder");
    add_second_account(folder.path());
    let (host, factory) = open(folder.path());
    let settings = Arc::new(AccountSettings::default());
    host.providers().set_context(settings.clone());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    client
        .call("agent:update", json!({ "agentId": "agent-1", "providerAccountId": SECOND_ACCOUNT }))
        .await
        .expect("the agent takes the second account");
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "on the account" })).await.expect("queued");
    until("the turn starts", || !turns_with_any(&factory.log, "on the account").is_empty()).await;
    let own = || lock(&factory.launches).iter().filter(|(cli, _, _)| cli == "/own/codex").cloned().collect::<Vec<Launch>>();
    let first = own();
    assert!(!first.is_empty(), "the account runs on the CLI of the provider: {:?}", lock(&factory.launches));
    for (_, arguments, variables) in &first {
        assert_eq!(arguments, &["--own"]);
        assert!(variables.contains(&("TEAM".to_string(), "blue".to_string())), "{variables:?}");
    }
    assert!(lock(&factory.launches).iter().any(|(cli, arguments, _)| cli == "/fake/bin/codex" && arguments.is_empty()));
    main_is_idle(&mut client).await;

    settings.revision.store(1, Ordering::SeqCst);
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "after the change" })).await.expect("queued");
    until("the next turn starts", || !turns_with_any(&factory.log, "after the change").is_empty()).await;
    assert!(own().len() > first.len(), "the changed setup did not start a new process");
    main_is_idle(&mut client).await;

    host.providers().remove_provider_account("codex", SECOND_ACCOUNT).await.expect("the account goes");
    assert_eq!(*lock(&settings.removed), [SECOND_ACCOUNT]);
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
async fn a_turn_start_that_arrives_after_the_end_of_the_process_does_not_keep_the_chat_busy() {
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
    let turn = turn_runs(&mut client).await;
    assert!(lock(&factory.clients).len() > shared, "the agent has no own process");
    let process = factory.newest();
    until("the turn is started", || lock(&process.started).contains(&turn)).await;
    let thread = turns_with_any(&factory.log, "please hang")[0].0.clone();

    process.crash();
    until("the chat is free", || live_chat(&host, "agent-1")["activeTurnId"].is_null()).await;
    let late = json!({ "threadId": thread, "turn": { "id": turn } });
    process.sender.send(RuntimeEvent::Notification { method: "turn/started".into(), params: late }).expect("the event");
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(live_chat(&host, "agent-1")["activeTurnId"].is_null(), "the chat is busy again");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_correction_without_an_answer_does_not_hold_the_group_chat() {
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
    let line = |id: &str, text: &str| {
        json!({ "type": "send", "operationId": id, "channelId": "c1", "text": text, "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] })
    };
    let rows = |host: &Arc<AgentHost>| {
        let host = host.clone();
        async move {
            let read = |host: Arc<AgentHost>| async move {
                let store = codebot_agent_host::channels::store::store(&host);
                (store.tasks("c1").expect("the tasks"), store.assignments("c1").expect("the assignments"))
            };
            host.run(read).await.expect("the host runs")
        }
    };
    client.call("agent:channels:command", line("m1", "please hang")).await.expect("a message");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while rows(&host).await.1.first().is_none_or(|item| item["state"] != "running" || item["turnId"].is_null()) {
        assert!(Instant::now() < deadline, "the assignment does not run");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    client.call("agent:channels:command", line("m2", "also please never confirm")).await.expect("a correction");
    let (tasks, assignments) = rows(&host).await;
    assert_eq!((&tasks[0]["state"], &assignments[0]["state"]), (&json!("paused"), &json!("running")), "{tasks:?} {assignments:?}");

    let (thread, turn, _) = turns_with_any(&factory.log, "please hang")[0].clone();
    end_turn(&factory.newest(), &thread, &turn, None, "counted");
    let deadline = Instant::now() + Duration::from_secs(20);
    while rows(&host).await.1[0]["state"] != "completed" {
        assert!(Instant::now() < deadline, "the assignment stays open: {:?}", rows(&host).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(rows(&host).await.0[0]["state"], "paused", "the task goes on only when the user says so");
    assert_eq!(turns_with_any(&factory.log, "never confirm").len(), 0, "the correction ran a second time");

    client.call("agent:channels:command", line("m3", "write the report")).await.expect("a new task");
    until("the next task starts", || !turns_with_any(&factory.log, "write the report").is_empty()).await;
}

/// Sends a line in the channel "c1", waits for the turn of its agent and for the end of the work; gives the turn.
async fn said_in_the_room(client: &mut Client, host: &Arc<AgentHost>, log: &Log, text: &str) -> (String, String, String) {
    let line = json!({ "type": "send", "operationId": text, "channelId": "c1", "text": text, "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] });
    client.call("agent:channels:command", line).await.expect("a message");
    until("the turn starts", || !turns_with_any(log, text).is_empty()).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let tasks = host.run(|host| async move { codebot_agent_host::channels::store::store(&host).tasks("c1").expect("the tasks") });
        let tasks = tasks.await.expect("the host runs");
        if tasks.iter().all(|task| task["state"] == "completed") {
            return turns_with_any(log, text)[0].clone();
        }
        assert!(Instant::now() < deadline, "the work in the room does not end: {tasks:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_gets_the_messages_of_its_group_chat_once_and_again_after_a_compaction() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    factory.log.tells_compactions.store(true, Ordering::SeqCst);
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let draft = json!({ "name": "room", "title": "Room", "instructions": "", "members": [{ "agentId": "agent-1" }], "leadAgentId": "agent-1" });
    client
        .call("agent:channels:command", json!({ "type": "save", "operationId": "s1", "channelId": "c1", "draft": draft }))
        .await
        .expect("a channel");
    let first = said_in_the_room(&mut client, &host, &factory.log, "the code word is plum").await;
    assert!(first.2.starts_with("You have one assignment") && first.2.contains("Do the assignment yourself."), "{}", first.2);
    let second = said_in_the_room(&mut client, &host, &factory.log, "what comes second").await;
    assert_eq!(second.0, first.0, "the channel has another session");
    assert!(second.2.starts_with("You have a new assignment in the same shared CodeBot channel chat."), "{}", second.2);
    assert!(second.2.contains("what comes second"), "{}", second.2);
    for old in ["plum", "Do the assignment yourself.", "\"channel\":{"] {
        assert!(!second.2.contains(old), "the session gets \"{old}\" twice: {}", second.2);
    }

    use codebot_runtime::context_budget::{CompactionStatus, TokenComparison};
    let runner = host.compaction().runner().expect("the runner");
    runner.observe_compaction(&second.0, CompactionStatus::Completed, TokenComparison::None);
    let context = || codebot_agent_host::channels::store::store(&host).context("c1", "agent-1").expect("the context");
    until("the context starts again", || context().through_sequence == 0).await;
    let third = said_in_the_room(&mut client, &host, &factory.log, "what comes third").await;
    assert!(third.2.contains("plum"), "the compacted session does not get the old messages: {}", third.2);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_of_the_app_waits_for_the_start_of_a_provider() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let reasons = |expected: &'static [&'static str]| {
        let host = host.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let work = AgentService::work_before_restart(host.as_ref()).await;
                if work == expected {
                    return;
                }
                assert!(Instant::now() < deadline, "the restart waits for {work:?}, not for {expected:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    reasons(&[]).await;
    factory.log.slow_start.store(true, Ordering::SeqCst);
    let started = {
        let host = host.clone();
        tokio::spawn(async move { AgentService::restart_provider(host.as_ref(), "codex").await })
    };
    reasons(&["provider-process"]).await;
    factory.log.slow_start.store(false, Ordering::SeqCst);
    started.await.expect("the task ends").expect("Codex starts");
    reasons(&[]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_starts_again_when_its_settings_choose_another_source_of_models() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let source = |name: &str| json!({ "kind": "provider", "name": name });
    *lock(&factory.log.config) = json!({ "model_provider": "corp", "model_providers": { "corp": { "name": "Our gateway" } } });
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let worker = make_worker(&mut client).await;
    worker_is_idle(&host, &factory.log, &worker).await;
    let row = || codex_row(&host.providers().status());
    assert_eq!(row()["modelSource"], source("Our gateway"), "{}", row());

    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    let turn = turn_runs(&mut client).await;
    let before = lock(&factory.clients).len();
    *lock(&factory.log.config) = json!({ "model_provider": "ollama" });
    host.run(|host| async move { host.providers().refresh_models().await }).await.expect("the host runs");
    assert_eq!(row()["modelSource"], source("Ollama"), "{}", row());
    until("the restart waits", || row()["restartPending"] == true).await;

    client.call("agent:send-message", json!({ "agentId": worker, "text": "count the files" })).await.expect("queued");
    until("another chat does not wait for the restart", || !turns_with_any(&factory.log, "count the files").is_empty()).await;
    assert_eq!(lock(&factory.clients).len(), before, "the provider restarted during a turn");
    client.call("agent:interrupt", json!({ "agentId": "agent-1", "turnId": turn })).await.expect("interrupt");
    until("the provider starts again", || lock(&factory.clients).len() > before && row()["restartPending"].is_null()).await;
    let after = lock(&factory.clients).len();
    host.run(|host| async move { host.providers().refresh_models().await }).await.expect("the host runs");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(lock(&factory.clients).len(), after, "the provider starts again and again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_its_provider_lost_does_not_hold_a_restart() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please vanish" })).await.expect("queued");
    until("the turn starts", || !turns_with_any(&factory.log, "please vanish").is_empty()).await;
    turn_runs(&mut client).await;
    let before = lock(&factory.clients).len();

    let status = AgentService::restart_provider(host.as_ref(), "codex").await.expect("the restart waits");
    assert_eq!(codex_row(&status)["restartPending"], true, "{status}");
    let restarted = || lock(&factory.clients).len() > before && codex_row(&host.providers().status())["restartPending"].is_null();
    until("the provider restarts", restarted).await;
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "after the restart" })).await.expect("queued");
    until("the next message starts", || !turns_with_any(&factory.log, "after the restart").is_empty()).await;
}

async fn workspace_of(client: &mut Client) -> std::path::PathBuf {
    let agents = client.call("agent:list", Value::Null).await.expect("the agents");
    let agent = agents.as_array().into_iter().flatten().find(|agent| agent["id"] == "agent-1").cloned().expect("agent-1");
    let workspace = std::path::PathBuf::from(agent["workspacePath"].as_str().expect("a workspace"));
    std::fs::create_dir_all(&workspace).expect("the workspace");
    workspace
}

async fn cards(client: &mut Client) -> Vec<Value> {
    let snapshot = client.call("agent:get-runtime-snapshot", Value::Null).await.expect("the snapshot");
    snapshot["pendingApprovals"].as_array().cloned().unwrap_or_default()
}

/// The text of the next tool answer; `decision` answers the card that must come first, `None` means no card.
async fn asked_tool(client: &mut Client, factory: &FakeFactory, tool: &str, arguments: Value, decision: Option<&str>) -> String {
    let before = tool_calls_answered(&factory.log).len();
    client.call("agent:send-message", tool_message(tool, arguments)).await.expect("queued");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut decision = decision;
    while tool_calls_answered(&factory.log).len() == before {
        assert!(Instant::now() < deadline, "{tool} gave no answer");
        if let Some(card) = cards(client).await.first() {
            let decision = decision.take().unwrap_or_else(|| panic!("a card for {tool}: {card}"));
            let answer = json!({ "requestId": card["requestId"], "decision": decision });
            client.call("agent:respond-to-approval", answer).await.expect("the answer is taken");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let answer = tool_calls_answered(&factory.log)[before]["contentItems"][0]["text"].as_str().unwrap_or_default().to_string();
    assert!(decision.is_none(), "{tool} did not ask: {answer}");
    main_is_idle(client).await;
    answer
}

async fn server_ended(id: &str) -> String {
    until("the command ends", || dev_servers().info(id).is_some_and(|server| !matches!(server["status"].as_str(), Some("starting" | "running")))).await;
    dev_servers().logs(id, None).expect("the output")
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dev_server_of_an_agent_with_limits_stays_in_its_folders() {
    let folder = tempfile::tempdir().expect("a temp folder");
    // The temporary folders are open to each agent, so the other place is in the build folder.
    let outside = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("a folder outside");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    client.call("agent:update", json!({ "agentId": "agent-1", "access": "workspace" })).await.expect("the limit");
    let (inside, mark) = (workspace_of(&mut client).await.join("inside"), outside.path().join("mark"));
    let command = format!("touch inside; touch '{}'; echo ended", mark.display());

    let answer = asked_tool(&mut client, &factory, "dev_server_start", json!({ "command": command, "waitSeconds": 1 }), None).await;
    let id = serde_json::from_str::<Value>(&answer).unwrap_or_else(|_| panic!("{answer}"))["id"].as_str().unwrap().to_string();
    let output = server_ended(&id).await;
    assert!(inside.exists() && output.contains("ended"), "{output}");
    assert!(!mark.exists(), "the command wrote outside of the folders of the agent");

    std::fs::remove_file(&inside).unwrap();
    dev_servers().restart(&id).await.expect("the person starts it again");
    server_ended(&id).await;
    assert!(inside.exists() && !mark.exists(), "the limits stay after a restart");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dev_server_waits_for_the_user_when_the_agent_asks_first() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let automatic = Arc::new(AtomicBool::new(false));
    let setting = automatic.clone();
    set_option_source(&host, "autoApproves", Arc::new(move |_: &[Value]| json!(setting.load(Ordering::SeqCst))));
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let workspace = workspace_of(&mut client).await;
    let start = |name: &str| json!({ "command": format!("echo {name} > {name}"), "waitSeconds": 1 });

    let refused = asked_tool(&mut client, &factory, "dev_server_start", start("refused"), Some("decline")).await;
    assert!(refused.contains("Deny"), "{refused}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!workspace.join("refused").exists(), "the command ran before the answer");
    asked_tool(&mut client, &factory, "dev_server_start", start("accepted"), Some("accept")).await;
    until("the accepted command runs", || workspace.join("accepted").exists()).await;

    automatic.store(true, Ordering::SeqCst);
    asked_tool(&mut client, &factory, "dev_server_start", start("automatic"), None).await;
    until("the command of an agent without limits runs", || workspace.join("automatic").exists()).await;
}

#[derive(Default)]
struct Projects(Mutex<Vec<(String, Value)>>);

impl ProjectTools for Projects {
    fn call(&self, channel: &str, payload: Value) -> BoxFuture<Result<Value, String>> {
        let project = json!({ "id": "p1", "name": "Shop", "mainFolder": "/shop", "accessLevel": "strict", "agentIds": ["agent-1"] });
        let answer = if channel == "projects:list" {
            json!([project])
        } else {
            lock(&self.0).push((channel.to_string(), payload));
            json!({ "project": project, "agents": [], "folders": [] })
        };
        Box::pin(async move { Ok(answer) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_user_widens_the_limits_of_an_agent_through_a_project() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let projects = Arc::new(Projects::default());
    set_project_tools(&host, Some(projects.clone()));
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    idle_main(&mut client).await;
    let open_project = json!({ "name": "All", "mainFolder": "/", "accessLevel": "open", "existingAgentIds": ["agent-1"] });
    let sent = || lock(&projects.0).iter().map(|(channel, _)| channel.clone()).collect::<Vec<_>>();

    asked_tool(&mut client, &factory, "create_project", open_project.clone(), None).await;
    assert_eq!(sent()[0], "projects:create", "the message of the person is the approval for an agent without limits");
    lock(&projects.0).clear();

    client.call("agent:update", json!({ "agentId": "agent-1", "access": "workspace" })).await.expect("the limit");
    for (tool, arguments) in [
        ("create_project", open_project),
        ("update_project", json!({ "projectId": "p1", "accessLevel": "open" })),
        ("update_project", json!({ "projectId": "p1", "mainFolder": "/" })),
        ("add_agent_to_project", json!({ "projectId": "p1", "agentId": "agent-1" })),
        ("remove_agent_from_project", json!({ "projectId": "p1", "agentId": "agent-1" })),
    ] {
        let answer = asked_tool(&mut client, &factory, tool, arguments, Some("decline")).await;
        assert!(answer.contains("declined"), "{tool}: {answer}");
        assert_eq!(sent(), Vec::<String>::new(), "{tool} changed a project");
    }
    asked_tool(&mut client, &factory, "update_project", json!({ "projectId": "p1", "name": "Shop 2" }), None).await;
    assert_eq!(sent(), ["projects:update"], "a new name does not change the limits");
}

fn start_app(folder: &Path) -> (Arc<AgentHost>, Arc<FakeFactory>, Client) {
    let (host, factory) = open(folder);
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    (host, factory, Client::start(registry))
}

async fn restart_tick(host: &Arc<AgentHost>, now: u64) {
    let tick = move |host: Arc<AgentHost>| async move { codebot_agent_host::restart_resume::tick(&host, now, Some(50)).await };
    host.run(tick).await.expect("the tick");
}

fn automatic_turns(log: &Log) -> Vec<(String, String, String)> {
    turns_with_any(log, "automatic message from CodeBot")
}

async fn crash_while_one_agent_works(folder: &Path) -> Vec<Value> {
    let (host, factory, mut client) = start_app(folder);
    idle_main(&mut client).await;
    let worker = make_worker(&mut client).await;
    worker_is_idle(&host, &factory.log, &worker).await;
    client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
    until("the turn runs", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
    until("the turn is shown", || !live_chat(&host, "agent-1")["activeTurnId"].is_null()).await;
    restart_tick(&host, codebot_restart_guard::now_ms()).await;
    let working = codebot_restart_guard::plan::working(&folder.join("userData"));
    assert_eq!(working.units.iter().map(|unit| unit.agent_id.as_str()).collect::<Vec<_>>(), ["agent-1"]);
    modes_with(&factory.log, "please hang")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_crash_only_the_agent_that_worked_is_told_once_to_go_on() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let data = folder.path().join("userData");
    let mode_before = crash_while_one_agent_works(folder.path()).await;
    let now = codebot_restart_guard::now_ms();
    assert_eq!(codebot_restart_guard::plan::at_start(&data, Some(now - 60_000), now).agents, 1);
    assert_eq!(codebot_restart_guard::plan::at_start(&data, Some(now - 30_000), now).agents, 1);

    let (host, factory, mut client) = start_app(folder.path());
    client.call("agent:list", Value::Null).await.expect("the app starts");
    let chat = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
    let low = |host: Arc<AgentHost>| async move { codebot_agent_host::restart_resume::tick(&host, codebot_restart_guard::now_ms(), Some(5)).await };
    host.run(low).await.expect("the tick");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(automatic_turns(&factory.log).is_empty());
    restart_tick(&host, codebot_restart_guard::now_ms() + 60_000).await;
    until("the agent goes on", || !automatic_turns(&factory.log).is_empty()).await;
    let prompt = automatic_turns(&factory.log)[0].2.clone();
    assert!(prompt.contains("It is not an approval"), "{prompt}");
    assert!(prompt.contains("CodeBot stopped unexpectedly at "), "{prompt}");
    for minute in 1..4 {
        restart_tick(&host, codebot_restart_guard::now_ms() + minute * 60_000).await;
    }
    until("the turn ends", || is_idle(&host, "agent-1")).await;
    assert_eq!(automatic_turns(&factory.log).len(), 1);
    assert!(codebot_restart_guard::plan::resume(&data).items.is_empty());
    let chat_after = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
    let messages = chat_after["messages"].as_array().expect("messages");
    let line: Vec<&Value> = messages.iter().filter(|m| m["text"].as_str().is_some_and(|t| t.starts_with("CodeBot stopped"))).collect();
    assert_eq!(line.len(), 1, "{messages:#?}");
    assert_eq!((&line[0]["author"], &line[0]["itemType"]), (&json!("system"), &json!("plan-continuation")));
    assert!(line[0]["senderAgentId"].is_null() && line[0]["exchange"].is_null());
    let closed = "CodeBot closed before the agent finished";
    assert!(!messages.iter().any(|m| m["text"].as_str().is_some_and(|t| t.starts_with(closed))), "{chat} {messages:#?}");
    assert_eq!(modes_with(&factory.log, "automatic message from CodeBot")[..1], mode_before[..1], "the mode stays as it was");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_crash_each_chat_that_does_not_go_on_says_that_it_stopped() {
    const CLOSED: &str = "CodeBot closed before the agent finished. Send a message to continue.";
    let folder = tempfile::tempdir().expect("a temp folder");
    let data = folder.path().join("userData");
    let task = {
        let (host, factory, mut client) = start_app(folder.path());
        idle_main(&mut client).await;
        client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" })).await.expect("queued");
        turn_runs(&mut client).await;
        let input = json!({ "agentId": "agent-1", "text": "please hang in the thread", "clientMessageId": "t1" });
        let task = client.call("agent:tasks:start", input).await.expect("thread");
        until("the thread works", || !turns_with_any(&factory.log, "please hang in the thread").is_empty()).await;
        restart_tick(&host, codebot_restart_guard::now_ms()).await;
        task["id"].as_str().expect("the thread").to_string()
    };
    let now = codebot_restart_guard::now_ms();
    codebot_restart_guard::plan::at_start(&data, Some(now - 60_000), now);
    let (host, factory, mut client) = start_app(folder.path());
    client.call("agent:list", Value::Null).await.expect("the app starts");
    let started = host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.expect("the agent thread");
    started.map_err(|error| error.message).expect("the start of the app is complete");
    let main = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
    let thread = client.call("agent:tasks:read", json!({ "agentId": "agent-1", "taskId": task })).await.expect("the thread");
    let told =
        |chat: &Value| chat["messages"].as_array().into_iter().flatten().filter(|message| message["text"] == CLOSED).count();
    assert_eq!((told(&main), told(&thread)), (0, 1), "{main} {thread}");
    restart_tick(&host, codebot_restart_guard::now_ms() + 60_000).await;
    until("the main chat goes on", || !automatic_turns(&factory.log).is_empty()).await;
    until("the turn ends", || is_idle(&host, "agent-1")).await;
    restart_tick(&host, codebot_restart_guard::now_ms() + 120_000).await;
    assert_eq!(automatic_turns(&factory.log).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_a_waiting_and_an_old_piece_of_work_are_not_started_again() {
    for case in ["stopped", "waiting", "old"] {
        let folder = tempfile::tempdir().expect("a temp folder");
        let data = folder.path().join("userData");
        {
            let (host, factory, mut client) = start_app(folder.path());
            idle_main(&mut client).await;
            let message = match case {
                "waiting" => new_agent_call(json!({ "name": "Third", "description": "Helps", "initialMessage": "hi", "provider": "codex", "model": "gpt-5.5" })),
                _ => json!({ "agentId": "agent-1", "text": "please hang" }),
            };
            client.call("agent:send-message", message).await.expect("queued");
            until("the turn runs", || !live_chat(&host, "agent-1")["activeTurnId"].is_null()).await;
            if case == "waiting" {
                let deadline = Instant::now() + Duration::from_secs(20);
                loop {
                    let snapshot = client.call("agent:get-runtime-snapshot", Value::Null).await.expect("the snapshot");
                    if snapshot["pendingApprovals"][0].is_object() {
                        break;
                    }
                    assert!(Instant::now() < deadline, "no approval card");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            if case == "stopped" {
                until("the provider has it", || !turns_with_any(&factory.log, "please hang").is_empty()).await;
                let turn = live_chat(&host, "agent-1")["activeTurnId"].as_str().expect("turn").to_string();
                client.call("agent:interrupt", json!({ "agentId": "agent-1", "turnId": turn })).await.expect("stopped");
            }
            restart_tick(&host, codebot_restart_guard::now_ms()).await;
        }
        let now = codebot_restart_guard::now_ms();
        let ended = if case == "old" { now - 25 * 60 * 60 * 1000 } else { now - 60_000 };
        codebot_restart_guard::plan::at_start(&data, Some(ended), now);
        let (host, factory, mut client) = start_app(folder.path());
        client.call("agent:list", Value::Null).await.expect("the app starts");
        client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        restart_tick(&host, codebot_restart_guard::now_ms()).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(automatic_turns(&factory.log).is_empty(), "{case}");
        assert!(codebot_restart_guard::plan::resume(&data).items.is_empty(), "{case}");
        let chat = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
        let told = chat.to_string().contains("more than a day ago");
        assert_eq!(told, case == "old", "{case}: {chat}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_that_another_computer_has_does_not_go_on_here_after_a_crash() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let data = folder.path().join("userData");
    let delivery = {
        let (host, _factory, mut client) = start_app(folder.path());
        idle_main(&mut client).await;
        let input = EnqueueInput {
            sender: json!({ "kind": "user" }),
            recipient_agent_ids: vec!["agent-1".into()],
            text: "work of the other computer".into(),
            ..EnqueueInput::default()
        };
        let receipt = host.mailbox().enqueue(input, Io::Inline).await.expect("queued");
        let id = receipt["deliveries"][0]["id"].as_str().expect("a delivery").to_string();
        host.mailbox().with(|mailbox| mailbox.mark_starting(&id)).expect("claimed");
        let open = json!({ "agent-1": { "computer": "Studio", "deliveries": [id] } });
        std::fs::write(data.join("usage-handoffs.json"), open.to_string()).expect("the open handoff");
        restart_tick(&host, codebot_restart_guard::now_ms()).await;
        assert!(codebot_restart_guard::plan::working(&data).units.is_empty());
        id
    };
    let now = codebot_restart_guard::now_ms();
    codebot_restart_guard::plan::at_start(&data, Some(now - 60_000), now);
    let (host, factory, mut client) = start_app(folder.path());
    client.call("agent:list", Value::Null).await.expect("the app starts");
    restart_tick(&host, codebot_restart_guard::now_ms() + 60_000).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(automatic_turns(&factory.log).is_empty());
    assert!(turns_with_any(&factory.log, "work of the other computer").is_empty());
    let context = host.mailbox().with(|mailbox| mailbox.get_delivery(&delivery)).expect("read").expect("the delivery");
    assert_eq!(context["delivery"]["status"], "failed", "{context}");
    let chat = client.call("agent:read-conversation", json!("agent-1")).await.expect("conversation");
    let told = chat["messages"].as_array().expect("messages").iter().filter(|message| {
        message["author"] == "system" && message["text"].as_str().is_some_and(|text| text.starts_with("Studio got this message"))
    });
    assert_eq!(told.count(), 1, "{chat}");
    let open: Value = serde_json::from_slice(&std::fs::read(data.join("usage-handoffs.json")).expect("the file")).expect("json");
    assert_eq!(open, json!({}));
}

struct MembersOfTheServer;

impl MemberRules for MembersOfTheServer {
    fn member_of_agent(&self, _agent_id: &str) -> Option<String> {
        None
    }
    fn member_of_mcp_server(&self, _mcp_server_id: &str) -> Option<String> {
        None
    }
    fn is_member(&self, person_id: &str) -> bool {
        person_id == "member-1"
    }
    fn mcp_server_lists_agent(&self, _mcp_server_id: &str, _agent_id: &str) -> bool {
        false
    }
    fn claim_agent(&self, _agent_id: &str, _member_id: &str) -> Result<(), String> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_that_goes_on_after_a_crash_carries_only_the_people_with_smaller_rights() {
    for (saved, carried) in [(vec!["owner-1", "local", "member-1"], vec!["member-1"]), (vec!["owner-1"], vec![])] {
        let folder = tempfile::tempdir().expect("a temp folder");
        let data = folder.path().join("userData");
        crash_while_one_agent_works(folder.path()).await;
        let now = codebot_restart_guard::now_ms();
        codebot_restart_guard::plan::at_start(&data, Some(now - 60_000), now);
        let (host, factory, mut client) = start_app(folder.path());
        host.set_member_rules(Arc::new(MembersOfTheServer));
        client.call("agent:list", Value::Null).await.expect("the app starts");
        let mut resume = codebot_restart_guard::plan::resume(&data);
        assert_eq!(resume.items.len(), 1);
        resume.items[0].unit.people = Some(saved.iter().map(|person| (*person).to_string()).collect());
        codebot_restart_guard::plan::save_resume(&data, &resume).expect("saved");
        restart_tick(&host, codebot_restart_guard::now_ms() + 60_000).await;
        until("the agent goes on", || !automatic_turns(&factory.log).is_empty()).await;
        let id = format!("{}{}-agent-1", codebot_agent_host::restart_resume::MESSAGE_PREFIX, resume.items[0].ended_at);
        let people = host.mailbox().with(|mailbox| mailbox.requester_ids(&id));
        assert_eq!(people, carried, "{saved:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocked_thread_of_the_agents_gives_no_sign_of_life() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let data = folder.path().join("userData");
    let (host, _factory, mut client) = start_app(folder.path());
    idle_main(&mut client).await;
    codebot_restart_guard::app::activate(&data, Path::new("/usr/bin/true"), false);
    let beat = || codebot_restart_guard::app::heartbeat(&data).expect("a heartbeat").beat;
    restart_tick(&host, codebot_restart_guard::now_ms()).await;
    let before = beat();
    assert!(before > 0);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let blocker = host.clone();
    let blocked = tokio::task::spawn_blocking(move || {
        blocker.run_blocking(move |_| {
            let _ = held.recv_timeout(Duration::from_secs(20));
        })
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let tick = tokio::time::timeout(Duration::from_millis(500), restart_tick(&host, codebot_restart_guard::now_ms())).await;
    assert!(tick.is_err() && beat() == before, "the tick waits for the thread of the agents");
    release.send(()).expect("released");
    blocked.await.expect("joined").expect("the host runs");
}
