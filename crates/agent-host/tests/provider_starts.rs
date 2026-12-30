//! The starts of a provider's CLI (`providers/runtime.rs`, `providers/runtime/cli_update.rs`) with scripted clients: a
//! new version that does not start leaves the version before in use, and OpenCode gets more time while it still loads.
use async_trait::async_trait;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::runtime::{CliLookup, ProviderRuntimeOptions};
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext, ProviderHooks};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The CLI of the app: the file name of its folder is its version.
struct AppCopy;

impl CliLookup for AppCopy {
    fn choose(
        &self,
        cli_provider: &str,
        bundled: Option<String>,
        _prefer_installed: bool,
        _installed_chosen: bool,
    ) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        let choice = bundled
            .map(|executable| {
                let folder = Path::new(&executable).parent().and_then(Path::file_name);
                let version = folder.unwrap_or_default().to_string_lossy().into_owned();
                CliInfo { executable, version, source: CliSource::Managed, launch_path: None, incomplete: false }
            })
            .ok_or_else(|| CliError { message: format!("No {cli_provider} CLI."), code: "missing" });
        Box::pin(async move { choice.map(|cli| InstalledFirstChoice { cli, passed_over: None }) })
    }
}

/// What the scripted CLIs do: the failures of `initialize`, by version, one for each start (the last one stays).
#[derive(Default)]
struct Script {
    failures: Mutex<HashMap<String, Vec<ClientFailure>>>,
    background: AtomicBool,
    loading: AtomicBool,
    started: Mutex<Vec<String>>,
    providers: Mutex<Vec<String>>,
    running: Mutex<Vec<String>>,
}

struct Scripted {
    provider: String,
    version: String,
    script: Arc<Script>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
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
        lock(&self.script.started).push(self.version.clone());
        lock(&self.script.providers).push(self.provider.clone());
        lock(&self.script.running).push(self.version.clone());
        Ok(())
    }
    async fn request(&self, method: &str, _params: Value, _timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        match method {
            "initialize" => {
                while self.script.loading.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let mut failures = lock(&self.script.failures);
                match failures.get_mut(&self.version) {
                    Some(list) if !list.is_empty() => Err(list.remove(0)),
                    _ => Ok(json!({})),
                }
            }
            "account/read" => Ok(json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } })),
            "model/list" => Err(ClientFailure::Other("The scripted CLI lists no models.".into())),
            _ => Ok(json!({})),
        }
    }
    fn notify(&self, _method: &str, _params: Option<Value>) {}
    fn respond(&self, _id: &Value, _result: Value) {}
    fn respond_error(&self, _id: &Value, _code: i64, _message: &str, _data: Option<Value>) {}
    async fn stop(&self) {
        if self.running.swap(false, Ordering::SeqCst) {
            let mut running = lock(&self.script.running);
            if let Some(index) = running.iter().position(|version| *version == self.version) {
                running.remove(index);
            }
        }
    }
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.receiver).take()
    }
    fn runs_background_work(&self) -> bool {
        self.script.background.load(Ordering::SeqCst)
    }
}

struct Factory(Arc<Script>);

impl ClientFactory for Factory {
    fn create(
        &self,
        provider: &str,
        cli: &CliInfo,
        _request_timeout: Duration,
        _context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        let (_sender, receiver) = mpsc::unbounded_channel();
        Ok(Arc::new(Scripted {
            provider: provider.to_string(),
            version: cli.version.clone(),
            script: Arc::clone(&self.0),
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
        }))
    }
}

/// The folder of the CLIs: `bundled_executable` is the version in `current`.
struct Context {
    folder: PathBuf,
    current: Arc<Mutex<String>>,
}

fn executable(folder: &Path, version: &str) -> PathBuf {
    folder.join(version).join("cli")
}

impl ProviderContext for Context {
    fn bundled_executable(&self, _cli_provider: &str) -> Option<String> {
        let path = executable(&self.folder, &lock(&self.current));
        path.exists().then(|| path.display().to_string())
    }
}

/// Hooks that only say whether the provider works.
#[derive(Default)]
struct Work {
    busy: AtomicBool,
    held: Mutex<Vec<&'static str>>,
}

