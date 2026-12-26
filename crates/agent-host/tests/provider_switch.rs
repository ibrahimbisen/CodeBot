//! The provider runtime in the host, end to end (AGENT-PROV):
//!
//! - a provider switch to Kimi through the real `DriverFactory`: the Kimi CLI runs behind the Rust ACP facade
//!   (`providers::acp_client`), here a small ACP agent (`tests/support/fake-acp-agent.cjs`, run by Node); the agent
//!   keeps its id and main thread across the switch, a crash of the Kimi process and the switch back;
//! - the effects of the host's provider hooks (`providers::host_hooks`): busy and assigned providers, the shared
//!   root, the held agents' snapshot, the provider resume and loss;
//! - a queued switch that follows through the drain hook (`engine_routes::limits::start_pending_runtime`) while the
//!   new provider's start waits: the agent thread keeps answering other work (no lock is held across the wait), and
//!   the switch ends on the same thread when the start goes on.
//!
//! Codex is a scripted client here (its Rust client has its own tests in codebot-providers).
use async_trait::async_trait;
use codebot_agent_host::error::AgentError;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::host_hooks::HostProviderHooks;
use codebot_agent_host::providers::runtime::{CliLookup, ProviderRuntimeOptions};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, DriverFactory, ProviderContext, ProviderHooks};
use codebot_agent_host::store::NewAgentInput;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, mpsc};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A reset time far in the future (2100-01-01), the same on every run.
const FAR_RESET: f64 = 4_102_444_800.0;

// ---------- CLIs and clients ----------

/// Every CLI is found (version 9.9.9); a provider in `paths` runs that file.
#[derive(Default)]
struct Lookup {
    paths: HashMap<String, String>,
}

impl CliLookup for Lookup {
    fn choose(
        &self,
        cli_provider: &str,
        _bundled: Option<String>,
        _prefer_installed: bool,
        _installed_chosen: bool,
    ) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        let executable = self.paths.get(cli_provider).cloned().unwrap_or_else(|| format!("/fake/bin/{cli_provider}"));
        let cli = CliInfo { executable, version: "9.9.9".into(), source: CliSource::System, launch_path: None, incomplete: false };
        Box::pin(async move { Ok(InstalledFirstChoice { cli, passed_over: None }) })
    }
}

/// A scripted provider process: it starts and signs in; with a `gate`, each `initialize` takes one permit of it (and
/// waits while it has none).
struct Scripted {
    provider: String,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
    gate: Option<Arc<Semaphore>>,
    signed_out: Arc<AtomicBool>,
    checks: Checks,
}

type Checks = Arc<Mutex<VecDeque<Check>>>;

#[derive(Clone, Copy)]
enum Check {
    SignedOut,
    Failed,
}

impl Scripted {
    fn next_check(&self) -> Option<Check> {
        if self.provider != "kimi" {
            return None;
        }
        lock(&self.checks).pop_front()
    }
}

#[async_trait]
impl RuntimeClient for Scripted {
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
    async fn request(&self, method: &str, _params: Value, _timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        match method {
            "initialize" => {
                if let Some(gate) = &self.gate {
                    gate.acquire().await.map_err(|_| ClientFailure::Other("closed".into()))?.forget();
                }
                Ok(json!({}))
            }
            "account/read" if self.signed_out.load(Ordering::SeqCst) => Ok(json!({ "account": null })),
            "account/read" => match self.next_check() {
                Some(Check::SignedOut) => Ok(json!({ "account": null })),
                Some(Check::Failed) => Err(ClientFailure::Other("The check did not finish.".into())),
                None => Ok(json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } })),
            },
            "model/list" => Err(ClientFailure::Other("The scripted CLI lists no models.".into())),
            _ => Ok(json!({})),
        }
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

/// Scripted clients for the providers in `scripted` (with the gate of `gated`), the real `DriverFactory` for the rest.
#[derive(Default)]
struct Factory {
    scripted: Vec<String>,
    gated: HashMap<String, Arc<Semaphore>>,
    made: Mutex<Vec<(String, Arc<dyn RuntimeClient>)>>,
    scripts: Mutex<Vec<Arc<Scripted>>>,
    signed_out: Arc<AtomicBool>,
    checks: Checks,
}

impl Factory {
    fn made(&self, provider: &str) -> usize {
        lock(&self.made).iter().filter(|(made, _)| made == provider).count()
    }

    fn running(&self) -> usize {
        lock(&self.scripts).iter().filter(|client| client.running()).count()
    }

    fn crash(&self, provider: &str) {
        let scripts = lock(&self.scripts);
        let client = scripts.iter().rev().find(|client| client.provider == provider).expect("a started provider");
        client.running.store(false, Ordering::SeqCst);
        let _ = client.sender.send(RuntimeEvent::Exit { message: "The scripted CLI exited.".into(), detail: None, process_exit: true });
    }
}

impl ClientFactory for Factory {
    fn create(
        &self,
        provider: &str,
        cli: &CliInfo,
        request_timeout: Duration,
        context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        let client: Arc<dyn RuntimeClient> = if self.scripted.iter().any(|scripted| scripted == provider) {
            let (sender, receiver) = mpsc::unbounded_channel();
            let script = Arc::new(Scripted {
                provider: provider.to_string(),
                sender,
                receiver: Mutex::new(Some(receiver)),
                running: AtomicBool::new(false),
                gate: self.gated.get(provider).cloned(),
                signed_out: Arc::clone(&self.signed_out),
                checks: Arc::clone(&self.checks),
            });
            lock(&self.scripts).push(Arc::clone(&script));
            script
        } else {
            DriverFactory::default().create(provider, cli, request_timeout, context)?
        };
        lock(&self.made).push((provider.to_string(), Arc::clone(&client)));
        Ok(client)
    }
}

