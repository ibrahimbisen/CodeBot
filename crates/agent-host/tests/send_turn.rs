//! A person's message runs a turn end to end on a fake Codex (RT-WIRE3, the critical path of the Tauri app):
//! `agent:send-message` through the real request server, the provider start, the drain, the turn route, the
//! `agent:event`s of the turn, and `agent:read-conversation` with the answer. A second send with the same client
//! message id gives the first receipt (`#sendMessageOnce`).
//!
//! The fake Codex answers as `crates/providers/src/bin/fake-codex.rs` (and `e2e/fixtures/fake-codex.cjs`) do: a
//! thread `thr_1`, turns `turn_<n>`, the answer "hello". The host's folders are in a temp folder; nothing starts a real
//! CLI and nothing reaches a server.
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
    requests: Arc<Mutex<Vec<String>>>,
    /// Turns whose `turn/started` was sent: a process never ends a turn before it announced it.
    started: Arc<Mutex<Vec<String>>>,
}

impl FakeCodex {
    /// The notifications of a turn, after its `turn/start` answer (a separate thread, as a process writes them later).
    /// A message with "hang" starts a turn that runs until `turn/interrupt`.
    fn run_turn(&self, thread: Value, turn: String, hang: bool, subagent: bool) {
        let sender = self.sender.clone();
        let started = self.started.clone();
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
            if subagent {
                let subagents = json!([{
                    "id": "sub_1", "title": "Read the logs", "agentType": null, "prompt": null, "status": "running",
                    "startedAt": "2026-12-11T10:00:00.000Z", "endedAt": null, "steps": [], "error": null, "background": true
                }]);
                note("turn/subagents/updated", json!({ "threadId": thread, "turnId": turn, "subagents": subagents }));
                return;
            }
            let answer = turn.replace("turn", "msg");
            note(
                "item/started",
                json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": answer, "text": "" } }),
            );
            note("item/agentMessage/delta", json!({ "threadId": thread, "turnId": turn, "itemId": answer, "delta": "hello" }));
            note(
                "item/completed",
                json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": answer, "text": "hello" } }),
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
            "thread/start" => json!({ "thread": { "id": "thr_1" } }),
            "thread/resume" => json!({ "thread": { "id": params["threadId"] } }),
            "turn/start" => {
                lock(&self.requests).push(format!("input {}", params["input"]));
                let turn = format!("turn_{}", self.turns.fetch_add(1, Ordering::SeqCst) + 1);
                let hang = params.to_string().contains("hang");
                let subagent = params.to_string().contains("fake-subagent-run");
                self.run_turn(params["threadId"].clone(), turn.clone(), hang, subagent);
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
    requests: Arc<Mutex<Vec<String>>>,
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
        }))
    }
}

