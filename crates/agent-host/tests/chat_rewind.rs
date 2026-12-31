use async_trait::async_trait;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::ports::Answer;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::runtime::{CliLookup, provider_for_agent};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, DriverFactory, ProviderContext};
use codebot_agent_host::reads::message_deletion::Access;
use codebot_agent_host::rewind::{self, ReadInput, RewindInput, UndoInput};
use codebot_agent_host::store::NewAgentInput;
use codebot_agent_host::texts::text;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use codebot_runtime::conversation_runtime::Target;
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const OWNER: Access<'static> = Access { member_id: None, delete_any: true };

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Lookup(CliInfo);

impl CliLookup for Lookup {
    fn choose(&self, provider: &str, _: Option<String>, _: bool, _: bool) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        if provider != "claude" && !self.0.executable.starts_with("/fake/") {
            return Box::pin(async { Err(CliError { message: "not here".into(), code: "missing" }) });
        }
        let cli = self.0.clone();
        Box::pin(async move { Ok(InstalledFirstChoice { cli, passed_over: None }) })
    }
}

fn cli(executable: &str, version: &str) -> CliInfo {
    CliInfo { executable: executable.into(), version: version.into(), source: CliSource::System, launch_path: None, incomplete: false }
}

#[derive(Default)]
struct Script {
    requests: Mutex<Vec<(String, Value)>>,
    senders: Mutex<Vec<mpsc::UnboundedSender<RuntimeEvent>>>,
    threads: AtomicU64,
    turns: AtomicU64,
    background: AtomicU64,
    started: Mutex<Vec<String>>,
    ignores_stops: AtomicBool,
}

impl Script {
    fn named(&self, method: &str) -> Vec<Value> {
        lock(&self.requests).iter().filter(|(name, _)| name == method).map(|(_, params)| params.clone()).collect()
    }

    fn chats(&self) -> Vec<Value> {
        self.named("thread/start").into_iter().filter(|params| params["ephemeral"] != true).collect()
    }

    fn asked(&self) -> Vec<Value> {
        self.named("turn/start").into_iter().filter(|params| params["threadId"] != "aside").collect()
    }

    fn note(&self, method: &str, params: Value) {
        for sender in lock(&self.senders).iter() {
            let _ = sender.send(RuntimeEvent::Notification { method: method.into(), params: params.clone() });
        }
    }
}

struct Fake {
    provider: String,
    script: Arc<Script>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
}

