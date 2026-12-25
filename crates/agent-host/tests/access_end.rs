//! The access end of project sharing (WO-5B) on the real mailbox, the real turn code and a fake Codex: when a member may no
//! longer write in a chat, the turns that only this member asked for stop, the queued messages of this member go, and
//! the work of the owner and of other members goes on. The share rule is a fake host service.
use async_trait::async_trait;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::ports::Answer;
use codebot_agent_host::providers::runtime::{CliLookup, provider_for_agent};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::host::HostHooks;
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
    prompts: Arc<Mutex<Vec<String>>>,
    start_delay: Arc<Mutex<Option<Duration>>>,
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
        if matches!(method, "turn/start" | "turn/steer") {
            lock(&self.prompts).push(params.to_string());
            let delay = *lock(&self.start_delay);
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
        }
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
    prompts: Arc<Mutex<Vec<String>>>,
    start_delay: Arc<Mutex<Option<Duration>>>,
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
            threads: AtomicU64::new(0),
            requests: Arc::clone(&self.requests),
            prompts: Arc::clone(&self.prompts),
            start_delay: Arc::clone(&self.start_delay),
            started: Arc::default(),
        }))
    }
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


use codebot_agent_host::access_end;
use codebot_app_services::host::{HostService, SharedChat};
use std::collections::HashSet;

/// The share rule: a member in `barred` may not write (`"ben"`: in no chat; `"ben/<task>"`: not in that thread;
/// `"ben/main"`: not in the main chat). Every id but `local` is a remote member.
#[derive(Clone, Default)]
struct Rules(Arc<Mutex<HashSet<String>>>);

impl Rules {
    fn bar(&self, entry: &str) {
        lock(&self.0).insert(entry.to_string());
    }
}

impl HostService for Rules {
    fn channel_person_is_remote(&self, person_id: &str) -> bool {
        person_id != "local"
    }

    fn sharing_can_write(&self, member_id: &str, _agent_id: &str, chat: SharedChat<'_>) -> bool {
        let key = match chat {
            SharedChat::Main => "main".to_string(),
            SharedChat::Task(task) => task.to_string(),
        };
        let barred = lock(&self.0);
        !barred.contains(member_id) && !barred.contains(&format!("{member_id}/{key}"))
    }
}

fn ben() -> Value {
    json!({ "id": "ben", "name": "Ben" })
}

fn cat() -> Value {
    json!({ "id": "cat", "name": "Cat" })
}

fn open_with_rules(folder: &Path) -> (Arc<AgentHost>, Arc<FakeFactory>, Rules) {
    let services = AppServices::not_ready();
    let rules = Rules::default();
    services.install_host(Arc::new(rules.clone()));
    let config = AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services,
    };
    let host = AgentHost::with_hooks(config, HostHooks { start_on_first_call: true, ..HostHooks::default() });
    stand_in_ports(&host);
    let factory = Arc::new(FakeFactory::default());
    host.providers().set_cli_lookup(Arc::new(FakeLookup));
    host.providers().set_client_factory(factory.clone());
    (host, factory, rules)
}

async fn send(host: &Arc<AgentHost>, text: &str, task: Option<&str>, sender: Option<Value>) {
    let mut input = json!({ "agentId": "agent-1", "text": text });
    if let Some(task) = task {
        input["taskId"] = json!(task);
    }
    let input = codebot_agent_host::delivery::SendMessageInput::from_value(&input);
    host.run(move |host| async move { codebot_agent_host::delivery::send_message(&host, input, sender, None, false).await })
        .await
        .expect("the agent thread runs")
        .expect("the message is accepted");
}

fn open_rows(host: &Arc<AgentHost>) -> Vec<codebot_agent_host::mailbox::queries::EndDelivery> {
    host.mailbox().with(|mailbox| mailbox.access_end_deliveries())
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "timeout: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn interrupts(factory: &FakeFactory) -> usize {
    lock(&factory.requests).iter().filter(|method| *method == "turn/interrupt").count()
}

async fn running_turns(host: &Arc<AgentHost>) -> usize {
    host.run(|host| async move {
        host.conversation()
            .with(&host, |runtime| {
                let snapshots = runtime.active_snapshots();
                snapshots.iter().filter(|(_, snapshot)| codebot_runtime::snapshot_cache::active_turn_id(snapshot).is_some()).count()
            })
            .unwrap_or(0)
    })
        .await
        .unwrap_or(0)
}

async fn drains_end(host: &Arc<AgentHost>) {
    while let Some(done) = codebot_agent_host::engine_routes::drain::task_for(host, None) {
        done.await;
    }
}