/// The settings of the test app: the agent environment carries the fake agent's log file.
struct Context {
    environment: Vec<(String, String)>,
}

impl ProviderContext for Context {
    fn agent_environment(&self) -> Vec<(String, String)> {
        self.environment.clone()
    }
}

// ---------- the host ----------

struct World {
    host: Arc<AgentHost>,
    factory: Arc<Factory>,
    events: Arc<Mutex<Vec<Value>>>,
    _subscription: codebot_app_services::events::Subscription,
}

fn open(folder: &Path, factory: Factory, lookup: Lookup, environment: Vec<(String, String)>) -> World {
    let services = AppServices::not_ready();
    let hooks = HostHooks { providers: ProviderRuntimeOptions::default(), ..HostHooks::default() };
    let host = AgentHost::with_hooks(
        AgentHostConfig {
            user_data: folder.join("userData"),
            home: folder.join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services: services.clone(),
        },
        hooks,
    );
    let factory = Arc::new(factory);
    host.providers().set_cli_lookup(Arc::new(lookup));
    host.providers().set_client_factory(factory.clone());
    host.providers().set_context(Arc::new(Context { environment }));
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = events.clone();
    let subscription = services.agent_events().subscribe(move |name, args| {
        if name == "event" {
            lock(&sink).push(args[0].clone());
        }
    });
    World { host, factory, events, _subscription: subscription }
}

async fn flush(host: &Arc<AgentHost>) {
    for _ in 0..4 {
        host.run(|_| async {
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the agent thread runs");
    }
}

async fn start_provider(host: &Arc<AgentHost>, provider: &str) {
    let what = format!("the start of {provider}");
    let provider = provider.to_string();
    within(&what, host.run(move |host| async move { host.providers().ensure_provider(&provider).await }))
        .await
        .expect("the agent thread runs")
        .unwrap_or_else(|error| panic!("the provider starts: {}", error.message()));
}

async fn create_agent(host: &Arc<AgentHost>, name: &str) -> String {
    let input = NewAgentInput {
        name: format!("Agent {name}"),
        description: String::new(),
        avatar_seed: json!("seed-1"),
        avatar_hue: Some(Value::Null),
        avatar_color: None,
        project_id: None,
    };
    let agent = host
        .run(move |host| async move { host.store()?.create_agent(&input, None).await })
        .await
        .expect("the agent thread runs")
        .expect("the agent is created");
    agent["id"].as_str().expect("an agent id").to_string()
}

async fn on_thread<T: Send + 'static>(
    host: &Arc<AgentHost>,
    work: impl FnOnce(Arc<AgentHost>) -> Result<T, AgentError> + Send + 'static,
) -> T {
    host.run(move |host| async move { work(host) }).await.expect("the agent thread runs").expect("the step runs")
}

async fn update(host: &Arc<AgentHost>, id: &str, fields: Value) -> Result<Value, AgentError> {
    let mut input = Map::new();
    input.insert("agentId".into(), json!(id));
    input.extend(fields.as_object().cloned().unwrap_or_default());
    host.run(move |host| async move { codebot_agent_host::lifecycle::service::update(&host, input, None, true).await })
        .await
        .expect("the agent thread runs")
        .map(Value::Object)
}

/// The agent's id, main thread, provider and model, and the provider sessions of its main thread.
fn identity(host: &Arc<AgentHost>, id: &str) -> (Value, Vec<(String, String, String)>) {
    let store = host.store().expect("the store");
    let agent = store.get(id).expect("the agent");
    let thread_id = agent["threadId"].as_str().unwrap_or_default().to_string();
    let rows = store
        .database()
        .with(|db| codebot_db::thread_misc::ProviderSessions::new(db).list(&thread_id))
        .expect("the sessions");
    let sessions = rows
        .iter()
        .map(|row| {
            (
                row["provider"].as_str().unwrap_or_default().to_string(),
                row["externalSessionId"].as_str().unwrap_or_default().to_string(),
                row["state"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    (json!({ "id": agent["id"], "threadId": agent["threadId"], "provider": agent["provider"], "model": agent["model"] }), sessions)
}

fn owned(rows: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
    rows.iter().map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())).collect()
}

fn errors(events: &Mutex<Vec<Value>>) -> Vec<Value> {
    lock(events).iter().filter(|event| event["type"] == json!("error")).cloned().collect()
}

/// The codes of the `error` events so far.
fn error_codes(events: &Mutex<Vec<Value>>) -> Vec<String> {
    errors(events).iter().map(|event| event["code"].as_str().unwrap_or_default().to_string()).collect()
}

/// `work`, or a failure when it takes more than 10 s (a stalled agent thread fails the test instead of hanging it).
async fn within<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), work).await.unwrap_or_else(|_| panic!("timed out: {what}"))
}

fn count(events: &Mutex<Vec<Value>>, kind: &str) -> usize {
    lock(events).iter().filter(|event| event["type"] == json!(kind)).count()
}

/// The thread of `id`, with a turn that runs (`turn_id`) in the store.
async fn start_turn(host: &Arc<AgentHost>, id: &str, thread_id: &str, turn_id: &str) {
    let (id, thread_id, turn_id) = (id.to_string(), thread_id.to_string(), turn_id.to_string());
    on_thread(host, move |host| {
        let message = json!({
            "commandId": format!("conversation:thread.message-appended:{turn_id}"),
            "agentId": id,
            "threadId": thread_id,
            "activeTurnId": turn_id,
            "message": { "id": format!("user-{turn_id}"), "turnId": turn_id, "author": "user", "source": "user", "text": "Work on it", "createdAt": "2026-01-01T00:00:00.000Z", "status": "completed" },
            "eventType": "thread.message-appended",
        });
        host.store()?.database().with(|db| codebot_db::conversation_writer::append_conversation_message(db, &message))
    })
    .await;
}

