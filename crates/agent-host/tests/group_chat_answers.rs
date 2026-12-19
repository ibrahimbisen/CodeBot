use async_trait::async_trait;
use codebot_agent_host::channels::apply::{apply, command as command_of};
use codebot_agent_host::channels::people::{event_people, may_read_thread, set_people};
use codebot_agent_host::channels::recover::recover;
use codebot_agent_host::channels::service::page_as;
use codebot_agent_host::channels::store::store;
use codebot_agent_host::channels::writes::ChannelChange;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::lifecycle::create;
use codebot_agent_host::ports::Answer;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::runtime::{CliLookup, provider_for_agent};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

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

struct FakeCodex {
    provider: String,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
    turns: Arc<AtomicU64>,
    threads: Arc<AtomicU64>,
    prompts: Arc<Mutex<Vec<String>>>,
    sessions: Arc<Mutex<Vec<String>>>,
    released: Arc<AtomicBool>,
}

impl FakeCodex {
    fn run_turn(&self, thread: Value, turn: String, prompt: String) {
        let sender = self.sender.clone();
        let released = Arc::clone(&self.released);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let note = |method: &str, params: Value| {
                let _ = sender.send(RuntimeEvent::Notification { method: method.into(), params });
            };
            let item = |kind: &str, text: &str, name: &str| {
                let id = format!("msg_{turn}_{name}");
                note("item/started", json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": id, "text": "", "phase": kind } }));
                note("item/agentMessage/delta", json!({ "threadId": thread, "turnId": turn, "itemId": id, "delta": text }));
                note("item/completed", json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": id, "text": text, "phase": kind } }));
            };
            note("turn/started", json!({ "threadId": thread, "turn": { "id": turn } }));
            if prompt.contains("please wait") {
                item("commentary", "SECRET progress", "note");
                let deadline = Instant::now() + Duration::from_secs(30);
                while !released.load(Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                item("final_answer", "SECRET answer", "answer");
                note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }));
                return;
            }
            if prompt.contains("please break") {
                note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "failed", "error": { "message": "The model broke." } } }));
                return;
            }
            if prompt.contains("Select the channel members who respond") {
                item("final_answer", "{\"agentIds\":[\"m1\",\"m2\",\"m3\"]}", "answer");
            } else if !prompt.contains("please be silent") {
                let plain = prompt.replace('\\', "");
                let agent = plain.split("\"agentId\":\"").last().and_then(|rest| rest.split('"').next()).unwrap_or("nobody").to_string();
                item("commentary", "I look at the question.", "note");
                item("final_answer", &format!("Hello from {agent}"), "answer");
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
                let prompt = params["input"].to_string();
                lock(&self.prompts).push(prompt.clone());
                lock(&self.sessions).push(params["threadId"].to_string());
                self.run_turn(params["threadId"].clone(), turn.clone(), prompt);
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
    turns: Arc<AtomicU64>,
    threads: Arc<AtomicU64>,
    prompts: Arc<Mutex<Vec<String>>>,
    sessions: Arc<Mutex<Vec<String>>>,
    released: Arc<AtomicBool>,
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
            turns: Arc::clone(&self.turns),
            threads: Arc::clone(&self.threads),
            prompts: Arc::clone(&self.prompts),
            sessions: Arc::clone(&self.sessions),
            released: Arc::clone(&self.released),
        }))
    }
}