#[async_trait]
impl RuntimeClient for Fake {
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
        lock(&self.script.requests).push((method.to_string(), params.clone()));
        let script = Arc::clone(&self.script);
        let tasks = script.background.load(Ordering::SeqCst);
        Ok(match method {
            "account/read" => json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } }),
            "model/list" => {
                let model = if self.provider == "claude" { "haiku" } else { "gpt-5.5" };
                json!({ "data": [{ "id": model, "model": model, "displayName": model }], "nextCursor": null })
            }
            "thread/start" if params["ephemeral"] == true => json!({ "thread": { "id": "aside" } }),
            "turn/start" if params["threadId"] == "aside" => {
                let turn = json!({ "id": "aside-turn", "status": "failed", "error": { "message": "no" } });
                script.note("turn/completed", json!({ "threadId": "aside", "turn": turn }));
                json!({ "turn": { "id": "aside-turn", "status": "inProgress" } })
            }
            "thread/start" | "thread/fork" => {
                let id = format!("session-{}", script.threads.fetch_add(1, Ordering::SeqCst) + 1);
                json!({ "thread": { "id": id }, "forked": params.get("forkFrom").is_some() })
            }
            "thread/resume" => json!({ "thread": { "id": params["threadId"] } }),
            "codebot/session/background" => json!({ "tasks": tasks, "sparesOnStop": true }),
            "codebot/session/detach" => json!({ "tasks": tasks }),
            "turn/start" => {
                let turn = format!("turn-{}", script.turns.fetch_add(1, Ordering::SeqCst) + 1);
                let (thread, hangs) = (params["threadId"].clone(), params["input"].to_string().contains("hang here"));
                let id = turn.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    script.note("turn/started", json!({ "threadId": thread, "turn": { "id": id } }));
                    lock(&script.started).push(id.clone());
                    if hangs {
                        return;
                    }
                    let item = json!({ "type": "agentMessage", "id": format!("answer-{id}"), "text": format!("answer of {id}") });
                    script.note("item/completed", json!({ "threadId": thread, "turnId": id, "item": item }));
                    std::thread::sleep(Duration::from_millis(100));
                    script.note("turn/completed", json!({ "threadId": thread, "turn": { "id": id, "status": "completed" } }));
                });
                json!({ "turn": { "id": turn, "status": "inProgress" } })
            }
            "turn/interrupt" if script.ignores_stops.load(Ordering::SeqCst) => json!({}),
            "turn/interrupt" => {
                while !lock(&script.started).iter().any(|turn| params["turnId"] == turn.as_str()) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                script.note("turn/completed", json!({ "threadId": params["threadId"], "turn": { "id": params["turnId"], "status": "interrupted" } }));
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

struct Factory(Arc<Script>);

impl ClientFactory for Factory {
    fn create(&self, provider: &str, _: &CliInfo, _: Duration, _: &dyn ProviderContext) -> Result<Arc<dyn RuntimeClient>, String> {
        let (sender, receiver) = mpsc::unbounded_channel();
        lock(&self.0.senders).push(sender);
        Ok(Arc::new(Fake {
            provider: provider.into(),
            script: Arc::clone(&self.0),
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
        }))
    }
}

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

struct Chat {
    host: Arc<AgentHost>,
    agent: String,
}

fn host_in(folder: &Path, lookup: CliInfo) -> Arc<AgentHost> {
    let host = AgentHost::with_hooks(
        AgentHostConfig {
            user_data: folder.join("userData"),
            home: folder.join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services: AppServices::not_ready(),
        },
        HostHooks::default(),
    );
    stand_in_ports(&host);
    host.providers().set_cli_lookup(Arc::new(Lookup(lookup)));
    host
}

async fn start(host: &Arc<AgentHost>) {
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().map_err(|error| error.message).unwrap();
}

async fn chat(host: Arc<AgentHost>, provider: &'static str, model: &'static str) -> Chat {
    start(&host).await;
    let input = NewAgentInput {
        name: "Ada".into(),
        description: String::new(),
        avatar_seed: json!("seed-1"),
        avatar_hue: Some(Value::Null),
        avatar_color: None,
        project_id: None,
    };
    let agent = host.run(move |host| async move { host.store()?.create_agent(&input, None).await }).await.unwrap().unwrap();
    let agent = agent["id"].as_str().unwrap().to_string();
    host.run(move |host| async move { host.providers().ensure_provider(provider).await.map_err(|error| error.message()) }).await.unwrap().unwrap();
    let mut change = Map::new();
    change.insert("agentId".into(), json!(agent));
    change.insert("provider".into(), json!(provider));
    change.insert("model".into(), json!(model));
    host.run(move |host| async move { codebot_agent_host::lifecycle::service::update(&host, change, None, true).await })
        .await
        .unwrap()
        .map_err(|error| error.message)
        .unwrap();
    Chat { host, agent }
}

impl Chat {
    async fn send(&self, id: &str, words: &str) {
        self.send_as(id, words, None).await;
    }

    async fn send_as(&self, id: &str, words: &str, member: Option<&str>) {
        self.send_in_mode(id, words, member, None).await;
    }

    async fn queue(&self, id: &str, words: &str, member: Option<&str>) {
        self.send_in_mode(id, words, member, Some("queue")).await;
    }

    async fn hang(&self, id: &str, member: Option<&str>) {
        self.send_as(id, "hang here", member).await;
        self.until("a running turn", 20, |snapshot| {
            let message = snapshot["messages"].as_array().unwrap().iter().find(|message| message["text"] == "hang here");
            snapshot["activeTurnId"] == "turn-2" && message.is_some_and(|message| message["delivery"]["status"] == "running")
        })
        .await;
    }

    async fn send_in_mode(&self, id: &str, words: &str, member: Option<&str>, mode: Option<&str>) {
        let sender = member.map(|id| json!({ "id": id, "name": id, "role": if id == "owner" { "owner" } else { "member" } }));
        let input = codebot_agent_host::delivery::SendMessageInput {
            agent_id: self.agent.clone(),
            text: words.into(),
            client_message_id: Some(id.into()),
            busy_message_mode: mode.map(str::to_string),
            ..Default::default()
        };
        self.host
            .run(move |host| async move { codebot_agent_host::delivery::send_message(&host, input, sender, None, false).await })
            .await
            .unwrap()
            .map_err(|error| error.message)
            .unwrap();
    }

    async fn snapshot(&self) -> Value {
        let agent = self.agent.clone();
        self.host.run(move |host| async move { codebot_agent_host::conversation::read(&host, &agent) }).await.unwrap().unwrap()
    }

    async fn texts(&self) -> Vec<String> {
        let snapshot = self.snapshot().await;
        let shown = snapshot["messages"].as_array().unwrap().iter().filter(|message| message["author"] != "system");
        shown.map(|message| message["text"].as_str().unwrap_or_default().to_string()).collect()
    }

    async fn until(&self, what: &str, seconds: u64, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        loop {
            let snapshot = self.snapshot().await;
            if done(&snapshot) {
                return snapshot;
            }
            assert!(Instant::now() < deadline, "{what}: {snapshot}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn ask(&self, id: &str, words: &str, seconds: u64) -> String {
        let before = answers(&self.snapshot().await).len();
        self.send(id, words).await;
        let snapshot = self.until(words, seconds, |snapshot| rests(snapshot) && answers(snapshot).len() > before).await;
        answers(&snapshot).pop().unwrap()
    }

    async fn id_of(&self, words: &str) -> String {
        let snapshot = self.snapshot().await;
        let found = snapshot["messages"].as_array().unwrap().iter().find(|message| message["text"] == words).cloned();
        found.unwrap_or_else(|| panic!("no {words}: {snapshot}"))["id"].as_str().unwrap().to_string()
    }

    async fn state(&self, message_id: Option<String>) -> Value {
        let input = ReadInput { agent_id: self.agent.clone(), message_id };
        self.host.run(move |host| async move { rewind::read(&host, &input, OWNER).await }).await.unwrap().map_err(|error| error.message).unwrap()
    }

    async fn go_back(&self, words: &str) -> Result<Value, String> {
        let input = RewindInput { agent_id: self.agent.clone(), message_id: self.id_of(words).await };
        self.host.run(move |host| async move { rewind::rewind(&host, &input, OWNER).await }).await.unwrap().map_err(|error| error.message)
    }

    async fn undo(&self, rewind_id: &str) -> Result<(), String> {
        let input = UndoInput { agent_id: self.agent.clone(), rewind_id: rewind_id.into() };
        self.host.run(move |host| async move { rewind::undo(&host, &input, OWNER).await }).await.unwrap().map_err(|error| error.message)
    }
}

fn rests(snapshot: &Value) -> bool {
    let mut messages = snapshot["messages"].as_array().into_iter().flatten();
    snapshot["activeTurnId"].is_null()
        && messages.all(|message| !matches!(message["delivery"]["status"].as_str(), Some("queued" | "starting" | "running")))
}

fn answers(snapshot: &Value) -> Vec<String> {
    let messages = snapshot["messages"].as_array().into_iter().flatten();
    messages
        .filter(|message| message["status"] == "completed" && codebot_agent_host::conversation::is_answer(message))
        .map(|message| message["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

async fn fake_chat(folder: &Path, provider: &'static str) -> (Chat, Arc<Script>) {
    let script = Arc::new(Script::default());
    let host = host_in(folder, cli("/fake/bin/cli", "9.9.9"));
    host.providers().set_client_factory(Arc::new(Factory(Arc::clone(&script))));
    (chat(host, provider, if provider == "claude" { "haiku" } else { "gpt-5.5" }).await, script)
}

async fn three(chat: &Chat) {
    chat.ask("m1", "one", 20).await;
    chat.ask("m2", "two", 20).await;
    chat.ask("m3", "three", 20).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_goes_back_and_the_next_message_starts_from_there() {
    let folder = tempfile::tempdir().unwrap();
    let (chat, script) = fake_chat(folder.path(), "claude").await;
    three(&chat).await;
    let target = chat.id_of("two").await;
    let state = chat.state(Some(target.clone())).await;
    assert_eq!(state["offer"], json!({ "laterMessages": 3, "stoppingHelpers": 0, "working": false, "pausesWork": false }));
    assert_eq!(state["undo"], Value::Null);

    let done = chat.go_back("two").await.unwrap();
    assert_eq!(chat.texts().await, ["one", "answer of turn-1"]);
    let undo = chat.state(None).await["undo"].clone();
    assert_eq!(undo["rewindId"], done["rewindId"]);
    assert_eq!(script.named("codebot/session/detach").len(), 1);

    chat.undo(done["rewindId"].as_str().unwrap()).await.unwrap();
    assert_eq!(chat.texts().await, ["one", "answer of turn-1", "two", "answer of turn-2", "three", "answer of turn-3"]);
    assert_eq!(chat.state(None).await["undo"], Value::Null);

    let done = chat.go_back("two").await.unwrap();
    chat.ask("m4", "four", 20).await;
    assert_eq!(chat.texts().await, ["one", "answer of turn-1", "four", "answer of turn-4"]);
    let starts = script.chats();
    let fork = &starts.last().unwrap()["forkFrom"];
    assert_eq!(fork["threadId"], "session-1", "{starts:?}");
    let before: Vec<&str> = fork["beforeIds"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(before.contains(&target.as_str()) && before.contains(&"turn-2") && before.contains(&"turn-3"), "{before:?}");
    assert!(!before.contains(&"turn-1"), "{before:?}");
    assert_eq!(chat.state(None).await["undo"], Value::Null);
    assert_eq!(chat.undo(done["rewindId"].as_str().unwrap()).await.unwrap_err(), text("error.backend.chatRewindUndoEnded"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn going_back_while_the_agent_works_stops_only_the_main_turn() {
    let folder = tempfile::tempdir().unwrap();
    let (chat, script) = fake_chat(folder.path(), "claude").await;
    chat.ask("m1", "one", 20).await;
    script.background.store(2, Ordering::SeqCst);
    chat.hang("m2", None).await;
    chat.send("m3", "waits").await;
    let state = chat.state(Some(chat.id_of("hang here").await)).await;
    assert_eq!(state["offer"], json!({ "laterMessages": 1, "stoppingHelpers": 0, "working": true, "pausesWork": false }));

    chat.go_back("hang here").await.unwrap();
    assert_eq!(chat.texts().await, ["one", "answer of turn-1"]);
    let stops = script.named("turn/interrupt");
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0]["keepsBackgroundWork"], true);

    let result = json!({ "threadId": "session-1", "taskId": "task-1", "status": "completed", "report": true, "text": "The logs are clean." });
    script.note("codebot/background-result", result);
    let snapshot = chat.until("the result of the helper", 20, |snapshot| answers(snapshot).len() == 2).await;
    let shown = answers(&snapshot).pop().unwrap();
    assert!(shown.starts_with(&text("status.agent.earlierHelperResult")) && shown.ends_with("The logs are clean."), "{shown}");
    assert_ne!(chat.state(None).await["undo"], Value::Null, "a result does not end the undo");

    chat.ask("m4", "four", 20).await;
    assert_eq!(script.asked().len(), 3, "the message that waited was taken back");
    let sent = script.asked().last().unwrap().to_string();
    assert!(sent.contains("The logs are clean."), "{sent}");
}

async fn goes_back_past_a_turn_that_the_chat_does_not_show(started: bool) {
    let folder = tempfile::tempdir().unwrap();
    let (chat, script) = fake_chat(folder.path(), "claude").await;
    chat.ask("m1", "one", 20).await;
    chat.hang("m2", None).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while started && chat.host.turns().turn_started_at("turn-2").is_none() {
        assert!(Instant::now() < deadline, "the turn does not start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let target = Target::Agent(chat.agent.clone());
    let hidden = chat.host.run(move |host| async move {
        host.conversation().with(&host, |runtime| {
            runtime.edit_snapshot(&target, |live| live["activeTurnId"] = Value::Null);
            runtime.emit_conversation(&target, None, None)
        })
    });
    hidden.await.unwrap().unwrap().unwrap();
    let state = chat.state(Some(chat.id_of("hang here").await)).await;
    assert_eq!(state["offer"]["working"], true, "{state}");
    chat.go_back("hang here").await.unwrap();
    let stops = script.named("turn/interrupt");
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert_eq!((&stops[0]["turnId"], &stops[0]["keepsBackgroundWork"]), (&json!("turn-2"), &json!(true)));
    assert_eq!(chat.texts().await, ["one", "answer of turn-1"]);
    chat.ask("m3", "three", 20).await;
    assert_eq!(chat.texts().await, ["one", "answer of turn-1", "three", "answer of turn-3"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn going_back_stops_a_new_turn_that_the_chat_does_not_show() {
    goes_back_past_a_turn_that_the_chat_does_not_show(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn going_back_stops_a_started_turn_that_the_chat_does_not_show() {
    goes_back_past_a_turn_that_the_chat_does_not_show(true).await;
}

fn asks_both_waiting_messages(script: &Script) {
    let asked: Vec<String> = script.asked().iter().map(|params| params["input"].to_string()).collect();
    assert_eq!(asked.len(), 3, "{asked:?}");
    let (first, second) = (asked[2].find("waits"), asked[2].find("waits too"));
    assert!(first.is_some() && first < second, "{asked:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_messages_stay_when_going_back_fails() {
    let folder = tempfile::tempdir().unwrap();
    let (chat, script) = fake_chat(folder.path(), "claude").await;
    chat.ask("m1", "one", 20).await;
    chat.hang("m2", None).await;
    chat.queue("m3", "waits", None).await;
    chat.queue("m4", "waits too", None).await;
    script.ignores_stops.store(true, Ordering::SeqCst);
    assert_eq!(chat.go_back("hang here").await.unwrap_err(), text("error.backend.chatRewindBusy"));
    let snapshot = chat.snapshot().await;
    for words in ["waits", "waits too"] {
        let message = snapshot["messages"].as_array().unwrap().iter().find(|message| message["text"] == words).cloned();
        assert_eq!(message.unwrap()["delivery"]["status"], "queued", "{words}");
    }
    let turn = json!({ "id": "turn-2", "status": "interrupted" });
    script.note("turn/completed", json!({ "threadId": "session-1", "turn": turn }));
    let snapshot = chat.until("both waiting messages", 30, |snapshot| rests(snapshot) && answers(snapshot).len() == 2).await;
    assert_eq!(answers(&snapshot), ["answer of turn-1", "answer of turn-3"]);
    asks_both_waiting_messages(&script);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_that_arrives_while_the_agent_stops_stays_and_does_not_stop_the_step_back() {
    let folder = tempfile::tempdir().unwrap();
    let (chat, script) = fake_chat(folder.path(), "claude").await;
    chat.ask("m1", "one", 20).await;
    chat.hang("m2", Some("guest")).await;
    chat.queue("m3", "waits", Some("guest")).await;
    script.ignores_stops.store(true, Ordering::SeqCst);
    let input = RewindInput { agent_id: chat.agent.clone(), message_id: chat.id_of("hang here").await };
    let access = Access { member_id: Some("guest"), delete_any: false };
    let host = Arc::clone(&chat.host);
    let going_back = tokio::spawn(async move { host.run(move |host| async move { rewind::rewind(&host, &input, access).await }).await.unwrap() });
    let deadline = Instant::now() + Duration::from_secs(20);
    while !lock(&script.requests).iter().any(|(method, _)| method == "turn/interrupt") {
        if going_back.is_finished() {
            panic!("the turn is not stopped: {:?}", going_back.await.unwrap().map_err(|error| error.message));
        }
        assert!(Instant::now() < deadline, "the turn is not stopped");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    chat.send_as("m4", "from the phone of the owner", Some("owner")).await;
    let turn = json!({ "id": "turn-2", "status": "interrupted" });
    script.note("turn/completed", json!({ "threadId": "session-1", "turn": turn }));
    going_back.await.unwrap().map_err(|error| error.message).unwrap();
    let snapshot = chat.until("the new message", 30, |snapshot| rests(snapshot) && answers(snapshot).len() == 2).await;
    assert_eq!(answers(&snapshot), ["answer of turn-1", "answer of turn-3"]);
    assert_eq!(chat.texts().await, ["one", "answer of turn-1", "from the phone of the owner", "answer of turn-3"]);
    assert_eq!(script.asked().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undo_gives_the_waiting_messages_back_once() {
    let folder = tempfile::tempdir().unwrap();
    let (chat, script) = fake_chat(folder.path(), "claude").await;
    chat.ask("m1", "one", 20).await;
    chat.hang("m2", None).await;
    chat.queue("m3", "waits", None).await;
    chat.queue("m4", "waits too", None).await;
    let done = chat.go_back("hang here").await.unwrap();
    assert_eq!(chat.texts().await, ["one", "answer of turn-1"]);
    assert_eq!(script.asked().len(), 2);
    assert_eq!(script.named("turn/interrupt").len(), 1);

    chat.undo(done["rewindId"].as_str().unwrap()).await.unwrap();
    chat.until("both waiting messages", 30, |snapshot| rests(snapshot) && answers(snapshot).len() == 2).await;
    asks_both_waiting_messages(&script);
    assert!(chat.undo(done["rewindId"].as_str().unwrap()).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn going_back_holds_after_a_restart_of_the_app() {
    let folder = tempfile::tempdir().unwrap();
    let (chat, _script) = fake_chat(folder.path(), "claude").await;
    three(&chat).await;
    chat.go_back("three").await.unwrap();
    let Chat { host, agent } = chat;
    host.run(|host| async move { codebot_agent_host::startup::stop(&host).await }).await.unwrap();
    drop(host);

    let script = Arc::new(Script::default());
    script.threads.store(10, Ordering::SeqCst);
    script.turns.store(10, Ordering::SeqCst);
    let host = host_in(folder.path(), cli("/fake/bin/cli", "9.9.9"));
    host.providers().set_client_factory(Arc::new(Factory(Arc::clone(&script))));
    start(&host).await;
    let chat = Chat { host, agent };
    assert_eq!(chat.texts().await, ["one", "answer of turn-1", "two", "answer of turn-2"]);
    assert_ne!(chat.state(None).await["undo"], Value::Null);
    chat.ask("m4", "four", 20).await;
    assert_eq!(script.chats().last().unwrap()["forkFrom"]["threadId"], "session-1");
    assert_eq!(chat.state(None).await["undo"], Value::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_goes_back_with_its_own_fork() {
    let folder = tempfile::tempdir().unwrap();
    let (chat, script) = fake_chat(folder.path(), "codex").await;
    three(&chat).await;
    chat.go_back("three").await.unwrap();
    chat.ask("m4", "four", 20).await;
    assert_eq!(chat.texts().await, ["one", "answer of turn-1", "two", "answer of turn-2", "four", "answer of turn-4"]);
    let forks = script.named("thread/fork");
    assert_eq!(forks.len(), 1, "{:?}", lock(&script.requests));
    assert_eq!((&forks[0]["threadId"], &forks[0]["lastTurnId"]), (&json!("session-1"), &json!("turn-2")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_goes_back_only_past_their_own_messages() {
    let folder = tempfile::tempdir().unwrap();
    let (chat, _script) = fake_chat(folder.path(), "claude").await;
    chat.ask("m1", "one", 20).await;
    let input = RewindInput { agent_id: chat.agent.clone(), message_id: chat.id_of("one").await };
    let refused = chat
        .host
        .run(move |host| async move { rewind::rewind(&host, &input, Access { member_id: Some("guest"), delete_any: false }).await })
        .await
        .unwrap();
    assert_eq!(refused.unwrap_err().message, text("error.backend.chatRewindForbidden"));
    assert_eq!(chat.texts().await.len(), 2);
}

struct RealEnvironment;

impl ProviderContext for RealEnvironment {
    fn agent_environment(&self) -> Vec<(String, String)> {
        std::env::vars().filter(|(name, _)| !name.starts_with("CLAUDECODE") && !name.starts_with("CLAUDE_CODE")).collect()
    }
}

const ASK: &str = "Which code words did I tell you in this chat? Answer only with the words.";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "talks to the real Claude CLI of CODEBOT_REAL_CLAUDE"]
async fn the_real_claude_forgets_what_came_after() {
    let folder = tempfile::tempdir().unwrap();
    let path = std::env::var("CODEBOT_REAL_CLAUDE").expect("CODEBOT_REAL_CLAUDE is the path of the Claude CLI");
    let host = host_in(folder.path(), cli(&path, "2.1.358"));
    host.providers().set_context(Arc::new(RealEnvironment));
    host.providers().set_client_factory(Arc::new(DriverFactory::default()));
    let chat = chat(host, "claude", "claude-haiku-5-5").await;
    for (id, word) in [("r1", "APPLE"), ("r2", "BANANA"), ("r3", "CHERRY")] {
        chat.ask(id, &format!("The code word is {word}. Answer only OK."), 240).await;
    }
    let done = chat.go_back("The code word is BANANA. Answer only OK.").await.unwrap();
    let after = chat.ask("r4", ASK, 240).await;
    println!("after going back: {after}");
    assert!(after.contains("APPLE") && !after.contains("BANANA") && !after.contains("CHERRY"), "{after}");
    assert!(chat.undo(done["rewindId"].as_str().unwrap()).await.is_err());

    let job = "Start this shell command in the background with run_in_background: sleep 25 && echo SHELL-77. Then answer only STARTED. The code word is DATE.";
    chat.ask("r5", job, 240).await;
    let state = chat.state(Some(chat.id_of(job).await)).await;
    println!("the offer with a helper: {state}");
    assert_eq!(state["offer"]["stoppingHelpers"], 0);
    chat.go_back(job).await.unwrap();
    let after = chat.ask("r6", ASK, 240).await;
    println!("after going back with a helper: {after}");
    assert!(after.contains("APPLE") && !after.contains("DATE"), "{after}");
    let snapshot = chat.until("the result of the helper", 120, |snapshot| answers(snapshot).iter().any(|answer| answer.contains("SHELL-77"))).await;
    println!("the chat at the end: {:#?}", answers(&snapshot));
    let told = chat.ask("r7", "What was the output of the earlier background helper? Answer only with it.", 240).await;
    println!("the agent knows the result: {told}");
    assert!(told.contains("SHELL-77"), "{told}");
    chat.host.run(|host| async move { codebot_agent_host::startup::stop(&host).await }).await.unwrap();
}