/// The running turn of `id` ended (the store forgets it).
async fn end_turn(host: &Arc<AgentHost>, id: &str, thread_id: &str) {
    let (id, thread_id) = (id.to_string(), thread_id.to_string());
    on_thread(host, move |host| {
        host.store()?.database().with(|db| {
            db.connection()
                .execute(
                    "UPDATE projection_threads SET active_turn_id = NULL WHERE thread_id = ? AND agent_id = ?",
                    [thread_id.as_str(), id.as_str()],
                )
                .map(drop)
                .map_err(Into::into)
        })
    })
    .await;
}

/// Waits (up to 10 s) until `done` holds, letting the agent thread work.
async fn wait_until(host: &Arc<AgentHost>, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting: {what}");
        assert!(tokio::time::timeout(left, flush(host)).await.is_ok(), "the agent thread stalled while waiting: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Before, the own process of a "Workspace only" agent ran on with the old sign-in after its provider was signed out.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_own_process_of_an_agent_ends_when_its_provider_is_signed_out() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let factory = Factory { scripted: codebot_agent_host::providers::drivers::BUILT_IN_PROVIDERS.map(String::from).to_vec(), ..Factory::default() };
    let world = open(folder.path(), factory, Lookup::default(), Vec::new());
    let host = &world.host;
    let id = create_agent(host, "own").await;
    let agent = json!({ "id": id, "provider": "kimi", "model": "kimi-k2", "access": "workspace", "workspacePath": folder.path() });
    let own_process = async || {
        let agent = agent.clone();
        let started = host.run(|host| async move { host.providers().ensure_agent_client(&agent).await.map(drop) }).await;
        started.expect("the agent thread runs").unwrap_or_else(|error| panic!("the own process starts: {}", error.message()));
        assert!(host.providers().runs_on_own_process(&id));
    };
    let signed_out = |out: bool| world.factory.signed_out.store(out, Ordering::SeqCst);

    start_provider(host, "kimi").await;
    own_process().await;
    signed_out(true);
    let _ = host.run(|host| async move { host.providers().refresh_providers(false).await.map(drop) }).await.expect("run");
    assert!(!host.providers().runs_on_own_process(&id), "Refresh found the sign-out");
    assert_eq!(world.factory.running(), 0);

    signed_out(false);
    let _ = host.run(|host| async move { host.providers().refresh_provider("kimi").await.map(drop) }).await.expect("run");
    own_process().await;
    signed_out(true);
    host.run(|host| async move { host.providers().provider_key_changed("kimi").await }).await.expect("run");
    assert!(!host.providers().runs_on_own_process(&id), "the key is gone");
    assert_eq!(world.factory.running(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_sign_out_that_a_second_check_finds_ends_the_provider() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let factory = Factory { scripted: codebot_agent_host::providers::drivers::BUILT_IN_PROVIDERS.map(String::from).to_vec(), ..Factory::default() };
    let world = open(folder.path(), factory, Lookup::default(), Vec::new());
    let host = &world.host;
    start_provider(host, "kimi").await;
    let running = || lock(&world.factory.scripts).iter().filter(|client| client.provider == "kimi" && client.running()).count();
    let kept = || (world.factory.made("kimi"), running()) == (1, 1);
    let refresh = async |checks: &[Check]| {
        lock(&world.factory.checks).extend(checks.iter().copied());
        let _ = host.run(|host| async move { host.providers().refresh_providers(false).await.map(drop) }).await.expect("run");
    };

    refresh(&[Check::Failed]).await;
    assert!(kept(), "a failed check");
    refresh(&[Check::SignedOut]).await;
    assert!(kept(), "the second check finds the sign-in");
    refresh(&[Check::SignedOut, Check::Failed]).await;
    assert!(kept(), "the second check fails");
    refresh(&[Check::SignedOut, Check::SignedOut, Check::SignedOut]).await;
    assert_eq!(running(), 0, "both checks find no sign-in");
}

/// Before, the own processes of all agents started one after the other, so one that never answered held back the others.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_own_processes_of_two_agents_start_at_the_same_time() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let gate = Arc::new(Semaphore::new(1));
    let factory = Factory {
        scripted: codebot_agent_host::providers::drivers::BUILT_IN_PROVIDERS.map(String::from).to_vec(),
        gated: HashMap::from([("kimi".to_string(), Arc::clone(&gate))]),
        ..Factory::default()
    };
    let world = open(folder.path(), factory, Lookup::default(), Vec::new());
    let host = &world.host;
    start_provider(host, "kimi").await;
    let mut starts = Vec::new();
    let mut ids = Vec::new();
    for name in ["one", "two"] {
        let id = create_agent(host, name).await;
        let agent = json!({ "id": id, "provider": "kimi", "model": "kimi-k2", "access": "workspace", "workspacePath": folder.path() });
        let started = host.clone();
        starts.push(tokio::spawn(async move {
            started.run(|host| async move { host.providers().ensure_agent_client(&agent).await.map(drop) }).await
        }));
        ids.push(id);
    }
    wait_until(host, "both own processes", || world.factory.made("kimi") == 3).await;
    assert!(ids.iter().all(|id| host.providers().runs_on_own_process(id)), "a process that starts counts");
    let ends = host.clone();
    let first = ids[0].clone();
    let end = tokio::spawn(async move { ends.run(move |host| async move { host.providers().stop_agent_process(&first).await }).await });
    flush(host).await;
    assert!(!end.is_finished(), "the end of a process waits for its start");

    gate.add_permits(2);
    for start in starts {
        within("the start", start).await.unwrap().expect("the agent thread runs").unwrap_or_else(|error| panic!("{}", error.message()));
    }
    within("the end", end).await.unwrap().expect("the agent thread runs").unwrap_or_else(|error| panic!("{}", error.message()));
    assert_eq!(ids.iter().map(|id| host.providers().runs_on_own_process(id)).collect::<Vec<_>>(), [false, true]);
    assert_eq!(world.factory.running(), 2);
}

// ---------- 1: a real switch to Kimi through the ACP facade ----------

/// The fake Kimi CLI: the fake ACP agent, copied to `folder` with the run permission (Node runs it).
#[cfg(unix)]
fn fake_kimi(folder: &Path) -> Option<std::path::PathBuf> {
    fake_cli(folder, "kimi")
}

/// The fake ACP agent as the CLI `name`.
#[cfg(unix)]
fn fake_cli(folder: &Path, name: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let node = std::process::Command::new("node").arg("--version").output();
    if !node.is_ok_and(|output| output.status.success()) {
        eprintln!("SKIPPED: the fake Kimi CLI needs Node on PATH.");
        return None;
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fake-acp-agent.cjs");
    let target = folder.join(name);
    std::fs::copy(source, &target).expect("copy the fake agent");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).expect("make it runnable");
    Some(target)
}

#[cfg(unix)]
fn logged(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log).unwrap_or_default().lines().map(str::to_string).collect()
}

/// With the accounts folder set (as in the app), the status of an available provider is read without a deadlock: the
/// account rows read the runtime state, so they must not run while `status()` holds it (0.80.161 hung at startup).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_of_an_available_provider_reads_with_the_accounts_folder_set() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let Some(cursor) = fake_cli(folder.path(), "cursor-agent") else { return };
    let lookup = Lookup { paths: HashMap::from([("cursor".to_string(), cursor.to_string_lossy().into_owned())]), ..Lookup::default() };
    let environment = vec![("FAKE_MODELS".to_string(), "composer-2".to_string())];
    let world = open(folder.path(), Factory::default(), lookup, environment);
    let host = Arc::clone(&world.host);
    host.providers().set_accounts_folder(&folder.path().join("userData"));
    let started = tokio::time::timeout(std::time::Duration::from_secs(30), start_provider(&host, "cursor")).await;
    assert!(started.is_ok(), "the provider starts without a deadlock");
    flush(&host).await;
    let providers = Arc::clone(&host);
    let status = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tokio::task::spawn_blocking(move || providers.providers().status()),
    )
    .await
    .expect("status() answers without a deadlock")
    .expect("the status read runs");
    let row = status["providers"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == json!("cursor")).cloned())
        .expect("a Cursor row");
    assert_eq!(row["state"], json!("available"), "Cursor is ready: {row}");
    host.run(|host| async move {
        for client in host.providers().dispose() {
            client.client.stop().await;
        }
    })
    .await
    .expect("the agent thread runs");
}