impl ProviderHooks for Work {
    fn is_provider_busy(&self, _provider: &str) -> bool {
        self.busy.load(Ordering::SeqCst)
    }
    fn on_provider_held(&self, _provider: &str) {
        lock(&self.held).push("held");
    }
    fn on_provider_resumed(&self, _provider: &str) {
        lock(&self.held).push("resumed");
    }
}

struct World {
    host: Arc<AgentHost>,
    script: Arc<Script>,
    current: Arc<Mutex<String>>,
    work: Arc<Work>,
    waits: Arc<AtomicUsize>,
    folder: tempfile::TempDir,
}

fn open(version: &str) -> World {
    let folder = tempfile::tempdir().expect("a folder");
    let services = AppServices::not_ready();
    let hooks = HostHooks { providers: ProviderRuntimeOptions::default(), ..HostHooks::default() };
    let host = AgentHost::with_hooks(
        AgentHostConfig {
            user_data: folder.path().join("userData"),
            home: folder.path().join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services,
        },
        hooks,
    );
    let script = Arc::new(Script::default());
    let current = Arc::new(Mutex::new(version.to_string()));
    let work = Arc::new(Work::default());
    host.providers().set_cli_lookup(Arc::new(AppCopy));
    host.providers().set_client_factory(Arc::new(Factory(Arc::clone(&script))));
    host.providers().set_context(Arc::new(Context { folder: folder.path().to_path_buf(), current: Arc::clone(&current) }));
    host.providers().set_hooks(work.clone());
    World { host, script, current, work, waits: Arc::default(), folder }
}

impl World {
    /// The files of a version: the download that comes before the update.
    fn download(&self, version: &str) {
        let path = executable(self.folder.path(), version);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folder of the version");
        std::fs::write(path, "cli").expect("the program");
    }

    async fn start(&self, provider: &'static str) -> bool {
        self.host
            .run(move |host| async move { host.providers().ensure_provider(provider).await })
            .await
            .expect("the agent thread runs")
            .is_ok()
    }

    /// The update as the installer asks for it: on an error the installer goes back to the version before.
    async fn update(&self, provider: &'static str, version: &'static str) -> Result<(), String> {
        self.update_until(provider, version, Box::pin(std::future::pending())).await
    }

    async fn update_until(
        &self,
        provider: &'static str,
        version: &'static str,
        cancelled: codebot_app_services::Cancelled,
    ) -> Result<(), String> {
        self.download(version);
        let before = lock(&self.current).clone();
        let (current, folder) = (Arc::clone(&self.current), self.folder.path().to_path_buf());
        let install: codebot_app_services::ProviderCliInstall = Box::new(move || {
            *lock(&current) = version.to_string();
            executable(&folder, version)
        });
        let waits = Arc::clone(&self.waits);
        let on_wait: Box<dyn Fn() + Send + Sync> = Box::new(move || {
            waits.fetch_add(1, Ordering::SeqCst);
        });
        let result = self
            .host
            .run(move |host| async move { host.providers().update_provider_cli(provider, install, cancelled, on_wait).await })
            .await
            .expect("the agent thread runs")
            .map_err(|error| error.message());
        if result.is_err() {
            *lock(&self.current) = before;
        }
        result
    }

    fn row(&self, provider: &str) -> Value {
        let status = self.host.providers().status();
        status["providers"].as_array().unwrap().iter().find(|row| row["id"] == provider).cloned().unwrap_or(Value::Null)
    }

    fn running(&self) -> Vec<String> {
        lock(&self.script.running).clone()
    }

    fn fails(&self, version: &str, failures: Vec<ClientFailure>) {
        lock(&self.script.failures).insert(version.to_string(), failures);
    }