/// An event for a failure text: an error in full, a conversation as its messages (author, status, text), else its type.
fn event_summary(event: &Value) -> Value {
    match event["type"].as_str() {
        Some("error") => event.clone(),
        Some("conversation") => {
            let messages = event["snapshot"]["messages"].as_array().cloned().unwrap_or_default();
            let parts: Vec<String> = messages
                .iter()
                .map(|message| format!("{}/{}/{}", message["author"], message["status"], message["text"]))
                .collect();
            json!(format!("conversation r{} turn {} [{}]", event["snapshot"]["revision"], event["snapshot"]["activeTurnId"], parts.join(", ")))
        }
        _ => event["type"].clone(),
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

/// A drain of the agent's queue that waits for its answer (the scheduled drains only log their failures).
async fn drain_now(host: &Arc<AgentHost>) -> Result<(), String> {
    host.run(|host| async move { codebot_agent_host::engine_routes::drain::drain_agent(&host, "agent-1").await })
        .await
        .and_then(|result| result)
        .map_err(|error| error.message)
}

/// The mailbox records of the conversation's messages (their delivery status and error).
fn deliveries_of(host: &Arc<AgentHost>, conversation: &Value) -> Vec<Value> {
    let ids: Vec<String> = conversation["messages"]
        .as_array()
        .map(|messages| messages.iter().filter_map(|message| message["delivery"]["id"].as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    ids.iter()
        .map(|id| host.mailbox().with(|mailbox| mailbox.get_delivery(id)).ok().flatten().unwrap_or(Value::Null))
        .collect()
}

/// The assistant's text in a conversation snapshot.
fn answer(snapshot: &Value) -> Option<String> {
    snapshot["messages"].as_array()?.iter().rev().find_map(|message| {
        let role = message.get("role").or_else(|| message.get("author")).and_then(Value::as_str)?;
        (role == "assistant").then(|| message.get("text").and_then(Value::as_str).unwrap_or_default().to_string())
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_runs_a_turn_on_the_fake_codex_and_the_answer_is_in_the_conversation() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);

    let send = json!({ "agentId": "agent-1", "text": "hi there", "clientMessageId": "client-1" });
    let receipt = client.call("agent:send-message", send.clone()).await.expect("the message is queued");
    let deliveries = receipt["deliveries"].as_array().expect("the deliveries of the receipt");
    assert_eq!(deliveries.len(), 1, "{receipt}");

    // The turn runs; the conversation then has the answer and no running turn.
    let deadline = Instant::now() + Duration::from_secs(20);
    let conversation = loop {
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation");
        let done = answer(&conversation).as_deref() == Some("hello") && conversation["activeTurnId"].is_null();
        if done {
            break conversation;
        }
        if Instant::now() >= deadline {
            let drain = drain_now(&host).await;
            panic!(
                "no answer in time.\nconversation: {conversation}\nprovider requests: {:?}\nevents: {:?}\ndrain: {drain:?}\ndeliveries: {:?}",
                lock(&factory.requests),
                client.events.iter().map(event_summary).collect::<Vec<_>>(),
                deliveries_of(&host, &conversation),
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(conversation["messages"].as_array().is_some_and(|messages| messages
        .iter()
        .any(|message| message.get("text").and_then(Value::as_str) == Some("hi there"))));
    assert!(lock(&factory.requests).iter().any(|method| method == "turn/start"));
    assert!(client.events.iter().any(|event| event["type"] == "conversation"), "the turn sent conversation events");
    client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation");
    loop {
        let listed = client.events.iter().rev().find(|event| event["type"] == "agents-changed").expect("the turn sent the agents");
        let agent = listed["agents"].as_array().and_then(|agents| agents.iter().find(|agent| agent["id"] == "agent-1")).expect("the agent");
        if agent["preview"] == "hello" {
            break;
        }
        assert!(Instant::now() < deadline, "the list shows the answer as the last message: {agent}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation");
    }

    // The same client message id: the receipt of the first message (`receiptForKey`: its deliveries as they are now,
    // so completed), no second turn.
    let again = client.call("agent:send-message", send).await.expect("the second send");
    assert_eq!(again["messageId"], receipt["messageId"]);
    assert_eq!(again["deliveries"][0]["id"], receipt["deliveries"][0]["id"]);
    assert_eq!(again["deliveries"][0]["status"], "completed", "{again}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let turns = lock(&factory.requests).iter().filter(|method| *method == "turn/start").count();
    assert_eq!(turns, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_message_sent_many_times_at_once_is_one_message() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let sends = (0..12).map(|_| {
        let host = host.clone();
        tokio::spawn(async move {
            let input = codebot_agent_host::delivery::SendMessageInput {
                agent_id: "agent-1".into(),
                text: "book the hotel".into(),
                client_message_id: Some("client-1".into()),
                ..Default::default()
            };
            codebot_agent_host::delivery::send_message(&host, input, None, None, false).await.expect("the receipt")
        })
    });
    let mut message_ids = std::collections::BTreeSet::new();
    for send in sends.collect::<Vec<_>>() {
        message_ids.insert(send.await.expect("the send")["messageId"].as_str().expect("the message id").to_string());
    }
    assert_eq!(message_ids.len(), 1, "a repeated send made a second message");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let turns = lock(&factory.requests).iter().filter(|method| *method == "turn/start").count();
    assert!(turns <= 1, "a repeated send started a second turn");
}

fn message_ids(chat: &Value) -> Vec<String> {
    chat["messages"].as_array().into_iter().flatten().map(|message| message["id"].as_str().unwrap_or_default().to_string()).collect()
}

/// The messages of the newest conversation events of the agent, as ids.
fn sent_chats(events: &[Value]) -> Vec<Vec<String>> {
    events.iter().filter(|event| event["type"] == "conversation").map(|event| message_ids(&event["snapshot"])).collect()
}

async fn answered(client: &mut Client, text: &str) -> Value {
    let send = json!({ "agentId": "agent-1", "text": text, "clientMessageId": format!("client-{text}") });
    client.call("agent:send-message", send).await.expect("the message is queued");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let chat = client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation");
        let messages = chat["messages"].as_array().cloned().unwrap_or_default();
        let asked = messages.iter().position(|message| message["text"] == text);
        if chat["activeTurnId"].is_null() && asked.is_some_and(|at| messages[at..].iter().any(|message| message["author"] == "assistant")) {
            return chat;
        }
        assert!(Instant::now() < deadline, "no answer in time: {}", event_summary(&json!({ "type": "conversation", "snapshot": chat })));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A window takes a chat event with fewer than 100 messages as the whole chat and drops the messages that are not in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_with_more_than_a_hundred_messages_never_goes_out_as_a_short_chat() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    let chat = answered(&mut client, "first").await;

    // One long turn, which does not fit into a page together with the next message.
    let after = chat["messages"].as_array().and_then(|messages| messages.last()).expect("the first answer")["createdAt"].clone();
    let old = |index: usize| {
        json!({
            "id": format!("old-{index:03}"), "turnId": "turn-long", "author": "assistant", "text": format!("step {index}"),
            "status": "completed", "createdAt": after
        })
    };
    let changes = json!({
        "agentId": "agent-1", "threadId": chat["threadId"], "activeTurnId": null, "eventType": "test.long-turn",
        "changedMessages": (0..100).map(old).collect::<Vec<_>>()
    });
    host.store()
        .expect("the store")
        .database()
        .with(|db| codebot_agent_host::ports::database::persist_conversation_changes(db, changes.as_object().expect("an object")))
        .expect("the long turn is saved");
    let thread = chat["threadId"].as_str().expect("the thread");
    host.conversation().with(&host, |runtime| runtime.reload_main_chat("agent-1", thread)).expect("the chat").expect("the long turn is in the live chat");

    client.events.clear();
    answered(&mut client, "second").await;
    answered(&mut client, "third").await;
    // The end of the first answer, from before the long turn, can still come first.
    let sent: Vec<Vec<String>> = sent_chats(&client.events).into_iter().skip_while(|ids| *ids == message_ids(&chat)).collect();
    assert!(sent.len() > 4, "{} events", sent.len());
    let short: Vec<usize> = sent.iter().map(Vec::len).filter(|length| *length < 100).collect();
    assert!(short.is_empty(), "short chats went out: {short:?} of {:?}", sent.iter().map(Vec::len).collect::<Vec<_>>());

    client.events.clear();
    let last = answered(&mut client, "fourth").await;
    let gone = last["messages"].as_array().and_then(|messages| messages.last()).expect("the answer")["id"].clone();
    client.events.clear();
    let delete = json!({ "agentId": "agent-1", "messageId": gone });
    client.call("agent:delete-conversation-message", delete).await.expect("the message is deleted");
    client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation");
    // Events of the answer that were on their way before the deletion can still come first.
    let sent: Vec<Vec<String>> = sent_chats(&client.events).into_iter().skip_while(|ids| ids.iter().any(|id| gone == json!(id))).collect();
    assert!(!sent.is_empty(), "the deletion reaches the windows");
    for ids in &sent {
        assert!(ids.len() >= 100, "a short chat went out after the deletion: {}", ids.len());
        assert!(!ids.iter().any(|id| gone == json!(id)), "the deleted message is still there");
    }
}

/// The first message of a new agent is in no page of its chat, so only the live chat can get the mark of its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_message_of_a_new_agent_is_not_running_after_its_answer() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    let input = json!({
        "name": "Worker", "description": "Counts files", "avatarSeed": "0b8f0c1e-6f0d-4c57-9d0a-3f1c5b1d7a10", "avatarHue": null,
        "initialMessage": "hello", "provider": "codex", "model": "gpt-5.5", "reasoningEffort": "low"
    });
    let agent = client.call("agent:create", input).await.expect("the agent")["id"].as_str().expect("the id").to_string();
    let stored = || {
        let store = host.store().expect("the store");
        let record = store.get(&agent).expect("the agent is there");
        let thread = record.get("threadId").and_then(Value::as_str).expect("the thread").to_string();
        let read = |db: &codebot_db::store::CodeBotDb| {
            codebot_db::conversation_queries::read_conversation(db.connection(), &agent, Some(&thread))
        };
        store.database().with(read).expect("the stored chat")
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let chat = loop {
        let chat = stored();
        if answer(&chat).as_deref() == Some("hello") && chat["activeTurnId"].is_null() {
            break chat;
        }
        assert!(Instant::now() < deadline, "no answer in time: {chat}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let first = chat["messages"].as_array().and_then(|messages| messages.iter().find(|message| message["itemType"] == "agent_welcome"));
    assert_eq!(first.expect("the first message")["delivery"]["status"], "completed", "{chat}");
}

/// A moved chat comes after its agent, which can have an open chat by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_history_of_a_moved_agent_is_in_its_open_chat() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    answered(&mut client, "first").await;
    let old = json!({ "id": "old", "author": "user", "source": "user", "text": "from the other computer", "status": "completed", "createdAt": "2026-01-01T00:00:00.000Z" });
    let input = json!({ "agentId": "agent-1", "thread": { "main": true, "messages": [old] }, "files": {}, "agentIds": {}, "routineIds": {}, "runIds": {} });
    host.run(move |host| async move { codebot_agent_host::transfer_parts::import_transfer_history(&host, &input, "reader").await })
        .await
        .expect("the host runs")
        .expect("the history comes in");
    let chat = host.conversation().with(&host, |runtime| runtime.loaded_snapshot("agent-1").cloned()).expect("the chats").expect("the open chat");
    let texts: Vec<&str> = chat["messages"].as_array().expect("the messages").iter().filter_map(|message| message["text"].as_str()).collect();
    assert_eq!(texts.first(), Some(&"from the other computer"), "{texts:?}");
    assert!(texts.contains(&"first") && texts.contains(&"hello"), "{texts:?}");
}

/// `AgentService.initialize` runs to its end on a new profile (BOOT saw "No such method:
/// runtime:planContinuation.init" stop it at the plan chains).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_service_starts_on_a_new_profile() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let started = host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await;
    assert!(matches!(started, Ok(Ok(()))), "{:?}", started.map(|inner| inner.map_err(|error| error.message)).map_err(|error| error.message));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_send_fails_with_the_text_of_electron() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    let error = client.call("agent:send-message", json!({ "agentId": "agent-1", "text": "  " })).await.unwrap_err();
    assert_eq!(error["message"], codebot_agent_host::texts::text("error.agent.messageOrAttachmentRequired"));
    let error = client.call("agent:acknowledge-failed-turn", json!({ "agentId": "agent-1" })).await.unwrap_err();
    assert_eq!(error["message"], "turnId is required.");
    assert_eq!(client.call("agent:acknowledge-failed-turn", json!({ "agentId": "agent-1", "turnId": "t" })).await, Ok(Value::Null));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_subagent_is_in_the_runtime_snapshot_that_the_sidebar_reads() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    client
        .call("agent:send-message", json!({ "agentId": "agent-1", "text": "fake-subagent-run" }))
        .await
        .expect("the message is queued");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation");
        let latest = client.events.iter().rev().find(|event| event["type"] == "runtime-snapshot");
        let running = latest.and_then(|event| {
            event["snapshot"]["subagentTurns"]
                .as_array()?
                .iter()
                .find(|turn| turn["agentId"] == "agent-1")
                .map(|turn| turn["running"].clone())
        });
        if running == Some(json!(1)) {
            break;
        }
        if Instant::now() >= deadline {
            panic!(
                "no runtime snapshot with the running subagent.\nlatest snapshot: {latest:?}\nrequests: {:?}\nevents: {:?}",
                lock(&factory.requests),
                client.events.iter().map(event_summary).collect::<Vec<_>>(),
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let pulled = client.call("agent:get-runtime-snapshot", json!(null)).await.expect("the runtime snapshot");
    assert_eq!(pulled["subagentTurns"][0]["agentId"], "agent-1", "{pulled}");
    let main_thread = client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation")["threadId"].clone();
    assert!(main_thread.is_string(), "{main_thread}");
    assert_eq!(pulled["subagentTurns"][0]["threads"], json!([{ "threadId": main_thread, "running": 1 }]), "{pulled}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_ends_the_running_turn_through_the_provider() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    client
        .call("agent:send-message", json!({ "agentId": "agent-1", "text": "please hang" }))
        .await
        .expect("the message is queued");
    let deadline = Instant::now() + Duration::from_secs(20);
    let turn_id = loop {
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation");
        if let Some(turn) = conversation["activeTurnId"].as_str() {
            break turn.to_string();
        }
        if Instant::now() >= deadline {
            let drain = drain_now(&host).await;
            panic!(
                "no running turn: {conversation}\nrequests: {:?}\ndrain: {drain:?}\ndeliveries: {:?}",
                lock(&factory.requests),
                deliveries_of(&host, &conversation)
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let stopped = client.call("agent:interrupt", json!({ "agentId": "agent-1", "turnId": turn_id })).await;
    assert_eq!(stopped, Ok(Value::Null));
    assert!(lock(&factory.requests).iter().any(|method| method == "turn/interrupt"));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation");
        if conversation["activeTurnId"].is_null() {
            break;
        }
        assert!(Instant::now() < deadline, "the turn still runs: {conversation}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let error = client.call("agent:interrupt", json!({ "agentId": "agent-1" })).await.unwrap_err();
    assert_eq!(error["message"], "turnId is required.");
}

/// The first message of a new thread (`agent:tasks:start`) goes through the delivery of `agent:send-message` with the
/// thread's `taskId`. Before, the shell answered every new thread with "CodeBot is not ready." (a stand-in of
/// `threads::deps::send_message`), and the message stayed in the composer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_thread_starts_with_its_first_message() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    client
        .call("agent:send-message", json!({ "agentId": "agent-1", "text": "hello" }))
        .await
        .expect("the agent exists after its first message");

    let start = json!({ "agentId": "agent-1", "text": "a new thread", "clientMessageId": "thread-client-1" });
    let task = client.call("agent:tasks:start", start.clone()).await.expect("the new thread starts");
    let task_id = task["id"].as_str().unwrap_or_else(|| panic!("the task id: {task}")).to_string();
    assert_ne!(task["title"], Value::Null, "{task}");

    // The same client message id gives the same thread, not a second one.
    let again = client.call("agent:tasks:start", start).await.expect("the second start");
    assert_eq!(again["id"], json!(task_id));
    let tasks = client.call("agent:tasks:list", json!("agent-1")).await.expect("the threads");
    let listed: Vec<&Value> = tasks["tasks"].as_array().map_or(vec![], |all| all.iter().filter(|listed| listed["id"] == json!(task_id)).collect());
    assert_eq!(listed.len(), 1, "{tasks}");
    // The first message is in the new thread's queue (the drain then runs it), not lost.
    let queued = listed[0]["queuedMessages"].as_array().map_or(0, Vec::len);
    assert_eq!(queued, 1, "{tasks}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_learns_that_a_message_came_from_another_device() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let mut registry = Registry::new();
    codebot_agent_host::register(&mut registry, &host);
    let mut client = Client::start(registry);
    let turn_inputs = || lock(&factory.requests).iter().filter(|request| request.starts_with("input ")).cloned().collect::<Vec<_>>();
    let note = "[Sent from another device, not from this computer.]";

    for (text, from_other_device) in [("typed here", false), ("typed there", true)] {
        let count = turn_inputs().len();
        let input = codebot_agent_host::delivery::SendMessageInput {
            agent_id: "agent-1".into(),
            text: text.into(),
            from_other_device,
            ..codebot_agent_host::delivery::SendMessageInput::default()
        };
        host.run(move |host| async move {
            codebot_agent_host::delivery::send_message(&host, input, None, None, false).await
        })
        .await
        .expect("the host runs")
        .expect("the message is queued");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let conversation = client.call("agent:read-conversation", json!("agent-1")).await.expect("the conversation");
            let answered = conversation["messages"]
                .as_array()
                .is_some_and(|all| all.iter().any(|message| message["author"] == "assistant" && message["status"] == "completed"));
            if turn_inputs().len() > count && answered && conversation["activeTurnId"].is_null() {
                break;
            }
            assert!(Instant::now() < deadline, "no turn: {conversation}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let sent = &turn_inputs()[count];
        assert!(sent.contains(text), "{sent}");
        assert_eq!(sent.contains(note), from_other_device, "{sent}");
    }
}