/// Cursor started as `cursor-agent acp`: the provider is ready, lists the CLI's models, and a turn answers.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_starts_behind_the_acp_facade_and_lists_its_models() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let Some(cursor) = fake_cli(folder.path(), "cursor-agent") else { return };
    let log = folder.path().join("cursor.log");
    let lookup = Lookup { paths: HashMap::from([("cursor".to_string(), cursor.to_string_lossy().into_owned())]), ..Lookup::default() };
    let environment = vec![
        ("FAKE_LOG".to_string(), log.to_string_lossy().into_owned()),
        ("FAKE_MODELS".to_string(), "composer-2,gpt-5".to_string()),
    ];
    let world = open(folder.path(), Factory::default(), lookup, environment);
    let host = Arc::clone(&world.host);
    start_provider(&host, "cursor").await;
    flush(&host).await;
    assert_eq!(errors(&world.events), Vec::<Value>::new(), "Cursor starts without an error event");
    let seen = logged(&log);
    assert!(seen.first().is_some_and(|first| first == "initialize"), "the facade starts with initialize: {seen:?}");
    assert!(seen.iter().any(|method| method == "session/new"), "the facade discovered the models: {seen:?}");
    let row = host.providers().status()["providers"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == json!("cursor")).cloned())
        .expect("a Cursor row");
    assert_eq!(row["state"], json!("available"), "Cursor is ready: {row}");
    let models: Vec<String> = host
        .providers()
        .list_models()
        .iter()
        .filter(|model| model["provider"] == json!("cursor"))
        .filter_map(|model| model["id"].as_str().map(str::to_string))
        .collect();
    assert!(models.contains(&"composer-2".to_string()), "Cursor's models are in the list: {models:?}");
    host.run(|host| async move {
        for client in host.providers().dispose() {
            client.client.stop().await;
        }
    })
    .await
    .expect("the agent thread runs");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_to_kimi_runs_the_kimi_cli_behind_the_acp_facade_and_keeps_the_thread() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let Some(kimi) = fake_kimi(folder.path()) else { return };
    let log = folder.path().join("kimi.log");
    let factory = Factory { scripted: vec!["codex".into()], ..Factory::default() };
    let lookup = Lookup { paths: HashMap::from([("kimi".to_string(), kimi.to_string_lossy().into_owned())]), ..Lookup::default() };
    let world = open(folder.path(), factory, lookup, vec![("FAKE_LOG".into(), log.to_string_lossy().into_owned())]);
    let host = Arc::clone(&world.host);
    start_provider(&host, "codex").await;
    start_provider(&host, "kimi").await;
    flush(&host).await;
    assert_eq!(errors(&world.events), Vec::<Value>::new(), "the providers start without an error event");

    // The Kimi CLI ran as `kimi acp` behind the facade: it was initialized, and its models are listed.
    let seen = logged(&log);
    assert!(seen.first().is_some_and(|first| first == "initialize"), "the facade starts with initialize: {seen:?}");
    assert!(seen.iter().any(|method| method == "session/new"), "the facade discovered the models: {seen:?}");
    let kimi_row = host.providers().status()["providers"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == json!("kimi")).cloned())
        .expect("a Kimi row");
    assert_eq!(kimi_row["state"], json!("available"), "Kimi is ready: {kimi_row}");
    let models: Vec<String> = host
        .providers()
        .list_models()
        .iter()
        .filter(|model| model["provider"] == json!("kimi"))
        .filter_map(|model| model["id"].as_str().map(str::to_string))
        .collect();
    assert!(models.contains(&"kimi-k3".to_string()), "the facade's models are in the list: {models:?}");

    let id = create_agent(&host, "a1").await;
    let thread_id = {
        let id = id.clone();
        on_thread(&host, move |host| host.store()?.ensure_thread_id(&id)).await
    };
    {
        let id = id.clone();
        on_thread(&host, move |host| host.store()?.bind_provider_session(&id, "codex", "codex-thread-1")).await;
    }

    // Codex to Kimi: the same agent and thread; the Codex session stays, inactive.
    update(&host, &id, json!({ "provider": "kimi", "model": "kimi-k3" })).await.expect("the switch to Kimi");
    let (agent, sessions) = identity(&host, &id);
    assert_eq!(agent, json!({ "id": id, "threadId": thread_id, "provider": "kimi", "model": "kimi-k3" }));
    assert_eq!(sessions, owned(&[("codex", "codex-thread-1", "inactive")]));
    {
        let id = id.clone();
        on_thread(&host, move |host| host.store()?.bind_provider_session(&id, "kimi", "fake-session-9")).await;
    }

    // The Kimi process dies: the runtime starts a new one through the facade; the agent does not change.
    let pids = std::process::Command::new("pgrep").args(["-f", &kimi.to_string_lossy()]).output().expect("pgrep");
    let pids = String::from_utf8_lossy(&pids.stdout).split_whitespace().map(str::to_string).collect::<Vec<_>>();
    assert!(!pids.is_empty(), "the fake Kimi CLI runs");
    let before = world.factory.made("kimi");
    for pid in &pids {
        let _ = std::process::Command::new("kill").args(["-9", pid]).status();
    }
    let factory = Arc::clone(&world.factory);
    wait_until(&host, "the runtime starts Kimi again", || factory.made("kimi") > before).await;
    let (agent, sessions) = identity(&host, &id);
    assert_eq!(agent, json!({ "id": id, "threadId": thread_id, "provider": "kimi", "model": "kimi-k3" }));
    assert_eq!(sessions, owned(&[("codex", "codex-thread-1", "inactive"), ("kimi", "fake-session-9", "active")]));

    // Kimi to Codex: the same thread; both sessions stay, inactive.
    start_provider(&host, "kimi").await;
    update(&host, &id, json!({ "provider": "codex", "model": "gpt-6-luna" })).await.expect("the switch back");
    let (agent, sessions) = identity(&host, &id);
    assert_eq!(agent, json!({ "id": id, "threadId": thread_id, "provider": "codex", "model": "gpt-6-luna" }));
    assert_eq!(sessions, owned(&[("codex", "codex-thread-1", "inactive"), ("kimi", "fake-session-9", "inactive")]));
    assert_eq!(error_codes(&world.events), ["kimi_exited"], "the only error event is the exit of the killed CLI");

    // The app stops: the facade closes and its CLI ends.
    host.run(|host| async move {
        for client in host.providers().dispose() {
            client.client.stop().await;
        }
    })
    .await
    .expect("the agent thread runs");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = std::process::Command::new("pgrep").args(["-f", &kimi.to_string_lossy()]).output().expect("pgrep");
        if left.stdout.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "the fake Kimi CLI ends when the providers stop");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---------- 2: the host's provider hooks ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_hooks_answer_from_the_agents_and_act_on_them() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    let factory = Factory { scripted: vec!["codex".into(), "claude".into()], ..Factory::default() };
    let world = open(folder.path(), factory, Lookup::default(), Vec::new());
    let host = Arc::clone(&world.host);
    start_provider(&host, "codex").await;
    let hooks = HostProviderHooks::new(Arc::downgrade(&host));
    let a1 = create_agent(&host, "a1").await;
    let a2 = create_agent(&host, "a2").await;
    flush(&host).await;

    // Who uses which provider; the shared root of the store.
    assert!(hooks.is_provider_assigned("codex"), "the new agents use Codex");
    assert!(!hooks.is_provider_assigned("kimi"));
    assert!(!hooks.is_stopping());
    assert_eq!(hooks.shared_root(), host.store().expect("the store").shared_root().to_path_buf());
    assert!(!hooks.shared_root().as_os_str().is_empty());

    // Idle agents: nothing is busy.
    assert!(!hooks.is_agent_busy(&a1));
    assert!(!hooks.is_provider_busy("codex"));
    assert_eq!(hooks.is_provider_busy_apart_from("codex", &a1), Some(false));

    // a1 runs a turn (the conversation has its working snapshot): a1 and Codex are busy, apart from a1 they are not.
    let thread_1 = {
        let id = a1.clone();
        on_thread(&host, move |host| host.store()?.ensure_thread_id(&id)).await
    };
    start_turn(&host, &a1, &thread_1, "turn-1").await;
    {
        let id = a1.clone();
        on_thread(&host, move |host| codebot_agent_host::conversation::read(&host, &id).map(drop)).await;
    }
    assert!(hooks.is_agent_busy(&a1), "an agent with a running turn is busy");
    assert!(!hooks.is_agent_busy(&a2));
    assert!(hooks.is_provider_busy("codex"), "its provider is busy");
    assert!(!hooks.is_provider_busy("claude"));
    assert_eq!(hooks.is_provider_busy_apart_from("codex", &a1), Some(false), "no other agent of Codex works");
    assert_eq!(hooks.is_provider_busy_apart_from("codex", &a2), Some(true), "a1 works apart from a2");

    // `onProvidersUnready` sends the runtime snapshot only while a limit holds an agent.
    let snapshots = count(&world.events, "runtime-snapshot");
    hooks.on_providers_unready();
    flush(&host).await;
    assert_eq!(count(&world.events, "runtime-snapshot"), snapshots, "no held agent: no snapshot");
    {
        let id = a2.clone();
        host.run(move |host| async move { host.usage_limits().reached(&id, Some(FAR_RESET), None) })
            .await
            .expect("the agent thread runs");
    }
    flush(&host).await;
    assert!(!host.usage_limits().may_drain(&a2), "the limit holds a2");
    let snapshots = count(&world.events, "runtime-snapshot");
    hooks.on_providers_unready();
    flush(&host).await;
    assert_eq!(count(&world.events, "runtime-snapshot"), snapshots + 1, "a held agent: one snapshot");

    // `clearLoadedThreads`: the thread registry forgets which client has each thread loaded (the next turn resumes
    // the thread); the running turn of the conversation stays.
    let loaded_client = |host: &Arc<AgentHost>, thread: &str| {
        let thread = thread.to_string();
        host.conversation()
            .with(host, move |runtime| runtime.registry.loaded_client_for(&thread).map(str::to_string))
            .expect("the conversation is open")
    };
    host.conversation()
        .with(&host, |runtime| runtime.registry.mark_thread_loaded(&thread_1, "client-1"))
        .expect("the conversation is open");
    assert_eq!(loaded_client(&host, &thread_1).as_deref(), Some("client-1"));
    hooks.clear_loaded_threads();
    assert_eq!(loaded_client(&host, &thread_1), None, "the loaded threads are gone");
    assert!(hooks.is_agent_busy(&a1), "the running turn stays");

    // A queued message for a1 (busy, so no drain starts it): `onProviderHeld` and `onProviderResumed` send the queue
    // of every agent of the provider that has queued deliveries, and of no other agent.
    {
        let id = a1.clone();
        on_thread(&host, move |host| {
            host.mailbox().with(|store| {
                store.enqueue_now(codebot_agent_host::mailbox::ops::EnqueueInput {
                    sender: json!({ "kind": "user" }),
                    recipient_agent_ids: vec![id],
                    text: "Queued while busy".into(),
                    ..Default::default()
                })
            })
        })
        .await;
    }
    flush(&host).await;
    let queues = |agent: &str| {
        lock(&world.events)
            .iter()
            .filter(|event| event["type"] == json!("queue-changed") && event["snapshot"]["agentId"] == json!(agent))
            .count()
    };
    let (queued_a1, queued_a2) = (queues(&a1), queues(&a2));
    hooks.on_provider_held("codex");
    flush(&host).await;
    assert_eq!((queues(&a1), queues(&a2)), (queued_a1 + 1, queued_a2), "a held provider sends a1's queue");
    hooks.on_provider_held("claude");
    flush(&host).await;
    assert_eq!((queues(&a1), queues(&a2)), (queued_a1 + 1, queued_a2), "another provider sends no queue");
    hooks.on_provider_resumed("codex");
    flush(&host).await;
    assert_eq!((queues(&a1), queues(&a2)), (queued_a1 + 2, queued_a2), "a resumed provider sends a1's queue");

    // `onProvidersReady` settles the deliveries and drains every queue without an error.
    let ready = hooks.on_providers_ready().await;
    assert_eq!(ready, Ok(()));
    hooks.on_accounts_changed();
    flush(&host).await;
    assert_eq!(errors(&world.events), Vec::<Value>::new(), "the hooks run without an error event");

    // The provider's process ends (`onProviderLost`): the runtime starts it again; the agents keep their providers.
    let before = world.factory.made("codex");
    world.factory.crash("codex");
    let factory = Arc::clone(&world.factory);
    wait_until(&host, "the runtime starts Codex again", || factory.made("codex") > before).await;
    assert_eq!(identity(&host, &a1).0["provider"], json!("codex"));
    assert_eq!(identity(&host, &a2).0["provider"], json!("codex"));
    assert_eq!(error_codes(&world.events), ["codex_exited"], "the lost provider's exit is the only error event");

    // A gone host: the hooks answer as for an empty service.
    let orphan = HostProviderHooks::new(std::sync::Weak::new());
    assert!(!orphan.is_provider_busy("codex"));
    assert_eq!(orphan.is_provider_busy_apart_from("codex", &a1), None);
    assert_eq!(orphan.on_providers_ready().await, Ok(()));
}