fn open(folder: &Path) -> (Arc<AgentHost>, Arc<FakeFactory>) {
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

fn person(id: &str) -> Value {
    json!({ "kind": "member", "id": id, "name": id.to_uppercase() })
}

struct World {
    host: Arc<AgentHost>,
    factory: Arc<FakeFactory>,
    agents: Vec<(String, String)>,
    _folder: tempfile::TempDir,
}

impl World {
    async fn open() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let (host, factory) = open(folder.path());
        host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().unwrap();
        let mut agents = Vec::new();
        for name in ["Ada", "Bob", "Cleo"] {
            let input = json!({ "name": name, "title": "", "description": "", "avatarSeed": "seed-1", "avatarHue": null });
            let agent = host.run(move |host| async move { create::create_agent_profile(&host, input.as_object().unwrap()).await }).await.unwrap().unwrap();
            agents.push((agent["id"].as_str().unwrap().to_string(), name.to_string()));
        }
        let members: Vec<Value> = agents.iter().map(|(id, _)| json!({ "agentId": id })).collect();
        let draft = json!({
            "name": "gang", "title": "", "instructions": "", "members": members, "leadAgentId": agents[0].0, "talk": "people", "isolated": true,
            "people": [{ "memberId": "pat", "since": "start" }, { "memberId": "sam", "since": "start" }]
        });
        apply(&host, json!({ "type": "save", "operationId": "s", "channelId": "c1", "draft": draft }), person("pat"), vec![]).await.unwrap();
        Self { host, factory, agents, _folder: folder }
    }

    async fn send(&self, who: &str, operation: &str, text: &str, ask: bool, to: Option<&str>) {
        let mut command = json!({ "type": "send", "operationId": operation, "channelId": "c1", "text": text, "recipientAgentId": to, "replyToMessageId": null, "attachmentDraftIds": [] });
        if ask {
            command["askAgents"] = json!(true);
        }
        apply(&self.host, command, person(who), vec![]).await.unwrap();
    }

    async fn page(&self) -> Value {
        self.page_of("sam").await
    }

    async fn page_of(&self, who: &'static str) -> Value {
        self.host.run(move |host| async move { page_as(&host, "c1", None, Some(who)).unwrap() }).await.unwrap()
    }

    async fn join(&self, who: &'static str, earlier: bool) {
        self.host
            .run(move |host| async move {
                let channel = store(&host).channel("c1").unwrap();
                let mut people = channel["people"].as_array().unwrap().clone();
                people.push(if earlier { json!({ "memberId": who, "since": "start" }) } else { json!({ "memberId": who }) });
                set_people(&host, person("pat"), "c1", channel["revision"].as_i64().unwrap(), Value::Array(people), None).await.unwrap();
            })
            .await
            .unwrap();
    }

    async fn reads_thread(&self, who: &'static str) -> bool {
        let agent = self.agents[0].0.clone();
        self.host
            .run(move |host| async move {
                let thread = store(&host).context("c1", &agent).unwrap().thread_id;
                let event = json!({ "type": "conversation-delta", "threadId": thread });
                let told = event_people(&host, &event).unwrap().iter().any(|id| id == who);
                assert_eq!(told, may_read_thread(&host, &thread, who).unwrap());
                told
            })
            .await
            .unwrap()
    }

    async fn started(&self, turns: usize) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while lock(&self.factory.prompts).len() < turns {
            assert!(Instant::now() < deadline, "turn {turns} did not start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    async fn remember(&self, text: &'static str) {
        self.host
            .run(move |host| async move {
                let assignments = store(&host).assignments("c1").unwrap();
                let turn = assignments.last().unwrap()["turnId"].as_str().unwrap().to_string();
                host.with_db(|db| codebot_db::channel_memory::ChannelMemoryStore::new(db).save_from_tool("c1", text, &turn, &format!("remember-{text}")).unwrap()).unwrap();
            })
            .await
            .unwrap();
    }

    fn release(&self) {
        self.factory.released.store(true, Ordering::SeqCst);
    }

    async fn settled(&self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let page = self.page().await;
            let tasks = page["tasks"].as_array().unwrap();
            if !tasks.is_empty() && tasks.iter().all(|task| matches!(task["state"].as_str(), Some("completed" | "failed" | "paused" | "cancelled"))) {
                return page;
            }
            assert!(Instant::now() < deadline, "the tasks did not end: {page}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn answers(page: &Value) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["message"]["author"] == "assistant" && entry["message"]["itemType"] != "commentary")
        .map(|entry| (entry["author"]["name"].as_str().unwrap().to_string(), entry["message"]["text"].as_str().unwrap().to_string()))
        .collect();
    found.sort();
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_asked_agent_answers_in_the_group_chat() {
    let world = World::open().await;
    let hello = |index: usize| (world.agents[index].1.clone(), format!("Hello from {}", world.agents[index].0));
    world.send("sam", "m0", "Introduce yourselves agents", false, None).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(world.page().await["tasks"].as_array().unwrap().is_empty(), "a line between people starts no agent");

    world.send("sam", "m1", "Introduce yourselves", true, None).await;
    let page = world.settled().await;
    assert_eq!(answers(&page), [hello(0), hello(1), hello(2)], "{page}");

    world.send("pat", "m2", "@Bob and you?", false, None).await;
    let page = world.settled().await;
    assert_eq!(answers(&page), [hello(0), hello(1), hello(1), hello(2)], "{page}");
    assert!(page["tasks"].as_array().unwrap().iter().all(|task| task["state"] == "completed"), "{page}");

    world.send("pat", "m3", "@everyone one more", false, None).await;
    let page = world.settled().await;
    assert_eq!(answers(&page).len(), 7, "{page}");

    let prompts: Vec<String> = lock(&world.factory.prompts).iter().filter(|prompt| !prompt.contains("Select the channel members")).cloned().collect();
    assert_eq!(prompts.len(), 7);
    for prompt in &prompts {
        assert!(prompt.contains("shared CodeBot channel chat") && prompt.contains("This is a group chat"), "{prompt}");
        assert!(prompt.contains("Introduce yourselves agents"), "the earlier lines of the chat: {prompt}");
    }
    assert!(prompts[0].contains("SAM made this request."));
    assert!(prompts[3].contains("PAT made this request.") && prompts[3].contains("Hello from "), "the answers so far: {}", prompts[3]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_does_not_answer_is_a_failed_task_with_its_reason() {
    let world = World::open().await;
    let ada = world.agents[0].0.clone();
    world.send("sam", "m1", "please be silent", false, Some(&ada)).await;
    let page = world.settled().await;
    assert_eq!(page["tasks"][0]["state"], "failed", "{page}");
    assert!(page["tasks"][0]["error"].as_str().is_some_and(|error| error.contains("no answer")), "{page}");

    world.send("sam", "m2", "please break", false, Some(&ada)).await;
    let page = world.settled().await;
    let last = page["tasks"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["state"], "failed", "{page}");
    assert!(last["error"].as_str().is_some_and(|error| !error.is_empty()), "{last}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_request_does_not_start_by_itself_after_a_restart() {
    let world = World::open().await;
    let ada = world.agents[0].0.clone();
    let page = world
        .host
        .run(move |host| async move {
            let channels = store(&host);
            let mut tasks = Vec::new();
            let mut messages = Vec::new();
            let old = "2026-01-01T00:00:00.000Z";
            let fresh = page_as(&host, "c1", None, Some("pat")).unwrap()["channel"]["createdAt"].as_str().unwrap().to_string();
            for (id, created, state) in [("old", old, "queued"), ("lost", &fresh, "running")] {
                let mut message = codebot_agent_host::channels::commands::message(&host, "c1", Some(id), person("sam"), "hello", Some(format!("m-{id}")), None);
                message["message"]["createdAt"] = json!(created);
                messages.push(message);
                tasks.push(json!({
                    "id": id, "channelId": "c1", "parentTaskId": null, "rootTaskId": id, "ownerAgentId": ada, "requestMessageId": format!("m-{id}"),
                    "instruction": "hello", "attachmentDraftIds": [], "expectedResult": "x", "sourceMessageIds": [format!("m-{id}")], "dependencies": [],
                    "resources": [], "state": state, "revision": 0, "assignmentCount": 0, "error": null
                }));
            }
            let assignment = json!({
                "id": "as1", "channelId": "c1", "taskId": "lost", "agentId": ada, "taskRevision": 0, "requestMessageId": "m-lost", "resources": [],
                "pendingRevision": null, "pendingOutcome": null, "awaitedTaskIds": [], "throughSequence": 0, "summaryVersion": 0,
                "deliveryId": null, "turnId": "turn-x", "state": "running"
            });
            channels.update(&channels.channel("c1").unwrap(), ChannelChange { messages, tasks, assignments: vec![assignment], ..ChannelChange::default() }, None).unwrap();
            recover(&host).unwrap();
            page_as(&host, "c1", None, Some("sam")).unwrap()
        })
        .await
        .unwrap();
    let task = |id: &str| page["tasks"].as_array().unwrap().iter().find(|task| task["id"] == id).cloned().unwrap();
    assert_eq!((&task("old")["state"], &task("lost")["state"]), (&json!("paused"), &json!("paused")), "{page}");
    assert!(task("old")["error"].as_str().unwrap().starts_with("The app closed before the agent started."));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(lock(&world.factory.prompts).is_empty());
}

fn texts(page: &Value) -> Vec<String> {
    page["messages"].as_array().unwrap().iter().map(|entry| entry["message"]["text"].as_str().unwrap().to_string()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn people_who_join_during_a_run_come_in_at_once_and_read_nothing_from_before() {
    let world = World::open().await;
    let ada = world.agents[0].0.clone();
    world.send("sam", "m1", "the old plan", false, None).await;
    world.send("sam", "m2", "please wait", false, Some(&ada)).await;
    world.started(1).await;
    world.join("dana", false).await;
    world.send("sam", "m3", "welcome", false, None).await;
    world.join("eve", false).await;

    assert_eq!(world.page().await["tasks"][0]["state"], "running", "the agent goes on");
    let (dana, eve) = (world.page_of("dana").await, world.page_of("eve").await);
    assert_eq!((texts(&dana), texts(&eve)), (vec!["welcome".to_string()], vec![]));
    for page in [&dana, &eve] {
        assert_eq!((&page["tasks"], &page["agentStates"][0]["state"], &page["agentStates"][0]["earlier"]), (&json!([]), &json!("working"), &json!(true)), "{page}");
        assert!(!page.to_string().contains("SECRET") && !page.to_string().contains("please wait"), "{page}");
    }
    assert!(world.page().await["agentStates"].as_array().unwrap().iter().all(|state| state["state"] == "working"));
    assert!(world.reads_thread("sam").await && !world.reads_thread("dana").await && !world.reads_thread("eve").await);

    world.send("dana", "m4", "continue, what did they say before?", false, Some(&ada)).await;
    let task = world.page().await["tasks"][0]["id"].clone();
    let stop = json!({ "type": "stop", "operationId": "x", "channelId": "c1", "taskId": task, "recipientAgentId": null });
    assert!(apply(&world.host, stop, person("dana"), vec![]).await.is_err(), "the earlier work is not theirs");
    assert_eq!(lock(&world.factory.prompts).len(), 1, "the new question waits");
    world.release();
    let page = world.settled().await;
    assert!(texts(&page).contains(&"SECRET answer".to_string()), "the people from before get their answer: {page}");
    let hello = format!("Hello from {ada}");
    let asked = "continue, what did they say before?".to_string();
    let (dana, eve) = (world.page_of("dana").await, world.page_of("eve").await);
    assert_eq!(texts(&dana).into_iter().filter(|text| text != "I look at the question.").collect::<Vec<_>>(), ["welcome".to_string(), asked.clone(), hello.clone()]);
    assert_eq!(texts(&eve).into_iter().filter(|text| text != "I look at the question.").collect::<Vec<_>>(), [asked, hello.clone()]);
    assert!(dana.get("agentStates").is_none() && dana["tasks"].as_array().unwrap().len() == 1, "{dana}");
    let (prompts, sessions) = (lock(&world.factory.prompts).clone(), lock(&world.factory.sessions).clone());
    assert!(!prompts[1].contains("SECRET") && !prompts[1].contains("please wait") && !prompts[1].contains("the old plan") && !prompts[1].contains("welcome"), "{}", prompts[1]);
    assert_ne!(sessions[0], sessions[1], "the new question runs in a new session");
    assert!(world.reads_thread("dana").await && world.reads_thread("eve").await);
    let last = world.host.run(|host| async move { store(&host).list("eve", false).unwrap() }).await.unwrap();
    assert_eq!((&last[0]["lastMessage"]["text"], &last[0]["unreadCount"]), (&json!(hello), &json!(2)), "{last:?}");

    world.send("sam", "m5", "one more", false, Some(&ada)).await;
    world.settled().await;
    assert_eq!(lock(&world.factory.sessions)[2], sessions[1], "the next question keeps the session");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_who_joins_with_the_earlier_messages_follows_the_run() {
    let world = World::open().await;
    let ada = world.agents[0].0.clone();
    world.send("sam", "m1", "please wait", false, Some(&ada)).await;
    world.started(1).await;
    world.join("dana", true).await;
    assert!(world.reads_thread("dana").await);
    assert_eq!(world.page_of("dana").await["agentStates"][0]["state"], "working");
    world.release();
    world.settled().await;
    assert!(texts(&world.page_of("dana").await).contains(&"SECRET answer".to_string()));
    world.send("dana", "m2", "and now?", false, Some(&ada)).await;
    world.settled().await;
    let sessions = lock(&world.factory.sessions).clone();
    assert_eq!(sessions[0], sessions[1], "the agent keeps its memory");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_about_an_earlier_answer_is_answered_for_all_without_the_earlier_text() {
    let world = World::open().await;
    let ada = world.agents[0].0.clone();
    world.send("sam", "m1", "please wait", false, Some(&ada)).await;
    world.started(1).await;
    world.join("dana", false).await;
    world.release();
    let page = world.settled().await;
    let answer = page["messages"].as_array().unwrap().iter().find(|entry| entry["message"]["text"] == "SECRET answer").unwrap()["id"].clone();
    let reply = |operation: &str| json!({ "type": "send", "operationId": operation, "channelId": "c1", "text": "tell me more", "recipientAgentId": ada, "replyToMessageId": answer, "attachmentDraftIds": [] });
    assert!(apply(&world.host, reply("d"), person("dana"), vec![]).await.is_err(), "dana cannot quote what she cannot read");
    apply(&world.host, reply("s"), person("sam"), vec![]).await.unwrap();
    world.settled().await;
    let dana = world.page_of("dana").await;
    assert!(texts(&dana).contains(&format!("Hello from {ada}")) && !dana.to_string().contains("SECRET"), "{dana}");
    assert!(!lock(&world.factory.prompts)[1].contains("SECRET"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_ignores_stop_keeps_nobody_out_and_gives_nothing_away() {
    let world = World::open().await;
    let ada = world.agents[0].0.clone();
    world.send("sam", "m1", "please wait", false, Some(&ada)).await;
    world.started(1).await;
    let task = world.page().await["tasks"][0]["id"].clone();
    let host = Arc::clone(&world.host);
    let stop = tokio::spawn(async move {
        let command = json!({ "type": "stop", "operationId": "x", "channelId": "c1", "taskId": task, "recipientAgentId": null });
        host.run(|host| async move { command_of(&host, command, person("sam")).await }).await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::timeout(Duration::from_secs(20), world.join("dana", false)).await.expect("dana comes in");
    world.send("dana", "m2", "hello there", false, Some(&ada)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    world.release();
    let _ = tokio::time::timeout(Duration::from_secs(20), stop).await.expect("the stop ends");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let dana = world.page_of("dana").await;
        assert!(!dana.to_string().contains("SECRET"), "{dana}");
        if texts(&dana).contains(&format!("Hello from {ada}")) {
            break;
        }
        assert!(Instant::now() < deadline, "no answer: {dana}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let prompts = lock(&world.factory.prompts).clone();
    assert!(!prompts[1].contains("SECRET") && !prompts[1].contains("please wait"), "{}", prompts[1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_answers_again_after_somebody_joined_a_quiet_chat() {
    let world = World::open().await;
    let ada = world.agents[0].0.clone();
    world.send("sam", "m1", "the old plan", false, Some(&ada)).await;
    world.settled().await;
    world.remember("SECRET fact").await;
    world.host.run(|host| async move { codebot_agent_host::transfer_parts::create_channel_memory(&host, &json!({ "channelId": "c1", "text": "The house rule" })).unwrap() }).await.unwrap();
    world.join("dana", false).await;
    world.send("dana", "m2", "hello there", false, Some(&ada)).await;
    world.settled().await;
    assert!(texts(&world.page_of("dana").await).contains(&format!("Hello from {ada}")));
    let (prompts, sessions) = (lock(&world.factory.prompts).clone(), lock(&world.factory.sessions).clone());
    assert!(!prompts[1].contains("the old plan"));
    assert_ne!(sessions[0], sessions[1]);
    assert!(!prompts[1].contains("SECRET") && prompts[1].contains("The house rule"), "{}", prompts[1]);
    world.remember("The new fact").await;
    world.send("dana", "m3", "and now?", false, Some(&ada)).await;
    world.settled().await;
    let last = lock(&world.factory.prompts)[2].clone();
    assert!(last.contains("The new fact") && last.contains("hello there") && !last.contains("SECRET"), "{last}");
}
