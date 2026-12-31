//! A due routine run goes through the real agent host on a fake Codex (REV-BD): the core scheduler's `enqueue` event
//! (`AgentService::enqueue_routine_run`) puts the run in the mailbox, the drain runs the turn, and the run row follows
//! its delivery to `succeeded` (`reconcileDelivery`). The fake Codex is the one of `send_turn.rs`; nothing reaches a
//! provider, and the host's folders are in a temp folder.
use async_trait::async_trait;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::ports::Answer;
use codebot_agent_host::providers::runtime::{CliLookup, provider_for_agent};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::member_rules::MemberRules;
use codebot_agent_host::delivery::SendMessageInput;
use codebot_agent_host::reply_notifications::{Ports, Preference, install};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::{AppServices, RemoteServers, ServiceError};
use codebot_db::endpoints::MainDb;
use codebot_db::routines::RoutineStore;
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
}

impl FakeCodex {
    /// The notifications of a turn, after its `turn/start` answer (a separate thread, as a process writes them later).
    /// A message with "hang" starts a turn that runs until `turn/interrupt`.
    fn run_turn(&self, thread: Value, turn: String, hang: bool) {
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
                let hang = params.to_string().contains("please hang");
                self.run_turn(params["threadId"].clone(), turn.clone(), hang);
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
    /// The event senders of the clients, so that a test can send a notification as the CLI.
    senders: Mutex<Vec<mpsc::UnboundedSender<RuntimeEvent>>>,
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
        lock(&self.senders).push(sender.clone());
        Ok(Arc::new(FakeCodex {
            provider: provider.to_string(),
            sender,
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
            turns: AtomicU64::new(0),
            threads: AtomicU64::new(0),
            requests: Arc::clone(&self.requests),
            started: Arc::default(),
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
    let gates: [(&'static str, &str, Value); 12] = [
        ("drain", "duplication.mayDrain", json!(true)),
        ("drain", "profileSave.mayDrain", json!(true)),
        ("drain", "routines.mayDrain", json!(true)),
        ("drain", "routines.linkedRunForDelivery", Value::Null),
        ("drain", "memory.mayDrain", json!(true)),
        ("drain", "memory.held", Value::Null),
        ("drain", "memory.turnLimit", Value::Null),
        ("drain", "memory.reserveTurn", Value::Null),
        ("drain", "memory.releaseTurn", Value::Null),
        ("drain", "channels.prepare", Value::Null),
        ("drain", "channels.accepted", Value::Null),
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


fn routine_json(owner: &str) -> Value {
    let schedule = json!({ "kind": "daily", "time": "09:00" });
    json!({
        "ownerId": owner, "routineId": "r1", "triggerId": "t1", "now": "2026-12-01T00:00:00.000Z",
        "name": "Daily check", "instruction": "Check for a new version", "active": true, "timezone": "America/Chicago",
        "schedule": schedule, "limitPolicy": "wait", "missedPolicy": "run-once", "runIn": "chat",
        "payload": { "name": "Daily check", "instruction": "Check for a new version", "active": true, "timezone": "America/Chicago", "schedule": schedule, "ownerId": owner }
    })
}

fn run_row(host: &Arc<AgentHost>, run_id: &str) -> Value {
    host.with_db(|db| RoutineStore::new(db, "agent").unwrap().run_by_id(run_id).unwrap().unwrap_or(Value::Null)).expect("the database")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_due_routine_run_reaches_the_agent_and_ends_succeeded() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let agent = agents
        .create_project_agent(json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" }))
        .await
        .expect("an agent");
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");

    // The scheduler made the run (`create_run`) and sends the thin event.
    let run_id = host
        .with_db(|db| {
            let store = RoutineStore::new(db, "agent").unwrap();
            store.create(&routine_json(&agent_id)).unwrap();
            let routine = store.get(&agent_id, "r1").unwrap().unwrap();
            let run = store
                .create_run(&routine, Some("t1"), "scheduled", "2026-12-11T15:00:00.000Z", "run-1", "", "2026-12-11T15:00:01.000Z")
                .unwrap();
            run["id"].as_str().unwrap().to_owned()
        })
        .expect("the database");
    let event = json!({ "id": run_id, "agentId": agent_id, "routineId": "r1", "deliveryId": null, "status": "queued" });
    agents.enqueue_routine_run(event.clone()).await.expect("the run is queued");
    let queued = run_row(&host, &run_id);
    assert!(queued["handleId"].is_string(), "the run has its delivery: {queued}");

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let run = run_row(&host, &run_id);
        if run["status"] == "succeeded" {
            break;
        }
        assert!(Instant::now() < deadline, "the run did not end: {run}\nrequests: {:?}", lock(&factory.requests));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(lock(&factory.requests).iter().any(|method| method == "turn/start"), "the fake Codex ran a turn");
    let conversation = agents.read_conversation(&agent_id).await.expect("the conversation");
    let texts: Vec<String> = conversation["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| format!("{}/{}", message["author"].as_str().unwrap_or(""), message["text"].as_str().unwrap_or("")))
        .collect();
    assert!(texts.iter().any(|text| text.ends_with("/Check for a new version")), "the instruction is in the chat: {texts:?}");
    assert!(texts.iter().any(|text| text.ends_with("/hello")), "the answer is in the chat: {texts:?}");
    let items: Vec<String> =
        conversation["messages"].as_array().unwrap().iter().filter_map(|message| message["itemType"].as_str().map(str::to_owned)).collect();
    assert!(items.iter().any(|item| item.contains("run-succeeded") || item.contains("succeeded")), "the run event item: {items:?}");

    // A second event for the same run puts nothing new in the mailbox (the idempotency key), and no second turn runs.
    let _ = agents.enqueue_routine_run(event).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let turns = lock(&factory.requests).iter().filter(|method| *method == "turn/start").count();
    assert_eq!(turns, 1, "one turn for one run");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_starts_also_when_the_chat_could_not_show_it_at_once() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let agent = agents
        .create_project_agent(json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" }))
        .await
        .expect("an agent");
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");
    host.with_db(|db| {
        let store = RoutineStore::new(db, "agent").unwrap();
        store.create(&routine_json(&agent_id)).unwrap();
        let routine = store.get(&agent_id, "r1").unwrap().unwrap();
        for (id, at) in [("run-0", "2026-12-10T15:00:00.000Z"), ("run-1", "2026-12-11T15:00:00.000Z")] {
            store.create_run(&routine, Some("t1"), "scheduled", at, id, "", at).unwrap();
        }
    })
    .expect("the database");
    let run = async |id: &str| {
        let event = json!({ "id": id, "agentId": agent_id, "routineId": "r1", "deliveryId": null, "status": "queued" });
        agents.enqueue_routine_run(event).await.expect("the run is queued");
        let deadline = Instant::now() + Duration::from_secs(30);
        while run_row(&host, id)["status"] != "succeeded" {
            assert!(Instant::now() < deadline, "the run did not end: {}", run_row(&host, id));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    run("run-0").await;
    host.with_db(|db| {
        let refuse = "CREATE TRIGGER no_chat BEFORE INSERT ON orchestration_events
            WHEN NEW.event_type = 'routine.run-queued' AND NEW.aggregate_type != 'routine-run' BEGIN SELECT RAISE(ABORT, 'disk full'); END";
        db.connection().execute_batch(refuse).unwrap();
    })
    .expect("the database");
    run("run-1").await;
}

/// The routine screen of an agent: add, list, pause, run now, history, delete (what the app's calls reach).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_routine_screen_can_add_list_pause_run_and_delete_a_routine() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let agent = agents
        .create_project_agent(json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" }))
        .await
        .expect("an agent");
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");

    let input = json!({
        "agentId": agent_id, "name": "Cloud Sync: daily new-version check", "instruction": "Check for a new version",
        "active": true, "timezone": "America/Chicago", "schedule": { "kind": "daily", "time": "09:00" }
    });
    let created = agents.create_routine(input.clone(), Value::Null).await.expect("the routine is added");
    let routine_id = created["id"].as_str().expect("an id").to_owned();
    assert_eq!(created["agentId"], json!(agent_id));
    assert_eq!(created["missedPolicy"], "skip", "a daily routine skips what it missed, as in Electron");
    assert!(created["trigger"]["nextRunAt"].is_string());
    // Same checks as Electron: a blank name, a bad time zone, a past one-time date.
    let mut blank = input.clone();
    blank["name"] = json!("  ");
    assert_eq!(agents.create_routine(blank, Value::Null).await.unwrap_err().message, "A routine name is required.");
    let mut zone = input.clone();
    zone["timezone"] = json!("Mars/Base");
    assert!(agents.create_routine(zone, Value::Null).await.is_err());
    let mut past = input.clone();
    past["schedule"] = json!({ "kind": "once", "date": "2020-01-01", "time": "09:00" });
    assert!(agents.create_routine(past, Value::Null).await.unwrap_err().message.contains("in the past"));

    let listed = agents.list_routines(&agent_id).await.expect("the list");
    assert_eq!(listed.len(), 1);
    // The chat has the event item of the new routine.
    let conversation = agents.read_conversation(&agent_id).await.expect("the conversation");
    assert!(
        conversation["messages"].as_array().unwrap().iter().any(|message| message["itemType"].as_str().is_some_and(|item| item.contains("created"))),
        "the chat shows the new routine"
    );

    let paused = agents.update_routine(json!({ "agentId": agent_id, "routineId": routine_id, "active": false }), Value::Null).await.expect("paused");
    assert_eq!(paused["active"], false);
    let resumed = agents
        .update_routine(json!({ "agentId": agent_id, "routineId": routine_id, "active": true, "name": "Daily check" }), Value::Null)
        .await
        .expect("resumed");
    assert_eq!((resumed["active"].clone(), resumed["name"].clone()), (json!(true), json!("Daily check")));

    // "Run now": the run goes to the agent and ends.
    let run = agents.test_routine(json!({ "agentId": agent_id, "routineId": routine_id })).await.expect("run now");
    let run_id = run["id"].as_str().expect("a run id").to_owned();
    assert_eq!(run["agentId"], json!(agent_id));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let row = run_row(&host, &run_id);
        if row["status"] == "succeeded" {
            break;
        }
        assert!(Instant::now() < deadline, "the run did not end: {row}\nrequests: {:?}", lock(&factory.requests));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let history = agents.list_routine_runs(json!({ "agentId": agent_id, "routineId": routine_id, "limit": 20 }), true).await.expect("the history");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["status"], "succeeded");

    agents.delete_routine(json!({ "agentId": agent_id, "routineId": routine_id }), Value::Null).await.expect("deleted");
    assert!(agents.list_routines(&agent_id).await.unwrap().is_empty());
    assert!(agents.delete_routine(json!({ "agentId": agent_id, "routineId": routine_id }), Value::Null).await.is_err());
}

/// The server list of an app that knows its own server only.
struct OwnServer;

#[async_trait]
impl RemoteServers for OwnServer {
    async fn list(&self) -> Vec<Value> {
        vec![json!({ "id": "local", "name": "Studio", "notificationLevel": "all", "notificationsMuted": false })]
    }
    async fn notification_levels(&self, _server_id: &str) -> Result<Value, ServiceError> {
        Ok(json!({ "server": null, "agents": [] }))
    }
}

/// `routineTurnAnswer`: a routine that runs in its own thread has its answer there, not in the chat of the agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_notification_of_a_routine_in_its_own_thread_shows_its_answer() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    services.install_servers(Arc::new(OwnServer));
    let agents = services.agents();
    let agent = agents
        .create_project_agent(json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" }))
        .await
        .expect("an agent");
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");
    let shown: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&shown);
    let _pipeline = install(
        &host,
        Ports {
            preference: Arc::new(|| Box::pin(async { Preference { desktop_notifications: true, message_preview: true } })),
            language: Arc::new(|| "system".to_owned()),
            app_focused: Arc::new(|| false),
            show: Arc::new(move |reply| {
                lock(&seen).push(reply.body);
                1
            }),
            close: Arc::new(|_| {}),
        },
    );
    let input = json!({
        "agentId": agent_id, "name": "Daily check", "instruction": "Check for a new version", "active": true,
        "timezone": "America/Chicago", "schedule": { "kind": "daily", "time": "09:00" }, "runIn": "thread"
    });
    let routine = agents.create_routine(input, Value::Null).await.expect("the routine is added");
    agents.test_routine(json!({ "agentId": agent_id, "routineId": routine["id"] })).await.expect("run now");
    let deadline = Instant::now() + Duration::from_secs(30);
    while lock(&shown).is_empty() {
        assert!(Instant::now() < deadline, "no notification\nrequests: {:?}", lock(&factory.requests));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(*lock(&shown), ["hello"]);
}

/// A webhook routine through the host events' routine records: save, a delivery that starts a run that ends, a repeated
/// delivery id, a delivery that does not match, a routine that is gone, and the new secret that stays when the routine is saved again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_webhook_routine_is_saved_and_a_delivery_starts_a_run() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let agent = agents
        .create_project_agent(json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" }))
        .await
        .expect("an agent");
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");
    let owner = json!({ "kind": "agent", "id": agent_id });

    let input = json!({
        "name": "On push", "instruction": "Summarize the push", "active": true, "timezone": "America/Chicago",
        "trigger": { "kind": "webhook", "eventType": "push", "filters": [], "secretCiphertext": "c2VjcmV0" }
    });
    let saved = agents.save_routine_record(owner.clone(), None, input.clone()).await.expect("the routine is saved");
    let routine_id = saved["id"].as_str().expect("an id").to_owned();
    assert_eq!(saved["trigger"]["kind"], "webhook");
    assert_eq!(saved["missedPolicy"], "skip");
    assert_eq!(saved["limitPolicy"], "wait");
    assert_eq!(agents.list_routine_records(owner.clone()).await.unwrap().len(), 1);
    // A webhook routine adds no chat event.
    let conversation = agents.read_conversation(&agent_id).await.expect("the conversation");
    assert!(
        !conversation["messages"].as_array().unwrap().iter().any(|message| message["itemType"].as_str().is_some_and(|item| item.contains("created"))),
        "a webhook routine is not announced in the chat"
    );
    // A bad event type is refused.
    let mut bad = input.clone();
    bad["trigger"]["eventType"] = json!("  ");
    assert!(agents.save_routine_record(owner.clone(), None, bad).await.is_err());

    let event = |delivery: &str, event_type: &str| {
        json!({
            "deliveryId": delivery, "eventType": event_type, "data": { "ref": "main" },
            "occurredAt": "2026-12-01T10:00:00.000Z", "receivedAt": "2026-12-01T10:00:01.000Z"
        })
    };
    let started = agents.receive_routine_webhook(owner.clone(), &routine_id, event("d-1", "push")).await.expect("a delivery");
    assert_eq!(started["kind"], "started");
    let run_id = started["run"]["id"].as_str().expect("a run id").to_owned();
    assert_eq!(started["run"]["agentId"], json!(agent_id));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let row = run_row(&host, &run_id);
        if row["status"] == "succeeded" {
            break;
        }
        assert!(Instant::now() < deadline, "the run did not end: {row}\nrequests: {:?}", lock(&factory.requests));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let duplicate = agents.receive_routine_webhook(owner.clone(), &routine_id, event("d-1", "push")).await.unwrap();
    assert_eq!(duplicate["kind"], "duplicate");
    let ignored = agents.receive_routine_webhook(owner.clone(), &routine_id, event("d-2", "issue")).await.unwrap();
    assert_eq!((ignored["kind"].clone(), ignored["reason"].clone()), (json!("ignored"), json!("event-type")));
    let gone = agents.receive_routine_webhook(owner.clone(), "no-such-routine", event("d-3", "push")).await.unwrap();
    assert_eq!(gone["kind"], "gone");

    // Saved again with a new name: the same route and the same secret stay.
    let mut update = input.clone();
    update["name"] = json!("On any push");
    update["trigger"]["secretCiphertext"] = Value::Null;
    let again = agents.save_routine_record(owner.clone(), Some(&routine_id), update).await.expect("saved again");
    assert_eq!(again["name"], "On any push");
    assert_eq!(again["id"], saved["id"]);
    assert_eq!(again["trigger"]["secretCiphertext"], saved["trigger"]["secretCiphertext"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workflow_handoff_reaches_the_agent_and_its_step_details_can_be_read() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let agent = agents
        .create_project_agent(json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" }))
        .await
        .expect("an agent");
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");
    let handoff = json!({
        "run": { "id": "wf-run-1", "routineId": "workflow-1", "routineName": "Weekly report", "scheduledFor": "2026-12-15T10:00:00.000Z" },
        "agentId": agent_id,
        "text": "Write the weekly report",
        "idempotencyKey": "workflow-step:s1",
    });
    let delivery = agents.enqueue_routine_handoff(handoff.clone()).await.expect("the handoff is queued");
    assert!(!delivery.is_empty());
    assert_eq!(agents.enqueue_routine_handoff(handoff).await.expect("the same handoff"), delivery, "one delivery per key");
    let unknown = json!({ "run": {}, "agentId": "nobody", "text": "x", "idempotencyKey": "k" });
    assert!(agents.enqueue_routine_handoff(unknown).await.unwrap_err().message.contains("nobody"));

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let conversation = agents.read_conversation(&agent_id).await.expect("the conversation");
        let texts: Vec<String> = conversation["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|message| message["text"].as_str().map(str::to_owned))
            .collect();
        if texts.iter().any(|text| text == "hello") {
            assert!(texts.iter().any(|text| text == "Write the weekly report"), "the handoff is in the chat: {texts:?}");
            break;
        }
        assert!(Instant::now() < deadline, "no answer: {texts:?}\nrequests: {:?}", lock(&factory.requests));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let read = agents.read_turn_step_details(&agent_id, "no-such-turn").await.expect("the step details answer");
    assert_eq!(read, json!({ "turnId": "no-such-turn", "steps": [] }));
}

fn flow_steps(host: &Arc<AgentHost>, run_id: &str) -> Vec<(String, String)> {
    let steps = host
        .with_db(|db| codebot_db::routine_extras::call(db, "q", &json!({ "op": "fSteps", "args": [run_id] })).unwrap())
        .expect("the database");
    let text = |step: &Value, key: &str| step[key].as_str().unwrap_or_default().to_owned();
    let mut steps: Vec<(String, String)> = steps.as_array().unwrap().iter().map(|step| (text(step, "agent_id"), text(step, "status"))).collect();
    steps.sort();
    steps
}

/// The links between the agents of a routine (`connect_routine_agents`): the answer goes on from agent to agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routine_passes_its_answer_on_to_the_linked_agents() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let mut ids = Vec::new();
    for (name, seed) in [("Ada", 1), ("Ben", 2), ("Cy", 3)] {
        let seed = format!("7a1e3c52-0000-4000-8000-00000000000{seed}");
        let input = json!({ "projectId": "project-1", "name": name, "role": "Reviewer", "avatarSeed": seed });
        ids.push(agents.create_project_agent(input).await.expect("an agent")["id"].as_str().unwrap().to_owned());
    }
    let [ada, ben, cy] = [&ids[0], &ids[1], &ids[2]];
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");
    host.with_db(|db| RoutineStore::new(db, "agent").unwrap().create(&routine_json(ada)).unwrap()).expect("the database");
    for (from, to, instruction) in [(ada, ben, "Write a summary."), (ben, cy, "")] {
        let link = json!({ "routineId": "r1", "fromAgentId": from, "toAgentId": to, "instruction": instruction });
        agents.connect_routine_flow(link).await.expect("the link");
    }
    let start_run = |name: &'static str| {
        let ada = ada.clone();
        host.with_db(move |db| {
            let store = RoutineStore::new(db, "agent").unwrap();
            let routine = store.get(&ada, "r1").unwrap().unwrap();
            let now = codebot_db::schema::now_iso();
            store.create_run(&routine, Some("t1"), "scheduled", &now, name, "", &now).unwrap()["id"].as_str().unwrap().to_owned()
        })
        .expect("the database")
    };

    let run_id = start_run("run-1");
    let event = json!({ "id": run_id, "agentId": ada, "routineId": "r1", "deliveryId": null, "status": "queued" });
    agents.enqueue_routine_run(event).await.expect("the run is queued");
    let mut done: Vec<(String, String)> = ids.iter().map(|id| (id.clone(), "succeeded".to_owned())).collect();
    done.sort();
    let deadline = Instant::now() + Duration::from_secs(30);
    while flow_steps(&host, &run_id) != done {
        assert!(Instant::now() < deadline, "the answer did not go on: {:?}", flow_steps(&host, &run_id));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for (agent, sender, task) in [(ben, "Ada", "Write a summary."), (cy, "Ben", "Do your part of the routine with this.")] {
        let conversation = agents.read_conversation(agent).await.expect("the conversation");
        let expected = format!("The routine \"Daily check\" continues with you.\n\n{sender} answered:\n\nhello\n\n{task}");
        let texts: Vec<&str> = conversation["messages"].as_array().unwrap().iter().filter_map(|message| message["text"].as_str()).collect();
        assert_eq!(texts.iter().filter(|text| **text == expected).count(), 1, "the work of the next agent: {texts:?}");
    }

    // A failed run gives the next agents no work.
    let failed = start_run("run-2");
    host.with_db(|db| db.connection().execute("UPDATE projection_routine_runs SET status = 'failed' WHERE run_id = ?", [&failed]).unwrap())
        .expect("the database");
    host.run(codebot_agent_host::routine_flows::sweep).await.expect("the sweep");
    let mut expected = vec![(ada.clone(), "failed".to_owned()), (ben.clone(), "skipped".into()), (cy.clone(), "skipped".into())];
    expected.sort();
    assert_eq!(flow_steps(&host, &failed), expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_turn_makes_the_agent_working_holds_a_restart_and_stop_all_ends_it() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let agent = agents
        .create_project_agent(json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" }))
        .await
        .expect("an agent");
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");
    assert!(agents.working_agents().await.is_empty());
    assert!(agents.work_before_restart().await.is_empty());
    let handoff = json!({
        "run": { "id": "wf-run-2", "routineId": "workflow-2", "routineName": "Long job", "scheduledFor": "2026-12-15T10:00:00.000Z" },
        "agentId": agent_id,
        "text": "please hang",
        "idempotencyKey": "workflow-step:s2",
    });
    agents.enqueue_routine_handoff(handoff).await.expect("the handoff is queued");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let working = agents.working_agents().await;
        if working.iter().any(|agent| agent["id"] == json!(agent_id)) && agents.work_before_restart().await.contains(&"agent-turn".to_string()) {
            break;
        }
        assert!(Instant::now() < deadline, "the agent never showed as working: {working:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The delivery shows as work before its turn starts; Stop all agents stops a running turn, so it is pressed until
    // the turn runs.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !lock(&factory.requests).iter().any(|method| method == "turn/interrupt") {
        assert!(Instant::now() < deadline, "stop all agents never sent turn/interrupt");
        agents.interrupt_all().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    while !agents.work_before_restart().await.is_empty() {
        assert!(Instant::now() < deadline, "stop all agents did not end the turn");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The update restart of 2026-12-20 (0.81.7) cut 9 background subagents: the turn of the chat had ended, and only a
/// running turn held the restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_work_after_the_turn_holds_a_restart() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory) = open(folder.path());
    let services = host.services().clone();
    services.install_agents(host.clone());
    let agents = services.agents();
    let agent = agents
        .create_project_agent(json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" }))
        .await
        .expect("an agent");
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");
    // A message in the agent's own chat (a routine thread closes after its turn).
    let message = SendMessageInput { agent_id: agent_id.clone(), text: "start the subagents".into(), ..SendMessageInput::default() };
    host.run(|host| async move { codebot_agent_host::delivery::send_message(&host, message, None, None, false).await })
        .await
        .unwrap()
        .expect("the message is queued");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut worked = false;
    loop {
        let work = agents.work_before_restart().await;
        worked |= !work.is_empty();
        if worked && work.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "the turn did not start and end: {work:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The turn ended. The CLI says that background subagents of the thread still run.
    let note = |running: bool| {
        for sender in lock(&factory.senders).iter() {
            // The engine drops the note of a thread that it does not know.
            for thread in 1..=9 {
                let params = json!({ "threadId": format!("thr_{thread}"), "running": running });
                let _ = sender.send(RuntimeEvent::Notification { method: "codebot/background-work".into(), params });
            }
        }
    };
    note(true);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let work = agents.work_before_restart().await;
        // The quit question and the lid guard read the working agents.
        let working = agents.working_agents().await.iter().any(|agent| agent["id"] == json!(agent_id));
        if work == vec!["drain-task".to_string()] && working {
            break;
        }
        assert!(Instant::now() < deadline, "background work does not hold a restart: {work:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    note(false);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !agents.work_before_restart().await.is_empty() || !agents.working_agents().await.is_empty() {
        assert!(Instant::now() < deadline, "ended background work still holds a restart");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct Left {
    agent_id: String,
}

impl MemberRules for Left {
    fn member_of_agent(&self, agent_id: &str) -> Option<String> {
        (agent_id == self.agent_id).then(|| "person-1".to_string())
    }
    fn member_of_mcp_server(&self, _mcp_server_id: &str) -> Option<String> {
        None
    }
    fn is_member(&self, person_id: &str) -> bool {
        person_id == "person-1"
    }
    fn mcp_server_lists_agent(&self, _mcp_server_id: &str, _agent_id: &str) -> bool {
        false
    }
    fn claim_agent(&self, _agent_id: &str, _member_id: &str) -> Result<(), String> {
        Ok(())
    }
}

struct Work {
    _folder: tempfile::TempDir,
    host: Arc<AgentHost>,
    own: String,
    asked: String,
    others: String,
}

impl Work {
    async fn new() -> Self {
        let folder = tempfile::tempdir().expect("a temp folder");
        let (host, _) = open(folder.path());
        host.services().install_agents(host.clone());
        let agents = host.services().agents();
        let mut ids = Vec::new();
        for name in ["Ada", "Ben", "Cleo"] {
            let input = json!({ "projectId": "project-1", "name": name, "role": "Reviewer", "avatarSeed": "seed-1" });
            ids.push(agents.create_project_agent(input).await.expect("an agent")["id"].as_str().unwrap().to_owned());
        }
        host.run(|host| async move { codebot_agent_host::startup::start(&host).await }).await.unwrap().expect("the service starts");
        let [own, asked, others] = <[String; 3]>::try_from(ids).unwrap();
        let work = Self { _folder: folder, host, own, asked, others };
        let person = json!({ "id": "person-1", "name": "Person", "username": "person", "avatarUrl": null });
        let owner = json!({ "id": "owner-1", "name": "Owner", "username": "owner", "avatarUrl": null });
        for (agent_id, sender) in [(&work.own, &owner), (&work.asked, &person), (&work.others, &owner)] {
            let task = json!({ "agentId": agent_id, "text": "please hang", "title": "Long work" });
            agents.start_task(task, sender.clone(), None).await.expect("the work starts");
        }
        let all = [work.own.clone(), work.asked.clone(), work.others.clone()];
        work.wait(&all).await;
        work.host.set_member_rules(Arc::new(Left { agent_id: work.own.clone() }));
        work
    }

    async fn running(&self) -> Vec<String> {
        self.host.services().agents().working_agent_ids().await.unwrap()
    }

    async fn wait(&self, wanted: &[String]) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let mut running = self.running().await;
            let mut wanted = wanted.to_vec();
            running.sort();
            wanted.sort();
            if running == wanted {
                return;
            }
            assert!(Instant::now() < deadline, "running: {running:?}, wanted: {wanted:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_work_of_a_person_who_left_stops_and_nothing_is_deleted() {
    let work = Work::new().await;
    let agents = work.host.services().agents();
    let routine = json!({
        "agentId": work.own, "name": "Daily check", "instruction": "Check", "active": true, "timezone": "America/Chicago",
        "schedule": { "kind": "daily", "time": "09:00" }
    });
    agents.create_routine(routine.clone(), Value::Null).await.expect("a routine");
    let mut kept = routine;
    kept["agentId"] = json!(work.others);
    agents.create_routine(kept, Value::Null).await.expect("a routine");
    agents.stop_person_work("person-1", vec![work.own.clone()]).await.expect("the work stops");
    work.wait(std::slice::from_ref(&work.others)).await;
    let routines = agents.list_routines(&work.own).await.unwrap();
    assert_eq!((routines.len(), routines[0]["active"].clone()), (1, json!(false)));
    assert_eq!(agents.list_routines(&work.others).await.unwrap()[0]["active"], json!(true));
    assert_eq!(agents.list_agents().await.unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_all_work_of_members_also_stops_their_turns_on_the_agents_of_the_owner() {
    let work = Work::new().await;
    assert_eq!(work.host.services().agents().stop_member_turns().await.unwrap(), 2);
    work.wait(std::slice::from_ref(&work.others)).await;
}

async fn askers_of_a_run(host: &Arc<AgentHost>, agent_id: &str, routine_id: &str) -> Vec<String> {
    let input = json!({ "agentId": agent_id, "routineId": routine_id });
    let run = host.services().agents().test_routine(input).await.expect("a run");
    let run_id = run["id"].as_str().expect("the run").to_owned();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(delivery) = run_row(host, &run_id)["handleId"].as_str() {
            let context = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery)).unwrap().expect("the delivery");
            let message = context["delivery"]["messageId"].as_str().unwrap().to_owned();
            return host.mailbox().with(|mailbox| mailbox.requester_ids(&message));
        }
        assert!(Instant::now() < deadline, "the run has no message");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routine_belongs_to_the_person_who_wrote_its_instruction() {
    let work = Work::new().await;
    let agent_id = work.others.clone();
    let input = json!({
        "agentId": agent_id, "name": "Daily check", "instruction": "Check", "active": true, "timezone": "America/Chicago",
        "schedule": { "kind": "daily", "time": "09:00" }, "requesterIds": ["somebody"]
    });
    let options = |people: &[&str]| {
        let people = people.iter().map(|person| (*person).to_string()).collect();
        codebot_agent_host::routine_crud::options_for(&work.host, Value::Null, people)
    };
    let agents = work.host.services().agents();
    let of_member = agents.create_routine(input.clone(), options(&["person-1", "owner-1"])).await.expect("a routine");
    let of_owner = agents.create_routine(input, Value::Null).await.expect("a routine");
    let (of_member, of_owner) = (of_member["id"].as_str().unwrap(), of_owner["id"].as_str().unwrap());
    assert_eq!(askers_of_a_run(&work.host, &agent_id, of_member).await, ["person-1"]);
    assert_eq!(askers_of_a_run(&work.host, &agent_id, of_owner).await, Vec::<String>::new());
    let askers = |routine_id: &str| work.host.with_db(|db| RoutineStore::new(db, "agent").unwrap().askers(routine_id).unwrap()).unwrap();
    let change = |routine_id: &str, field: &str, value: &str| json!({ "agentId": agent_id, "routineId": routine_id, field: value });
    agents.update_routine(change(of_member, "name", "New name"), Value::Null).await.expect("a change");
    assert_eq!(askers(of_member), ["person-1"], "a new name does not change who asked");
    agents.update_routine(change(of_member, "instruction", "Check all"), Value::Null).await.expect("a change");
    assert_eq!(askers(of_member), Vec::<String>::new());
    agents.update_routine(change(of_owner, "instruction", "Check all"), options(&["person-1"])).await.expect("a change");
    assert_eq!(askers(of_owner), ["person-1"]);
}