// ---------- 4: a queued switch whose provider start waits ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_switch_waiting_for_its_provider_does_not_stall_the_agent_thread() {
    let folder = tempfile::tempdir().expect("a temporary folder");
    // Claude's first start goes through; the next one waits for the test.
    let gate = Arc::new(Semaphore::new(1));
    let factory = Factory {
        scripted: vec!["codex".into(), "claude".into()],
        gated: HashMap::from([("claude".to_string(), Arc::clone(&gate))]),
        ..Factory::default()
    };
    let world = open(folder.path(), factory, Lookup::default(), Vec::new());
    let host = Arc::clone(&world.host);
    start_provider(&host, "codex").await;
    let id = create_agent(&host, "a1").await;
    let other = create_agent(&host, "a2").await;
    let thread_id = {
        let id = id.clone();
        on_thread(&host, move |host| host.store()?.ensure_thread_id(&id)).await
    };
    {
        let id = id.clone();
        on_thread(&host, move |host| host.store()?.bind_provider_session(&id, "codex", "codex-thread-1")).await;
    }

    // A busy agent queues its switch to Claude (the queue starts Claude first).
    start_turn(&host, &id, &thread_id, "turn-1").await;
    let queued = within("the queued update", update(&host, &id, json!({ "provider": "claude", "model": "claude-sonnet-5" })))
        .await
        .expect("queued");
    assert_eq!(queued["pendingRuntime"]["provider"], json!("claude"));
    assert_eq!(world.factory.made("claude"), 1);

    // Claude's process ends; its new start waits.
    world.factory.crash("claude");
    let factory = Arc::clone(&world.factory);
    wait_until(&host, "the runtime starts Claude again", || factory.made("claude") == 2).await;

    // The turn ends; the drain hook follows the queued switch, which waits for Claude.
    end_turn(&host, &id, &thread_id).await;
    let started = {
        let id = id.clone();
        within(
            "the drain hook",
            host.run(move |host| async move { codebot_agent_host::engine_routes::limits::start_pending_runtime(&host, &id) }),
        )
        .await
        .expect("the agent thread runs")
    };
    assert!(started, "the queued switch is due");
    flush(&host).await;

    // While Claude's `initialize` waits, the agent thread answers other work at once.
    let limit = Duration::from_secs(5);
    let started_at = Instant::now();
    let listed = tokio::time::timeout(limit, host.run(|host| async move { host.store().map(|store| store.list().len()) }))
        .await
        .expect("the agent list answers while the switch waits")
        .expect("the agent thread runs")
        .expect("the store");
    assert_eq!(listed, 2);
    let renamed = tokio::time::timeout(limit, update(&host, &other, json!({ "name": "Renamed meanwhile" })))
        .await
        .expect("another agent's update answers while the switch waits")
        .expect("the update");
    assert_eq!(renamed["name"], json!("Renamed meanwhile"));
    let status = tokio::time::timeout(limit, host.run(|host| async move { host.providers().status() }))
        .await
        .expect("the provider status answers while the switch waits")
        .expect("the agent thread runs");
    assert!(status["providers"].is_array());
    assert!(started_at.elapsed() < limit, "the other work did not wait for the switch");
    let (agent, sessions) = identity(&host, &id);
    assert_eq!(agent["provider"], json!("codex"), "the switch has not happened yet");
    assert_eq!(sessions, owned(&[("codex", "codex-thread-1", "active")]));
    let stored = host.store().expect("the store").get(&id).expect("the agent");
    assert_eq!(stored["pendingRuntime"]["provider"], json!("claude"), "the switch still waits");

    // Claude's start goes on: the switch ends on the same thread.
    gate.add_permits(1);
    let store_host = Arc::clone(&host);
    let switched_id = id.clone();
    wait_until(&host, "the queued switch ends", move || {
        store_host
            .store()
            .ok()
            .and_then(|store| store.get(&switched_id))
            .is_some_and(|agent| agent["provider"] == json!("claude") && agent.get("pendingRuntime").is_none_or(Value::is_null))
    })
    .await;
    let (agent, sessions) = identity(&host, &id);
    assert_eq!(agent, json!({ "id": id, "threadId": thread_id, "provider": "claude", "model": "claude-sonnet-5" }));
    assert_eq!(sessions, owned(&[("codex", "codex-thread-1", "inactive")]));
    assert_eq!(error_codes(&world.events), ["claude_exited"], "the only error event is Claude's exit");
}