fn keep_messages_in_queue(host: &Arc<AgentHost>) {
    let mode = json!({ "agentId": "agent-1", "busyMessageMode": "queue" });
    host.store().expect("the store").update_agent(mode.as_object().expect("an object"), None).expect("the mode is saved");
}

async fn start_agent(host: &Arc<AgentHost>) {
    send(host, "hello", None, None).await;
    wait_for("the first turn ends", || open_rows(host).is_empty()).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while running_turns(host).await != 0 {
        assert!(Instant::now() < deadline, "timeout: the chat is idle");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_only_the_removed_member_asked_for_stops_and_the_queue_of_that_member_goes() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, rules) = open_with_rules(folder.path());
    start_agent(&host).await;
    keep_messages_in_queue(&host);
    send(&host, "please hang", None, Some(ben())).await;
    wait_for("the turn of Ben runs", || open_rows(&host).iter().any(|row| row.turn_id.is_some())).await;
    send(&host, "and then this", None, Some(ben())).await;
    send(&host, "and the owner asks later", None, None).await;
    assert!(open_rows(&host).iter().any(|row| row.people == vec!["ben".to_string()]));
    // Nothing changed yet: the sweep does nothing.
    assert_eq!(access_end::sweep(&host).await, access_end::Outcome::default());
    rules.bar("ben");
    let done = access_end::sweep(&host).await;
    assert_eq!(done.stopped, 1, "{done:?}");
    assert_eq!(done.failed, 0, "{done:?}");
    wait_for("the provider got the stop", || interrupts(&factory) >= 1).await;
    // The queued message of Ben is gone, the one of the owner stays.
    let rows = open_rows(&host);
    assert!(rows.iter().all(|row| !row.people.contains(&"ben".to_string()) || row.turn_id.is_some()), "{rows:?}");
    assert!(rows.iter().any(|row| row.people.is_empty()), "the owner's message stays: {rows:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_with_a_second_asker_who_keeps_access_runs_on() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, rules) = open_with_rules(folder.path());
    start_agent(&host).await;
    // The owner's message starts the turn. Ben's and Cat's messages wait or join it.
    send(&host, "please hang", None, None).await;
    wait_for("the turn of the owner runs", || open_rows(&host).iter().any(|row| row.turn_id.is_some())).await;
    send(&host, "from ben", None, Some(ben())).await;
    send(&host, "from cat", None, Some(cat())).await;
    rules.bar("ben");
    let done = access_end::sweep(&host).await;
    assert_eq!(done.stopped, 0, "{done:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(interrupts(&factory), 0, "the owner's turn is never stopped");
    let rows = open_rows(&host);
    assert!(rows.iter().all(|row| !row.people.contains(&"ben".to_string()) || row.turn_id.is_some()), "{rows:?}");
    assert!(rows.iter().any(|row| row.people == vec!["cat".to_string()]), "Cat's message stays: {rows:?}");
    assert_eq!(running_turns(&host).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_ended_before_the_sweep_is_left_alone() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, rules) = open_with_rules(folder.path());
    start_agent(&host).await;
    send(&host, "a short question", None, Some(ben())).await;
    wait_for("the turn of Ben ends", || open_rows(&host).is_empty()).await;
    rules.bar("ben");
    let (one, two) = tokio::join!(access_end::sweep(&host), access_end::sweep(&host));
    assert_eq!((one, two), (access_end::Outcome::default(), access_end::Outcome::default()));
    assert_eq!(interrupts(&factory), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_who_loses_one_thread_keeps_the_main_chat_and_the_other_threads() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, rules) = open_with_rules(folder.path());
    start_agent(&host).await;
    let (one, two) = host
        .run(|host| async move {
            let one = codebot_agent_host::threads::tasks::create(&host, "agent-1", "one", "user").map(|task| task.task_id);
            let two = codebot_agent_host::threads::tasks::create(&host, "agent-1", "two", "user").map(|task| task.task_id);
            (one.expect("thread one"), two.expect("thread two"))
        })
        .await
        .expect("the agent thread runs");
    send(&host, "please hang one", Some(&one), Some(ben())).await;
    send(&host, "please hang two", Some(&two), Some(ben())).await;
    wait_for("both turns run", || open_rows(&host).iter().filter(|row| row.turn_id.is_some()).count() == 2).await;
    send(&host, "queued in two", Some(&two), Some(ben())).await;
    rules.bar(&format!("ben/{one}"));
    let done = access_end::sweep(&host).await;
    assert_eq!((done.stopped, done.removed), (1, 0), "{done:?}");
    wait_for("the provider got one stop", || interrupts(&factory) == 1).await;
    wait_for("the thread one is idle", || open_rows(&host).iter().all(|row| row.task_id.as_deref() != Some(one.as_str()))).await;
    let rows = open_rows(&host);
    assert!(rows.iter().any(|row| row.task_id.as_deref() == Some(two.as_str()) && row.turn_id.is_some()), "{rows:?}");
    // The whole member goes: the other thread stops too (its second message joined the same turn).
    rules.bar("ben");
    let done = access_end::sweep(&host).await;
    assert_eq!((done.stopped, done.failed), (1, 0), "{done:?}");
    wait_for("the provider got the second stop", || interrupts(&factory) == 2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_after_a_restart_removes_queued_messages_of_a_member_without_access() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, _factory, rules) = open_with_rules(folder.path());
    start_agent(&host).await;
    // The drain is closed, so every message stays queued, as after a restart.
    host.ports().answer("drain", "routines.mayDrain", |_| Ok(json!(false)));
    drains_end(&host).await;
    send(&host, "queued by the owner", None, None).await;
    send(&host, "queued by ben", None, Some(ben())).await;
    send(&host, "queued by cat", None, Some(cat())).await;
    assert_eq!(open_rows(&host).iter().filter(|row| row.queued).count(), 3);
    rules.bar("ben");
    access_end::schedule(&host);
    wait_for("the queued message of Ben is gone", || open_rows(&host).iter().all(|row| !row.people.contains(&"ben".to_string()))).await;
    let rows = open_rows(&host);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().any(|row| row.people == vec!["cat".to_string()]));
    assert!(rows.iter().any(|row| row.people.is_empty()));
}

fn count(factory: &FakeFactory, method: &str) -> usize {
    lock(&factory.requests).iter().filter(|sent| *sent == method).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_message_does_not_start_when_the_access_ended_before_the_sweep() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, rules) = open_with_rules(folder.path());
    start_agent(&host).await;
    host.ports().answer("drain", "routines.mayDrain", |_| Ok(json!(false)));
    drains_end(&host).await;
    send(&host, "queued by ben", None, Some(ben())).await;
    send(&host, "queued by the owner", None, None).await;
    assert_eq!(open_rows(&host).iter().filter(|row| row.queued).count(), 2);
    drains_end(&host).await;
    let starts = count(&factory, "turn/start");
    rules.bar("ben");
    host.ports().answer("drain", "routines.mayDrain", |_| Ok(json!(true)));
    codebot_agent_host::engine_routes::drain::schedule_drain(&host, "agent-1");
    wait_for("the queue is empty", || open_rows(&host).is_empty()).await;
    assert_eq!(count(&factory, "turn/start"), starts + 1, "only the owner's message starts a turn");
    let texts = lock(&factory.prompts).join("\n");
    assert!(texts.contains("queued by the owner"));
    assert!(!texts.contains("queued by ben"), "the message of Ben reached the provider");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_message_does_not_join_a_running_turn_when_the_access_ended_before_the_sweep() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, rules) = open_with_rules(folder.path());
    start_agent(&host).await;
    keep_messages_in_queue(&host);
    send(&host, "please hang", None, None).await;
    wait_for("the turn of the owner runs", || open_rows(&host).iter().any(|row| row.turn_id.is_some())).await;
    send(&host, "queued by ben", None, Some(ben())).await;
    let rows = open_rows(&host);
    let turn = rows.iter().find_map(|row| row.turn_id.clone()).expect("the turn");
    let waiting = rows.iter().find(|row| row.queued).expect("Ben's message waits").id.clone();
    rules.bar("ben");
    let input = json!({ "agentId": "agent-1", "deliveryId": waiting, "expectedTurnId": turn });
    let joined = host
        .run(move |host| async move { codebot_agent_host::queue_steer::steer_queued_message(&host, &input).await })
        .await
        .expect("the agent thread runs");
    assert_eq!(count(&factory, "turn/steer"), 0, "the message of Ben reached the provider");
    assert!(joined.is_err());
    wait_for("the message of Ben is gone", || open_rows(&host).iter().all(|row| row.people.is_empty())).await;
    assert_eq!(running_turns(&host).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_was_starting_when_the_access_ended_stops_after_its_start() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, rules) = open_with_rules(folder.path());
    start_agent(&host).await;
    lock(&factory.start_delay).replace(Duration::from_millis(800));
    send(&host, "please hang", None, Some(ben())).await;
    wait_for("the message of Ben starts", || open_rows(&host).iter().any(|row| !row.queued && row.turn_id.is_none())).await;
    rules.bar("ben");
    access_end::schedule(&host);
    wait_for("the turn of Ben stops", || interrupts(&factory) == 1).await;
    wait_for("no work of Ben is left", || open_rows(&host).is_empty()).await;
}
