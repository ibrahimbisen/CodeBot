use codebot_agent_host::checkers;
use codebot_app_services::host::{HostService, SharedChat};
use codebot_workflows::timer::system_clock;
use std::collections::HashSet;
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
    turns: AtomicU64,
    threads: AtomicU64,
    requests: Arc<Mutex<Vec<String>>>,
    prompts: Arc<Mutex<Vec<String>>>,
    start_delay: Arc<Mutex<Option<Duration>>>,
    started: Arc<Mutex<Vec<String>>>,
}

impl FakeCodex {
    fn run_turn(&self, thread: Value, turn: String, hang: bool, done: bool) {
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
            let answer = if done { "All finished.\n\nCHECKER_DONE" } else { "hello" };
            note(
                "item/started",
                json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": format!("msg_{turn}"), "text": "" } }),
            );
            note("item/agentMessage/delta", json!({ "threadId": thread, "turnId": turn, "itemId": format!("msg_{turn}"), "delta": answer }));
            note(
                "item/completed",
                json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": format!("msg_{turn}"), "text": answer } }),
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
                let hang = params.to_string().contains("please hang");
                let done = params.to_string().contains("finish-now");
                self.run_turn(params["threadId"].clone(), turn.clone(), hang, done);
                json!({ "turn": { "id": turn, "status": "inProgress" } })
            }
            "turn/interrupt" => {
                let note = json!({ "threadId": params["threadId"], "turn": { "id": params["turnId"], "status": "interrupted" } });
                let (sender, started, turn) = (self.sender.clone(), self.started.clone(), params["turnId"].as_str().unwrap_or_default().to_string());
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

    fn sharing_ready(&self) -> bool {
        true
    }

    fn channel_person_agent_level(&self, person_id: &str, _agent_id: &str) -> String {
        if lock(&self.0).contains(&format!("{person_id}/view")) { "view".to_string() } else { "chat".to_string() }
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

const AGENT: &str = "agent-1";
const MINUTE: i64 = 60_000;
const HOUR: i64 = 3_600_000;

fn now() -> i64 {
    system_clock()
}

fn parse(extra: Value) -> checkers::StartInput {
    let mut input = json!({ "agentId": AGENT, "message": "Are you completely done?", "intervalMinutes": 10 });
    for (key, value) in extra.as_object().expect("an object") {
        input[key] = value.clone();
    }
    checkers::parse_start(&input).expect("a valid checker")
}

async fn say(host: &Arc<AgentHost>, text: &str) {
    let input = codebot_agent_host::delivery::SendMessageInput::from_value(&json!({ "agentId": AGENT, "text": text }));
    host.run(move |host| async move { codebot_agent_host::delivery::send_message(&host, input, None, None, false).await })
        .await
        .expect("the agent thread runs")
        .expect("the message is accepted");
}

async fn start(host: &Arc<AgentHost>, extra: Value, creator: Option<Value>) -> String {
    let input = parse(extra);
    let view = host
        .run(move |host| async move { checkers::start(&host, input, creator, now()) })
        .await
        .expect("the agent thread runs")
        .expect("the checker starts");
    view["checkers"][0]["id"].as_str().expect("an id").to_owned()
}

async fn tick(host: &Arc<AgentHost>, at: i64) {
    host.run(move |host| async move { checkers::tick(&host, at).await }).await.expect("the agent thread runs");
}

async fn checker(host: &Arc<AgentHost>, id: &str) -> Value {
    let view = host.run(|host| async move { checkers::view(&host, AGENT) }).await.expect("the agent thread runs");
    view["checkers"].as_array().unwrap().iter().find(|entry| entry["id"] == id).cloned().expect("the checker")
}

async fn control(host: &Arc<AgentHost>, id: &str, action: checkers::Action, at: i64) {
    let input = checkers::ControlInput { agent_id: AGENT.into(), checker_id: id.into(), action };
    host.run(move |host| async move { checkers::control(&host, &input, None, at) }).await.expect("the agent thread runs");
}

async fn running_turns(host: &Arc<AgentHost>) -> usize {
    host.run(|host| async move {
        host.conversation()
            .with(&host, |runtime| {
                let snapshots = runtime.active_snapshots();
                snapshots.iter().filter(|(_, snapshot)| codebot_runtime::snapshot_cache::active_turn_id(snapshot).is_some()).count()
            })
            .unwrap_or_default()
    })
    .await
    .expect("the agent thread runs")
}

async fn idle(host: &Arc<AgentHost>) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let open = host
            .run(|host| async move { codebot_agent_host::mailbox::channels::list_queue(&host, AGENT) })
            .await
            .expect("the agent thread runs");
        let busy = open["deliveries"].as_array().is_some_and(|deliveries| {
            deliveries.iter().any(|delivery| matches!(delivery["status"].as_str(), Some("queued" | "starting" | "running")))
        });
        if !busy && running_turns(host).await == 0 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            return;
        }
        assert!(Instant::now() < deadline, "the agent stays busy");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn checker_prompts(factory: &FakeFactory) -> Vec<String> {
    lock(&factory.prompts).iter().filter(|prompt| prompt.contains("Checker · message")).cloned().collect()
}

#[test]
fn stop_rules_of_one_step() {
    let base = checkers::Checker {
        id: "c".into(),
        agent_id: AGENT.into(),
        message: "m".into(),
        interval_minutes: 10,
        on_done: true,
        hours: None,
        count: Some(2),
        max_messages: 2,
        sent: 0,
        ends_at: 100 * MINUTE,
        next_at: 10 * MINUTE,
        status: checkers::CheckerStatus::Running,
        end_reason: None,
        ended_at: None,
        paused_at: None,
        creator: None,
        last_delivery_id: None,
        failures: 0,
    };
    assert_eq!(checkers::step(&base, 9 * MINUTE, false), checkers::Step::Nothing);
    assert_eq!(checkers::step(&base, 10 * MINUTE, false), checkers::Step::Send);
    assert_eq!(checkers::step(&base, 10 * MINUTE, true), checkers::Step::Wait);
    assert_eq!(checkers::step(&base, 100 * MINUTE, false), checkers::Step::End(checkers::EndReason::Time));
    let sent_all = checkers::Checker { sent: 2, ..base.clone() };
    assert_eq!(checkers::step(&sent_all, 10 * MINUTE, true), checkers::Step::Wait);
    assert_eq!(checkers::step(&sent_all, 10 * MINUTE, false), checkers::Step::End(checkers::EndReason::Count));
    let paused = checkers::Checker { status: checkers::CheckerStatus::Paused, ..base.clone() };
    assert_eq!(checkers::step(&paused, 200 * MINUTE, false), checkers::Step::Nothing);
    assert!(base.message_text(1).starts_with("Checker · message 1 of 2\n\nm"));
    assert!(base.message_text(1).contains(checkers::DONE_MARKER));
}

#[test]
fn done_needs_the_exact_word_on_the_last_line() {
    assert!(checkers::says_done("All tests pass.\n\nCHECKER_DONE"));
    assert!(checkers::says_done("Ready.\n**CHECKER_DONE**\n"));
    assert!(!checkers::says_done("I will write CHECKER_DONE when I am done."));
    assert!(!checkers::says_done("CHECKER_DONE\nOne thing is left."));
    assert!(!checkers::says_done("done"));
}

#[test]
fn a_checker_needs_a_stop_rule_within_the_limits() {
    let input = |extra: Value| {
        let mut value = json!({ "agentId": AGENT, "message": "go", "intervalMinutes": 10 });
        for (key, entry) in extra.as_object().unwrap() {
            value[key] = entry.clone();
        }
        checkers::parse_start(&value)
    };
    assert!(input(json!({})).is_err());
    assert!(input(json!({ "hours": 2, "count": 3 })).is_err());
    assert!(input(json!({ "hours": 73 })).is_err());
    assert!(input(json!({ "count": 201 })).is_err());
    assert!(input(json!({ "count": 3, "intervalMinutes": 0 })).is_err());
    assert!(input(json!({ "count": 3, "message": "  " })).is_err());
    assert!(input(json!({ "onDone": true })).is_ok());
    assert!(input(json!({ "hours": 2, "onDone": true })).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checker_sends_its_count_and_ends() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, _rules) = open_with_rules(folder.path());
    say(&host, "hi").await;
    idle(&host).await;
    let started = now();
    let id = start(&host, json!({ "count": 2 }), None).await;
    tick(&host, started + MINUTE).await;
    assert_eq!(checker(&host, &id).await["sent"], 0, "not before the interval");
    tick(&host, started + 11 * MINUTE).await;
    assert_eq!(checker(&host, &id).await["sent"], 1);
    idle(&host).await;
    tick(&host, started + 22 * MINUTE).await;
    assert_eq!(checker(&host, &id).await["sent"], 2);
    idle(&host).await;
    tick(&host, started + 23 * MINUTE).await;
    let ended = checker(&host, &id).await;
    assert_eq!((ended["status"].as_str(), ended["endReason"].as_str()), (Some("ended"), Some("count")));
    let prompts = checker_prompts(&factory);
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].contains("Checker · message 1 of 2"));
    assert!(prompts[1].contains("Checker · message 2 of 2"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_agent_gets_one_message_after_its_turn() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, _rules) = open_with_rules(folder.path());
    say(&host, "please hang").await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while running_turns(&host).await == 0 {
        assert!(Instant::now() < deadline, "no turn");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let started = now();
    let id = start(&host, json!({ "hours": 5 }), None).await;
    for minutes in [11, 21, 31, 41] {
        tick(&host, started + minutes * MINUTE).await;
    }
    let waiting = checker(&host, &id).await;
    assert_eq!(waiting["sent"], 0, "no message is stacked");
    let turn = host
        .run(|host| async move {
            host.conversation()
                .with(&host, |runtime| {
                    runtime.active_snapshots().iter().find_map(|(_, snapshot)| {
                        codebot_runtime::snapshot_cache::active_turn_id(snapshot).map(str::to_owned)
                    })
                })
                .expect("the conversation")
                .expect("a turn")
        })
        .await
        .expect("the agent thread runs");
    host.run(move |host| async move { codebot_agent_host::delivery::interrupt(&host, AGENT, &turn).await })
        .await
        .expect("the agent thread runs")
        .expect("the turn stops");
    idle(&host).await;
    tick(&host, started + 42 * MINUTE).await;
    tick(&host, started + 43 * MINUTE).await;
    assert_eq!(checker(&host, &id).await["sent"], 1);
    idle(&host).await;
    assert_eq!(checker_prompts(&factory).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_done_word_of_the_agent_ends_the_checker() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, _rules) = open_with_rules(folder.path());
    say(&host, "hi").await;
    idle(&host).await;
    let started = now();
    let id = start(&host, json!({ "onDone": true, "message": "finish-now" }), None).await;
    tick(&host, started + 11 * MINUTE).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while checker(&host, &id).await["status"] != "ended" {
        assert!(Instant::now() < deadline, "the checker did not end: {}", checker(&host, &id).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ended = checker(&host, &id).await;
    assert_eq!((ended["endReason"].as_str(), ended["sent"].as_u64()), (Some("done"), Some(1)));
    assert!(checker_prompts(&factory)[0].contains("end your reply with CHECKER_DONE"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_or_a_sleep_gives_one_message_and_no_burst() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let started = now();
    let id = {
        let (host, _factory, _rules) = open_with_rules(folder.path());
        say(&host, "hi").await;
        idle(&host).await;
        start(&host, json!({ "hours": 10 }), None).await
    };
    let (host, factory, _rules) = open_with_rules(folder.path());
    say(&host, "back").await;
    idle(&host).await;
    assert_eq!(checker(&host, &id).await["status"], "running");
    tick(&host, started + 3 * HOUR).await;
    idle(&host).await;
    tick(&host, started + 3 * HOUR + MINUTE).await;
    assert_eq!(checker(&host, &id).await["sent"], 1);
    assert_eq!(checker_prompts(&factory).len(), 1);
    tick(&host, started + 11 * HOUR).await;
    let ended = checker(&host, &id).await;
    assert_eq!((ended["endReason"].as_str(), ended["sent"].as_u64()), (Some("time"), Some(1)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_resume_and_stop() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, _rules) = open_with_rules(folder.path());
    say(&host, "hi").await;
    idle(&host).await;
    let started = now();
    let id = start(&host, json!({ "hours": 1 }), None).await;
    control(&host, &id, checkers::Action::Pause, started).await;
    tick(&host, started + 30 * MINUTE).await;
    assert_eq!((checker(&host, &id).await["sent"].as_u64(), checker_prompts(&factory).len()), (Some(0), 0));
    control(&host, &id, checkers::Action::Resume, started + 2 * HOUR).await;
    tick(&host, started + 2 * HOUR + MINUTE).await;
    let resumed = checker(&host, &id).await;
    assert_eq!((resumed["status"].as_str(), resumed["sent"].as_u64()), (Some("running"), Some(0)));
    control(&host, &id, checkers::Action::Stop, started + 2 * HOUR + MINUTE).await;
    tick(&host, started + 2 * HOUR + 30 * MINUTE).await;
    let stopped = checker(&host, &id).await;
    assert_eq!((stopped["endReason"].as_str(), stopped["sent"].as_u64()), (Some("stopped"), Some(0)));
    control(&host, &id, checkers::Action::Remove, started).await;
    let view = host.run(|host| async move { checkers::view(&host, AGENT) }).await.expect("the agent thread runs");
    assert_eq!(view["checkers"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_who_lost_the_right_to_write_sends_nothing_more() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, factory, rules) = open_with_rules(folder.path());
    say(&host, "hi").await;
    idle(&host).await;
    let started = now();
    let allowed = start(&host, json!({ "hours": 5 }), Some(ben())).await;
    tick(&host, started + 11 * MINUTE).await;
    idle(&host).await;
    assert_eq!(checker(&host, &allowed).await["sent"], 1);
    rules.bar("ben/view");
    tick(&host, started + 22 * MINUTE).await;
    let ended = checker(&host, &allowed).await;
    assert_eq!((ended["endReason"].as_str(), ended["sent"].as_u64()), (Some("access"), Some(1)));
    assert_eq!(checker_prompts(&factory).len(), 1);
}