// ---------- 4: the app's tools through the MCP bridge ----------

/// The next event of the facade client within 10 s that `pick` takes.
#[cfg(unix)]
async fn next_event<T>(
    events: &mut mpsc::UnboundedReceiver<RuntimeEvent>,
    what: &str,
    mut pick: impl FnMut(RuntimeEvent) -> Option<T>,
) -> T {
    loop {
        let event = within(what, events.recv()).await.unwrap_or_else(|| panic!("the stream ended: {what}"));
        if let Some(found) = pick(event) {
            return found;
        }
    }
}

/// A facade agent calls an app tool through the CodeBot MCP bridge: `thread/start` gives the agent the bridge server
/// of its dynamic tools, the call comes to the app as an `item/tool/call` request (with the bridge's detach time),
/// and the app's answer goes back to the agent (`RustAcpFacadeClient#prepare`, `#callTool`, `#toolRequests`).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_facade_agent_calls_the_apps_tools_through_the_mcp_bridge() {
    use codebot_agent_host::providers::acp_client::{AcpFacadeRuntimeClient, FacadeSpec};
    let folder = tempfile::tempdir().expect("a temporary folder");
    let Some(agent) = fake_kimi(folder.path()) else { return };
    let cwd = folder.path().to_string_lossy().into_owned();
    let client = AcpFacadeRuntimeClient::new(FacadeSpec {
        provider: "kimi".into(),
        label: "kimi".into(),
        flavor: "kimi".into(),
        executable: agent.to_string_lossy().into_owned(),
        args: vec!["acp".into()],
        env: vec![("FAKE_TOOL".into(), "echo".into())],
        discovery_cwd: cwd.clone(),
        request_timeout: Duration::from_secs(10),
        turn_stall: None,
        allow_no_models: false,
        no_models_when_signed_out: false,
        sign_in_message: String::new(),
        // No Kimi account readers: nothing reads the real home folder.
        kimi: None,
        authenticate: None,
        profile_generation: false,
        antigravity: None,
        tool_gate: codebot_agent_host::tools::default_gate(),
        confine: None,
        own_mcp_server_names: None,
        extras: codebot_agent_host::providers::acp_client::SpecExtras::default(),
    });
    client.start().expect("the fake agent starts");
    let mut events = client.take_events().expect("the event stream");
    let info = json!({ "clientInfo": { "name": "codebot", "title": "CodeBot", "version": "0.1.0" } });
    within("initialize", client.request("initialize", info, None)).await.expect("initialize");
    let tools = json!([{
        "type": "namespace",
        "name": "codebot",
        "description": "CodeBot tools.",
        "tools": [{ "type": "function", "name": "echo", "description": "Says it back.", "inputSchema": { "type": "object" } }],
    }]);
    let started = within("thread/start", client.request("thread/start", json!({ "cwd": cwd, "dynamicTools": tools }), None))
        .await
        .expect("the thread starts");
    let thread = started["thread"]["id"].as_str().expect("a thread id").to_string();
    let input = json!([{ "type": "text", "text": "Use the tool.", "text_elements": [] }]);
    within("turn/start", client.request("turn/start", json!({ "threadId": thread, "input": input }), None))
        .await
        .expect("the turn starts");

    let (id, params) = next_event(&mut events, "the tool request", |event| match event {
        RuntimeEvent::Request { id, method, params } if method == "item/tool/call" => Some((id, params)),
        _ => None,
    })
    .await;
    assert_eq!(params["threadId"], json!(thread));
    assert_eq!((params["namespace"].clone(), params["tool"].clone()), (json!("codebot"), json!("echo")));
    assert_eq!(params["arguments"], json!({ "text": "from the agent" }));
    assert!(params["turnId"].as_str().is_some_and(|turn| !turn.is_empty()) && params["callId"].is_string());
    let options = client.take_request_options(&id);
    assert_eq!((options.detach_after_ms, options.subagent), (Some(45_000), false), "no progress token: it detaches");
    assert_eq!(client.take_request_options(&id), Default::default(), "the options are read once");
    client.respond(&id, json!({ "success": true, "contentItems": [{ "type": "inputText", "text": "echoed" }] }));

    next_event(&mut events, "the agent's answer with the tool's text", |event| match event {
        RuntimeEvent::Notification { params, .. } if params.to_string().contains("Tool said: echoed") => Some(()),
        _ => None,
    })
    .await;
    within("stop", client.stop()).await;
}