    async fn until(&self, what: &str, done: impl Fn(&World) -> bool) {
        for _ in 0..400 {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out: {what}; {}", self.host.providers().status());
    }
}

fn broken() -> Vec<ClientFailure> {
    vec![ClientFailure::Other("The scripted CLI is broken.".into())]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_during_background_work_names_the_version_that_still_runs() {
    let world = open("1.0.0");
    world.download("1.0.0");
    assert!(world.start("claude").await);
    world.script.background.store(true, Ordering::SeqCst);
    world.update("claude", "2.0.0").await.expect("the update");
    assert_eq!(world.running(), ["1.0.0"]);
    assert_eq!(world.host.providers().running_clis(), [executable(world.folder.path(), "1.0.0")]);
}

const REFUSED: &str = "CodeBot could not update the ChatGPT CLI. The new version did not start.";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_version_that_does_not_start_leaves_the_version_before_in_use() {
    let world = open("1.0.0");
    world.download("1.0.0");
    assert!(world.start("codex").await);
    lock(&world.work.held).clear();
    world.fails("2.0.0", broken());
    let refused = world.update("codex", "2.0.0").await.unwrap_err();
    assert_eq!(refused, "CodeBot could not update the ChatGPT CLI. Try again.");
    assert_eq!(world.running(), ["1.0.0"]);
    let row = world.row("codex");
    assert_eq!((&row["state"], &row["version"]), (&json!("available"), &json!("1.0.0")), "{row}");
    world.update("codex", "2.1.0").await.expect("a version that starts");
    assert_eq!(world.running(), ["2.1.0"]);
    let row = world.row("codex");
    assert_eq!(
        (&row["state"], &row["version"], &row["message"], &row["connectionState"]),
        (&json!("available"), &json!("2.1.0"), &Value::Null, &Value::Null),
        "{row}"
    );
    assert_eq!(*lock(&world.work.held), ["held", "resumed", "held", "resumed"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_that_does_not_run_starts_with_its_new_version() {
    let world = open("1.0.0");
    assert!(!world.start("codex").await, "no CLI yet");
    world.update("codex", "1.0.0").await.expect("the first install");
    assert_eq!((&world.row("codex")["state"], &world.row("codex")["version"]), (&json!("available"), &json!("1.0.0")));
    let world = open("1.0.0");
    world.download("1.0.0");
    world.fails("2.0.0", vec![broken().remove(0), broken().remove(0)]);
    assert_eq!(world.update("codex", "2.0.0").await.unwrap_err(), REFUSED);
    assert_eq!(world.running(), Vec::<String>::new());
    assert_eq!(world.row("codex")["message"], REFUSED);
    assert!(world.start("codex").await, "the version before starts");
    assert_eq!(world.running(), ["1.0.0"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_waits_for_the_work_of_the_provider_and_can_be_cancelled() {
    let world = open("1.0.0");
    world.download("1.0.0");
    assert!(world.start("codex").await);
    world.work.busy.store(true, Ordering::SeqCst);
    let cancelled = Box::pin(tokio::time::sleep(Duration::from_millis(300)));
    world.update_until("codex", "2.0.0", cancelled).await.unwrap_err();
    assert_eq!((world.waits.load(Ordering::SeqCst), world.running()), (1, vec!["1.0.0".to_string()]));
    let update = world.update("codex", "2.0.0");
    let work = async {
        tokio::time::sleep(Duration::from_millis(1_300)).await;
        assert_eq!(world.running(), ["1.0.0"], "the update waits");
        world.work.busy.store(false, Ordering::SeqCst);
    };
    let (updated, ()) = tokio::join!(update, work);
    updated.expect("the update after the turn");
    assert_eq!((world.waits.load(Ordering::SeqCst), world.running()), (2, vec!["2.0.0".to_string()]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_of_the_custom_providers_waits_for_the_background_work_of_claude() {
    let world = open("1.0.0");
    world.download("1.0.0");
    assert!(world.start("claude").await);
    world.script.background.store(true, Ordering::SeqCst);
    let reload = || world.host.run(|host| async move { host.providers().reload_custom_provider_config("claude").await });
    assert_eq!(reload().await.expect("the agent thread runs"), "skipped-busy");
    assert_eq!(*lock(&world.script.started), ["1.0.0"], "no new process");
    world.script.background.store(false, Ordering::SeqCst);
    assert_eq!(reload().await.expect("the agent thread runs"), "restarted");
    assert_eq!(*lock(&world.script.started), ["1.0.0", "1.0.0"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_commands_of_claude_go_on_after_an_update() {
    let world = open("1.0.0");
    world.download("1.0.0");
    assert!(world.start("claude").await);
    world.script.background.store(true, Ordering::SeqCst);
    world.update("claude", "2.0.0").await.expect("the update");
    assert_eq!(*lock(&world.script.started), ["1.0.0", "2.0.0"], "the new version was tried");
    assert_eq!(world.running(), ["1.0.0"], "the process with the background command goes on");
    world.fails("3.0.0", broken());
    world.update("claude", "3.0.0").await.unwrap_err();
    assert_eq!(world.running(), ["1.0.0"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_key_asks_for_a_sign_in() {
    let world = open("1.0.0");
    world.download("1.0.0");
    world.fails("1.0.0", vec![ClientFailure::SignIn("The saved key is refused.".into())]);
    assert!(!world.start("cursor").await);
    let row = world.row("cursor");
    assert_eq!((&row["state"], &row["message"]), (&json!("sign-in-required"), &json!("The saved key is refused.")), "{row}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opencode_gets_more_time_while_it_still_loads() {
    let world = open("1.0.0");
    world.download("1.0.0");
    let loading = ClientFailure::Rpc {
        code: -32603,
        message: "Internal error: Internal service failure".into(),
        data: Some(json!({ "errorName": "ServiceUnavailableError" })),
    };
    world.fails("1.0.0", vec![loading]);
    assert!(!world.start("opencode").await);
    let row = world.row("opencode");
    assert_eq!(row["message"], "OpenCode did not finish loading in time. CodeBot will try again.", "{row}");
    world.until("OpenCode starts by itself", |world| world.row("opencode")["state"] == "available").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_goes_on_when_its_caller_stops_waiting() {
    let world = open("1.0.0");
    world.download("1.0.0");
    world.script.loading.store(true, Ordering::SeqCst);
    let gave_up = world
        .host
        .run(|host| async move {
            tokio::time::timeout(Duration::from_millis(200), host.providers().ensure_provider("codex")).await.is_err()
        })
        .await
        .expect("the agent thread runs");
    assert!(gave_up);
    world.script.loading.store(false, Ordering::SeqCst);
    let started = tokio::time::timeout(Duration::from_secs(20), world.start("codex")).await;
    assert!(started.expect("the next caller gets the start"));
    assert_eq!(world.running(), ["1.0.0"]);
    assert!(!world.host.providers().has_pending_operation());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_and_a_restart_go_on_when_their_caller_stops_waiting() {
    let world = open("1.0.0");
    world.download("1.0.0");
    world.script.loading.store(true, Ordering::SeqCst);
    let gave_up = world
        .host
        .run(|host| async move {
            let wait = Duration::from_millis(200);
            let refresh = tokio::time::timeout(wait, host.providers().refresh_providers(false)).await.is_err();
            let restart = tokio::time::timeout(wait, host.providers().restart_provider("codex")).await.is_err();
            refresh && restart
        })
        .await
        .expect("the agent thread runs");
    assert!(gave_up);
    world.script.loading.store(false, Ordering::SeqCst);
    let refreshed = world.host.run(|host| async move {
        tokio::time::timeout(Duration::from_secs(20), host.providers().refresh_providers(false)).await.is_ok()
    });
    assert!(refreshed.await.expect("the agent thread runs"));
    world.until("no start is pending", |world| !world.host.providers().has_pending_operation()).await;
    assert_eq!(world.row("codex")["state"], "available");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_during_the_launch_waits_for_the_first_provider() {
    let world = open("1.0.0");
    world.download("1.0.0");
    world.script.loading.store(true, Ordering::SeqCst);
    let launch = world.host.run(|host| async move { host.providers().start().await.is_ok() });
    let message = async {
        world.until("the first provider starts", |world| !lock(&world.script.providers).is_empty()).await;
        let first = lock(&world.script.providers)[0].clone();
        let name = first.clone();
        let ready = world.host.run(move |host| async move { host.providers().ensure_provider(&name).await.is_ok() });
        let release = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            world.script.loading.store(false, Ordering::SeqCst);
        };
        let (ready, ()) = tokio::join!(ready, release);
        assert!(ready.expect("the agent thread runs"));
        first
    };
    let (launched, first) = tokio::join!(launch, message);
    assert!(launched.expect("the agent thread runs"));
    assert_eq!(lock(&world.script.providers).iter().filter(|provider| **provider == first).count(), 1);
}