/// A Grok agent starts on the facade: `authenticate` with the cached token (the agent lists it), then model discovery,
/// a thread and a turn that answers (`GrokAgentClient`).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grok_agent_authenticates_starts_a_thread_and_answers_a_turn() {
    use codebot_agent_host::providers::acp_client::{AcpFacadeRuntimeClient, FacadeSpec};
    let folder = tempfile::tempdir().expect("a temporary folder");
    let Some(agent) = fake_kimi(folder.path()) else {
        return;
    };
    let log = folder.path().join("grok.log");
    let cwd = folder.path().to_string_lossy().into_owned();
    let client = AcpFacadeRuntimeClient::new(FacadeSpec {
        provider: "grok".into(),
        label: "Grok".into(),
        flavor: "grok".into(),
        executable: agent.to_string_lossy().into_owned(),
        args: vec![],
        env: vec![
            ("FAKE_AUTH".into(), "cached_token".into()),
            ("FAKE_MODELS".into(), "grok-4,grok-4-fast".into()),
            ("FAKE_LOG".into(), log.to_string_lossy().into_owned()),
        ],
        discovery_cwd: cwd.clone(),
        request_timeout: Duration::from_secs(10),
        turn_stall: None,
        allow_no_models: false,
        no_models_when_signed_out: false,
        sign_in_message: String::new(),
        kimi: None,
        authenticate: Some("cached_token".into()),
        profile_generation: false,
        antigravity: None,
        tool_gate: codebot_agent_host::tools::default_gate(),
        confine: None,
        own_mcp_server_names: None,
        extras: codebot_agent_host::providers::acp_client::SpecExtras::default(),
    });
    client.start().expect("the fake agent starts");
    let mut events = client.take_events().expect("the event stream");
    let info =
        json!({ "clientInfo": { "name": "codebot", "title": "CodeBot", "version": "0.1.0" } });
    within("initialize", client.request("initialize", info, None))
        .await
        .expect("initialize");
    let models = within("model/list", client.request("model/list", json!({}), None))
        .await
        .expect("models");
    assert!(models.to_string().contains("grok-4-fast"), "{models}");
    let started = within(
        "thread/start",
        client.request("thread/start", json!({ "cwd": cwd }), None),
    )
    .await
    .expect("the thread starts");
    let thread = started["thread"]["id"]
        .as_str()
        .expect("a thread id")
        .to_string();
    let input = json!([{ "type": "text", "text": "Hello", "text_elements": [] }]);
    within(
        "turn/start",
        client.request(
            "turn/start",
            json!({ "threadId": thread, "input": input }),
            None,
        ),
    )
    .await
    .expect("the turn starts");
    next_event(&mut events, "the answer", |event| match event {
        RuntimeEvent::Notification { params, .. } if params.to_string().contains("Done.") => {
            Some(())
        }
        _ => None,
    })
    .await;
    assert!(
        logged(&log).iter().any(|method| method == "authenticate"),
        "{:?}",
        logged(&log)
    );
    within("stop", client.stop()).await;
}
