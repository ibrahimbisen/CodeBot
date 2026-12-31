//! `ProviderRuntimeManager` (src/main/provider-runtime-manager.ts): the provider CLIs that the app downloads, checks,
//! updates and removes, and their status (`provider-runtimes:event`).
//!
//! Folders: `<root>/<runtime>/<target>/<version>` (the install folders), `<root>/<runtime>/.staging-*`,
//! `.replaced-*`, `.locking-*` (work folders) and `<download root>/<runtime>-<target>-<version>.partial(.json)` (the
//! downloads, which a later start continues).
use crate::descriptors::{self, RuntimeSpec, Target};
use crate::failure::{Failure, Result};
use crate::files;
use crate::hermes::HermesInstaller;
use crate::http::{ChunkError, FetchError, HttpClient, Request, Response, read_limited_body};
use crate::lock::RuntimeLock;
use crate::providers::{KEY_ONLY_PROVIDERS, MANAGED_RUNTIME_PROVIDERS, RUNTIMES, STATUS_ORDER, is_key_only_provider, is_managed_tool_runtime};
use crate::releases::{BlockedVersions, Blocklist, Lookup, latest_release};
use crate::status::{Phase, Status};
use crate::verify;
use crate::versions::{compare_releases, is_version, older_version};
use serde_json::{Map, Value, json};
use sha2::Digest;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const FREE_SPACE_HEADROOM: u64 = 100_000_000;
const STALE_STAGING_MS: f64 = 6.0 * 60.0 * 60.0 * 1000.0;
const VERSION_RETENTION_MS: f64 = 2.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const OWN_STAMP_PRECISION_MS: f64 = 1.0;
const COMMIT_ATTEMPTS: u32 = 3;
const DOWNLOAD_STALL: Duration = Duration::from_secs(60);
const HELD_STAGE_WAIT: Duration = Duration::from_secs(60);
const STAGING_PREFIXES: [&str; 3] = [".staging-", ".installing-", ".replaced-"];
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
const AWAKE_RETENTION_CHECKS: f64 = 3.0;
const RELEASE_CHECK_WAIT: Duration = Duration::from_secs(10);
const SMALL_FILE_TIMEOUT: Duration = Duration::from_secs(30);
const USER_AGENT: &str = "CodeBot-runtime-installer";

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The install step that the agent service runs once the provider is idle: marks the runtime as finishing and gives
/// the path of the new executable.
pub type Install = Box<dyn FnOnce() -> PathBuf + Send>;

/// What the manager needs from the rest of the app (the options of `new ProviderRuntimeManager(...)`).
pub trait RuntimeHooks: Send + Sync + 'static {
    /// `isProviderOn(provider)`: the provider is turned on (globally or in a project).
    fn is_provider_on(&self, provider: &str) -> bool {
        let _ = provider;
        true
    }

    /// `configuredCliPath(provider)`: `CODEBOT_<PROVIDER>_PATH`, trimmed, when it is set.
    fn configured_cli_path(&self, provider: &str) -> Option<String> {
        configured_cli_path(provider)
    }

    /// `updateRuntime(runtime, install, signal, onWait)`: the agent service waits until the provider is idle, then
    /// runs `install` (`service.updateProviderCli`). The default runs `install` at once.
    fn update_runtime(
        &self,
        runtime: &'static str,
        install: Install,
        cancel: CancellationToken,
        on_wait: Box<dyn Fn() + Send + Sync>,
    ) -> BoxFuture<Result<()>> {
        let _ = (runtime, cancel, on_wait);
        Box::pin(async move {
            install();
            Ok(())
        })
    }

    fn executables_in_use(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// `resolvePiCli` / `resolveOpencodeCli({ bundledExecutable })`: a working CLI of the harness is found. The
    /// default finds none.
    fn cli_found(&self, provider: &'static str, bundled: Option<PathBuf>) -> BoxFuture<bool> {
        let _ = (provider, bundled);
        Box::pin(async { false })
    }
}

fn runs_from(executables: &[PathBuf], folder: &Path) -> bool {
    executables.iter().any(|executable| executable.starts_with(folder))
}

/// `configuredCliPath(provider)` of cli.ts.
pub fn configured_cli_path(provider: &str) -> Option<String> {
    let value = std::env::var(format!("CODEBOT_{}_PATH", provider.to_uppercase())).ok()?;
    let value = crate::versions::js_trim(&value);
    (!value.is_empty()).then(|| value.to_owned())
}

/// `providerRuntimeRoot({ appData, userDataOverride })`.
pub fn provider_runtime_root(app_data: &Path, user_data_override: &str) -> PathBuf {
    let trimmed = crate::versions::js_trim(user_data_override);
    if !trimmed.is_empty() {
        let path = PathBuf::from(trimmed);
        let absolute = if path.is_absolute() { path } else { std::env::current_dir().unwrap_or_default().join(path) };
        return absolute.join("provider-runtimes");
    }
    app_data.join("CodeBot").join("provider-runtimes")
}

/// `availableDiskBytes(path)`: the free bytes of the file system of `path`.
pub type DiskBytes = Arc<dyn Fn(&Path) -> std::io::Result<u64> + Send + Sync>;

/// `ProviderRuntimeManagerOptions`.
pub struct ManagerOptions {
    pub root: PathBuf,
    pub download_root: Option<PathBuf>,
    /// `process.platform` and `process.arch` (tests choose another target).
    pub platform: String,
    pub architecture: String,
    pub http: HttpClient,
    pub lock: Arc<RuntimeLock>,
    /// `availableDiskBytes()`; the default reads the free space of the root's file system.
    pub available_disk_bytes: Option<DiskBytes>,
    pub held_stage_wait: Duration,
    pub held_source_waits: Vec<Duration>,
    pub hermes: Option<Arc<HermesInstaller>>,
    pub blocklist: Blocklist,
    pub hooks: Arc<dyn RuntimeHooks>,
}

impl ManagerOptions {
    /// The options of the app: the root, the downloads folder and the app's blocklist.
    pub fn new(root: PathBuf, download_root: Option<PathBuf>, hooks: Arc<dyn RuntimeHooks>) -> Self {
        Self {
            root,
            download_root,
            platform: crate::providers::node_platform().to_owned(),
            architecture: crate::providers::node_architecture().to_owned(),
            http: HttpClient::new(None),
            lock: Arc::new(RuntimeLock::bundled().clone()),
            available_disk_bytes: None,
            held_stage_wait: HELD_STAGE_WAIT,
            held_source_waits: [100, 200, 400, 800].into_iter().map(Duration::from_millis).collect(),
            hermes: None,
            blocklist: Blocklist::new(None, Box::new(|| None)),
            hooks,
        }
    }
}

/// A finished-or-not task that many callers can wait for (`Fiber.join`).
#[derive(Clone)]
struct Done<T: Clone + Send + Sync + 'static>(watch::Receiver<Option<T>>);

impl<T: Clone + Send + Sync + 'static> Done<T> {
    fn new() -> (watch::Sender<Option<T>>, Self) {
        let (sender, receiver) = watch::channel(None);
        (sender, Self(receiver))
    }

    async fn wait(&self, otherwise: T) -> T {
        let mut receiver = self.0.clone();
        let waited = receiver.wait_for(Option::is_some).await.map(|value| value.clone());
        match waited {
            Ok(value) => value.unwrap_or(otherwise),
            Err(_) => receiver.borrow().clone().unwrap_or(otherwise),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Prepare,
    Download,
    Verify,
    Install,
    Activate,
}

impl Stage {
    fn as_str(self) -> &'static str {
        match self {
            Stage::Prepare => "prepare",
            Stage::Download => "download",
            Stage::Verify => "verify",
            Stage::Install => "install",
            Stage::Activate => "activate",
        }
    }
}

#[derive(Default)]
struct State {
    statuses: HashMap<&'static str, Status>,
    controllers: HashMap<&'static str, CancellationToken>,
    tasks: HashMap<&'static str, Done<()>>,
    cancelled: HashSet<&'static str>,
    system_versions: HashMap<&'static str, String>,
    incomplete_system_clis: HashSet<&'static str>,
    rejected: HashSet<&'static str>,
    latest: HashMap<&'static str, RuntimeSpec>,
    transfers: HashMap<&'static str, RuntimeSpec>,
    stages: HashMap<&'static str, Stage>,
    activating: HashMap<&'static str, PathBuf>,
    removals: HashMap<&'static str, Done<bool>>,
    own_stamps: HashMap<PathBuf, f64>,
    blocked: BlockedVersions,
    check: Option<Done<std::result::Result<(), Failure>>>,
    check_timer: Option<CancellationToken>,
    check_interval_ms: f64,
    last_check_at: Option<f64>,
    awake_since: f64,
    check_retention_ms: f64,
    revision: u64,
    stopping: bool,
    declined: HashMap<&'static str, String>,
}

type StatusListener = Arc<dyn Fn(&Value) + Send + Sync>;
type ReadyListener = Arc<dyn Fn(&'static str) + Send + Sync>;

struct Inner {
    root: PathBuf,
    downloads: PathBuf,
    target: Option<Target>,
    http: HttpClient,
    lock: Arc<RuntimeLock>,
    available_disk_bytes: Option<DiskBytes>,
    held_stage_wait: Duration,
    held_source_waits: Vec<Duration>,
    hermes: Option<Arc<HermesInstaller>>,
    blocklist: Blocklist,
    hooks: Arc<dyn RuntimeHooks>,
    state: Mutex<State>,
    emitting: Mutex<()>,
    status_listeners: Mutex<Vec<StatusListener>>,
    ready_listeners: Mutex<Vec<ReadyListener>>,
    scope: CancellationToken,
}

/// The runtime manager. Cheap to clone; every clone is the same manager.
#[derive(Clone)]
pub struct ProviderRuntimeManager(Arc<Inner>);

/// `RemovableRuntimes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovableRuntimes {
    pub bytes: u64,
    pub providers: Vec<&'static str>,
}

/// `McpToolRuntimes` without the catalog check: the folder of the app's Bun and its `bunx` (`None` while Bun is not
/// ready). The caller gives catalog `npx` apps `bunx --bun`, or `"pending"` while this is `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRuntimes {
    pub bin_directory: Option<PathBuf>,
    pub bunx: Option<PathBuf>,
}

pub fn static_runtime(runtime: &str) -> Option<&'static str> {
    RUNTIMES.iter().copied().find(|known| *known == runtime)
}

fn abort_failure() -> Failure {
    Failure::aborted()
}

impl ProviderRuntimeManager {
    pub fn new(options: ManagerOptions) -> Self {
        let target = Target::of(&options.platform, &options.architecture);
        let unsupported = if target.is_some() { None } else { Some("This platform is not supported.".to_owned()) };
        let mut state = State {
            check_interval_ms: UPDATE_CHECK_INTERVAL.as_millis() as f64,
            check_retention_ms: VERSION_RETENTION_MS,
            ..State::default()
        };
        for runtime in RUNTIMES {
            state.statuses.insert(runtime, Status::empty(unsupported.clone()));
        }
        let downloads = options.download_root.clone().unwrap_or_else(|| options.root.join(".downloads"));
        let manager = Self(Arc::new(Inner {
            root: options.root,
            downloads,
            target,
            http: options.http,
            lock: options.lock,
            available_disk_bytes: options.available_disk_bytes,
            held_stage_wait: options.held_stage_wait,
            held_source_waits: options.held_source_waits,
            hermes: options.hermes,
            blocklist: options.blocklist,
            hooks: options.hooks,
            state: Mutex::new(state),
            emitting: Mutex::new(()),
            status_listeners: Mutex::default(),
            ready_listeners: Mutex::default(),
            scope: CancellationToken::new(),
        }));
        if let Some(hermes) = &manager.0.hermes {
            let weak = Arc::downgrade(&manager.0);
            hermes.on_status(Arc::new(move || {
                if let Some(inner) = weak.upgrade() {
                    ProviderRuntimeManager(inner).bump();
                }
            }));
        }
        manager
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `on("status", listener)`.
    pub fn on_status(&self, listener: impl Fn(&Value) + Send + Sync + 'static) {
        self.0.status_listeners.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::new(listener));
    }

    /// `on("ready", listener)`.
    pub fn on_ready(&self, listener: impl Fn(&'static str) + Send + Sync + 'static) {
        self.0.ready_listeners.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::new(listener));
    }

    pub fn target(&self) -> Option<Target> {
        self.0.target
    }

    fn hooks(&self) -> &dyn RuntimeHooks {
        self.0.hooks.as_ref()
    }

    fn is_provider_on(&self, provider: &str) -> bool {
        self.hooks().is_provider_on(provider)
    }

    fn configured(&self, provider: &str) -> bool {
        self.hooks().configured_cli_path(provider).is_some()
    }

    fn key_provider_on(&self) -> bool {
        KEY_ONLY_PROVIDERS.iter().any(|provider| self.is_provider_on(provider))
    }

    /// `#runsHere(provider)`.
    fn runs_here(&self, provider: &str) -> bool {
        self.is_provider_on(provider) || (provider == "pi" && self.key_provider_on())
    }

    /// `#cliInUse(runtime)`.
    fn cli_in_use(&self, state: &State, runtime: &str) -> bool {
        if is_managed_tool_runtime(runtime) {
            return true;
        }
        if self.is_provider_on(runtime) && !state.system_versions.contains_key(runtime) {
            return true;
        }
        runtime == "pi" && self.key_provider_on()
    }

    fn spec(&self, runtime: &'static str, target: Target) -> RuntimeSpec {
        descriptors::spec(runtime, target, &self.0.lock)
    }

    /// `#isBlocked(runtime, version)`.
    fn is_blocked(state: &State, runtime: &str, version: &str) -> bool {
        !is_managed_tool_runtime(runtime) && state.blocked.get(runtime).is_some_and(|versions| versions.contains(version))
    }

    /// `#targetSpec(runtime, target)`.
    fn target_spec(&self, state: &State, runtime: &'static str, target: Target) -> RuntimeSpec {
        let pinned = self.spec(runtime, target);
        if is_managed_tool_runtime(runtime) {
            return pinned;
        }
        match state.latest.get(runtime) {
            Some(latest)
                if !state.blocked.get(runtime).is_some_and(|versions| versions.contains(&latest.version))
                    && older_version(&pinned.version, &latest.version) =>
            {
                latest.clone()
            }
            _ => pinned,
        }
    }

    /// `#updatesAutomatically(provider, target)`.
    fn updates_automatically(&self, state: &State, provider: &'static str, target: Target) -> bool {
        let status = &state.statuses[provider];
        let offered = self.target_spec(state, provider, target).version;
        state.check_timer.is_some()
            && state.declined.get(provider) != Some(&offered)
            && matches!(status.phase, Phase::Ready | Phase::NotDownloaded)
            && status.version.as_ref().is_some_and(|version| {
                older_version(version, &offered) || (*version != offered && Self::is_blocked(state, provider, version))
            })
            && !state.system_versions.contains_key(provider)
            && !self.configured(provider)
            && self.is_provider_on(provider)
    }

    fn snapshot(&self, state: &State) -> Value {
        let mut providers = Map::new();
        for runtime in STATUS_ORDER {
            if runtime != "bun" {
                providers.insert(runtime.to_owned(), Value::Object(state.statuses[runtime].to_json()));
            }
        }
        if let Some(target) = self.0.target {
            for provider in MANAGED_RUNTIME_PROVIDERS {
                let version = self.target_spec(state, provider, target).version;
                let status = &state.statuses[provider];
                let system = state.system_versions.get(provider);
                let copy = if status.phase == Phase::Ready { status.version.as_ref() } else { None };
                let installed = match (system, copy) {
                    (Some(system), Some(copy)) if older_version(system, copy) => Some(copy),
                    _ => system.or(status.version.as_ref()),
                };
                let missing_copy = state.incomplete_system_clis.contains(provider) && copy.is_none();
                let offer = missing_copy || installed.is_some_and(|installed| older_version(installed, &version));
                let automatic = self.updates_automatically(state, provider, target);
                let available = offer && !self.configured(provider) && !automatic && self.is_provider_on(provider);
                if let Some(Value::Object(entry)) = providers.get_mut(provider) {
                    entry.insert("availableVersion".into(), if available { Value::from(version) } else { Value::Null });
                }
            }
        }
        if let Some(hermes) = self.0.hermes.as_ref().and_then(|hermes| hermes.status()) {
            providers.insert("hermes".into(), Value::Object(hermes.to_json()));
        }
        json!({
            "revision": state.revision,
            "providers": providers,
            "toolRuntimes": { "bun": Value::Object(state.statuses["bun"].to_json()) },
        })
    }

    /// `getStatus()`.
    pub fn get_status(&self) -> Value {
        let state = self.lock();
        self.snapshot(&state)
    }

    /// Changes the state, adds one to the revision and sends the snapshot (`this.#revision += 1; this.emit(...)`), in
    /// the order of the changes.
    fn change(&self, mutate: impl FnOnce(&mut State)) {
        self.change_if(|state| {
            mutate(state);
            true
        });
    }

    /// `change` when `mutate` gives true; nothing is sent when it gives false.
    fn change_if(&self, mutate: impl FnOnce(&mut State) -> bool) -> bool {
        let _order = self.0.emitting.lock().unwrap_or_else(PoisonError::into_inner);
        let snapshot = {
            let mut state = self.lock();
            if !mutate(&mut state) {
                return false;
            }
            state.revision += 1;
            self.snapshot(&state)
        };
        let listeners = self.0.status_listeners.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for listener in listeners {
            listener(&snapshot);
        }
        true
    }

    fn bump(&self) {
        self.change(|_| {});
    }

    /// `#setStatus(runtime, status)`.
    fn set_status(&self, runtime: &'static str, status: Status) {
        self.change(|state| {
            state.statuses.insert(runtime, status);
        });
    }

    /// `#setFinishing(runtime)`.
    fn set_finishing(&self, runtime: &'static str) {
        self.change(|state| {
            let version = state.statuses[runtime].version.clone();
            state.statuses.insert(runtime, Status { phase: Phase::Finishing, progress: None, message: None, version });
        });
    }

    fn set_stage(&self, runtime: &'static str, stage: Stage) {
        self.lock().stages.insert(runtime, stage);
    }

    fn status_of(&self, runtime: &str) -> Status {
        self.lock().statuses[runtime].clone()
    }

    fn runtime_root(&self, runtime: &str) -> PathBuf {
        self.0.root.join(runtime)
    }

    fn install_root(&self, spec: &RuntimeSpec) -> PathBuf {
        self.runtime_root(spec.runtime).join(spec.target.as_str()).join(&spec.version)
    }

    fn target_root(&self, runtime: &str, target: Target) -> PathBuf {
        self.runtime_root(runtime).join(target.as_str())
    }

    fn partial_path(&self, spec: &RuntimeSpec) -> PathBuf {
        self.0.downloads.join(format!("{}-{}-{}.partial", spec.runtime, spec.target.as_str(), spec.version))
    }

    fn partial_metadata_path(&self, spec: &RuntimeSpec) -> PathBuf {
        PathBuf::from(format!("{}.json", self.partial_path(spec).display()))
    }

    /// `initialize()`.
    pub async fn initialize(&self) -> Result<Value> {
        let root = self.0.root.clone();
        crate::archive::blocking(move || files::mkdir_p(&root)).await?;
        let bundled = self.0.blocklist.bundled();
        self.lock().blocked = bundled;
        self.remove_abandoned_staging().await;
        let inspections: Vec<_> = RUNTIMES.iter().map(|runtime| self.inspect(runtime, true)).collect();
        for result in descriptors::join_all(inspections).await {
            result?;
        }
        if let Some(target) = self.0.target {
            let stale = files::now_ms() - VERSION_RETENTION_MS;
            let paths = self.old_version_paths(target, stale, true).await;
            let manager = self.clone();
            self.fork(async move { manager.remove_old_version_paths(paths, stale).await });
        }
        Ok(self.get_status())
    }

    /// `Effect.forkIn(effect, this.#scope)`: runs until done or until `stop()` closes the scope.
    fn fork(&self, work: impl Future<Output = ()> + Send + 'static) {
        let scope = self.0.scope.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = work => {}
                () = scope.cancelled() => {}
            }
        });
    }

    /// `checkForUpdates()`.
    pub async fn check_for_updates(&self) -> Result<Value> {
        let Some(target) = self.0.target else { return Ok(self.get_status()) };
        let (running, sender) = {
            let mut state = self.lock();
            match &state.check {
                Some(check) => (Some(check.clone()), None),
                None => {
                    let (sender, done) = Done::new();
                    state.check = Some(done);
                    (None, Some(sender))
                }
            }
        };
        if let Some(check) = running {
            check.wait(Ok(())).await?;
            return Ok(self.get_status());
        }
        let manager = self.clone();
        let outcome = tokio::spawn(async move {
            let outcome = manager.run_check(target).await;
            manager.lock().check = None;
            if let Some(sender) = sender {
                let _ = sender.send(Some(outcome.clone()));
            }
            outcome
        })
        .await
        .unwrap_or(Ok(()));
        outcome?;
        Ok(self.get_status())
    }

    /// `removeOldVersions()`.
    pub async fn remove_old_versions(&self) {
        if let Some(target) = self.0.target {
            let retention = self.removal_retention_ms();
            self.collect_versions(target, retention).await;
        }
    }

    /// `removableRuntimes()`.
    pub async fn removable_runtimes(&self) -> RemovableRuntimes {
        let Some(target) = self.0.target else { return RemovableRuntimes { bytes: 0, providers: Vec::new() } };
        let old = self.old_version_paths(target, files::now_ms() - self.removal_retention_ms(), false).await;
        let downloads = self.removable_downloads(target).await;
        let mut paths: Vec<PathBuf> = Vec::new();
        for path in old.into_iter().chain(downloads.iter().flat_map(|(_, paths)| paths.iter().cloned())) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        RemovableRuntimes { bytes: measure_paths(paths).await, providers: downloads.into_iter().map(|(provider, _)| provider).collect() }
    }

    /// `removeRemovableRuntimes()`.
    pub async fn remove_removable_runtimes(&self) -> Result<RemovableRuntimes> {
        let Some(target) = self.0.target else { return Ok(self.removable_runtimes().await) };
        self.remove_old_versions().await;
        let downloads = self.removable_downloads(target).await;
        let removals: Vec<_> = downloads.iter().map(|(provider, _)| self.remove_download(provider)).collect();
        let mut failed = Vec::new();
        for ((provider, _), result) in downloads.iter().zip(descriptors::join_all(removals).await) {
            if let Err(failure) = result {
                tracing::warn!(target: "provider-runtimes", runtime = provider, cause = %log_cause(&failure), "Provider runtime removal failed.");
                failed.push(*provider);
            }
        }
        if !failed.is_empty() {
            let names = failed.iter().map(|provider| crate::providers::display_name(provider)).collect::<Vec<_>>().join(", ");
            return Err(Failure::text_with("error.provider.removeDownloadsFailed", &[("providers", names)]));
        }
        Ok(self.removable_runtimes().await)
    }

    /// `measureDownload(provider)`: `{ bytes, versions }`.
    pub async fn measure_download(&self, provider: &'static str) -> Value {
        let Some(target) = self.0.target else { return json!({ "bytes": 0, "versions": 0 }) };
        let in_use = { self.cli_in_use(&self.lock(), provider) };
        if in_use || self.configured(provider) {
            return json!({ "bytes": 0, "versions": 0 });
        }
        let paths = self.removable_version_paths(provider, target).await;
        let versions = paths.len();
        json!({ "bytes": measure_paths(paths).await, "versions": versions })
    }

    async fn removable_downloads(&self, target: Target) -> Vec<(&'static str, Vec<PathBuf>)> {
        let mut out = Vec::new();
        let candidates: Vec<&'static str> = {
            let state = self.lock();
            MANAGED_RUNTIME_PROVIDERS
                .into_iter()
                .filter(|provider| !state.tasks.contains_key(provider) && !self.cli_in_use(&state, provider) && !self.configured(provider))
                .collect()
        };
        let lookups: Vec<_> = candidates.iter().map(|provider| self.removable_version_paths(provider, target)).collect();
        for (provider, paths) in candidates.into_iter().zip(descriptors::join_all(lookups).await) {
            if !paths.is_empty() {
                out.push((provider, paths));
            }
        }
        out
    }

    /// `removeDownload(provider)`.
    pub async fn remove_download(&self, provider: &'static str) -> Result<Value> {
        let Some(target) = self.0.target else { return Err(Failure::text("error.provider.runtimesUnsupported")) };
        let removal = {
            let mut state = self.lock();
            if state.stopping {
                return Err(Failure::text("error.provider.closing"));
            }
            if self.configured(provider) {
                return Err(Failure::text("error.provider.cliOverride"));
            }
            if self.cli_in_use(&state, provider) {
                return Err(Failure::text("error.provider.removeWhileOn"));
            }
            if state.tasks.contains_key(provider) {
                return Err(Failure::text("error.provider.removeWhileDownloading"));
            }
            match state.removals.get(provider) {
                Some(removal) => removal.clone(),
                None => {
                    let (sender, done) = Done::new();
                    state.removals.insert(provider, done.clone());
                    let manager = self.clone();
                    let scope = self.0.scope.clone();
                    tokio::spawn(async move {
                        let removed = tokio::select! {
                            removed = manager.remove_versions(provider, target) => removed,
                            () = scope.cancelled() => false,
                        };
                        manager.lock().removals.remove(provider);
                        let _ = sender.send(Some(removed));
                    });
                    done
                }
            }
        };
        if !removal.wait(false).await {
            return Err(Failure::text("error.provider.removeIncomplete"));
        }
        Ok(self.get_status())
    }

    /// `#removalRetentionMs()`.
    fn removal_retention_ms(&self) -> f64 {
        let state = self.lock();
        match state.last_check_at {
            Some(last) if files::now_ms() - last < state.check_interval_ms => state.check_retention_ms,
            _ => VERSION_RETENTION_MS,
        }
    }

    /// `startUpdateChecks({ intervalMs })`: a check now and then every hour.
    pub fn start_update_checks(&self, interval: Option<Duration>) {
        let interval = interval.unwrap_or(UPDATE_CHECK_INTERVAL);
        let timer = {
            let mut state = self.lock();
            if state.check_timer.is_some() || self.0.target.is_none() || state.stopping {
                return;
            }
            state.check_interval_ms = interval.as_millis() as f64;
            let timer = self.0.scope.child_token();
            state.check_timer = Some(timer.clone());
            timer
        };
        let manager = self.clone();
        tokio::spawn(async move {
            loop {
                let check = manager.clone();
                tokio::spawn(async move {
                    let _ = check.check_for_updates().await;
                });
                tokio::select! {
                    () = tokio::time::sleep(interval) => {}
                    () = timer.cancelled() => return,
                }
            }
        });
    }

    /// `#runCheck(target)`.
    async fn run_check(&self, target: Target) -> Result<()> {
        let cancel = self.0.scope.clone();
        let lookup = Lookup { http: &self.0.http, cancel: &cancel };
        let lookup = &lookup;
        let releases = MANAGED_RUNTIME_PROVIDERS.map(|provider| async move {
            let release = latest_release(provider, target, &self.0.lock, lookup).await;
            if let Ok(release) = &release {
                self.lock().latest.insert(provider, release.clone());
            }
            release.is_ok()
        });
        let (blocked, releases) = tokio::join!(self.0.blocklist.read(&self.0.http, &cancel), descriptors::join_all(releases.into_iter().collect()));
        self.lock().blocked = blocked;
        self.start_automatic_updates(target).await;
        let idle: Vec<&'static str> = {
            let state = self.lock();
            if state.stopping { Vec::new() } else { MANAGED_RUNTIME_PROVIDERS.into_iter().filter(|p| !state.tasks.contains_key(p)).collect() }
        };
        for provider in idle {
            self.remove_blocked_copies(provider, target).await;
        }
        let repairs: Vec<&'static str> = {
            let mut state = self.lock();
            let repairs = MANAGED_RUNTIME_PROVIDERS
                .into_iter()
                .filter(|provider| {
                    state.rejected.contains(provider)
                        && state.statuses[provider].phase == Phase::NotDownloaded
                        && self.cli_in_use(&state, provider)
                        && !self.configured(provider)
                })
                .collect();
            state.rejected.clear();
            if state.stopping { Vec::new() } else { repairs }
        };
        for provider in repairs {
            let _ = self.start_download(provider, target).await;
        }
        let retention = {
            let mut retention = 0.0;
            self.change(|state| {
                let now = files::now_ms();
                if state.last_check_at.is_none_or(|last| now - last > 1.5 * state.check_interval_ms) {
                    state.awake_since = now;
                }
                state.last_check_at = Some(now);
                let awake = now - state.awake_since >= state.check_interval_ms;
                state.check_retention_ms = if awake { AWAKE_RETENTION_CHECKS * state.check_interval_ms } else { VERSION_RETENTION_MS };
                retention = state.check_retention_ms;
            });
            retention
        };
        let manager = self.clone();
        self.fork(async move { manager.collect_versions(target, retention).await });
        if releases.iter().all(|ok| !ok) {
            return Err(Failure::text("error.provider.releaseSourcesUnreachable"));
        }
        Ok(())
    }

    /// `#startAutomaticUpdates(target)`.
    async fn start_automatic_updates(&self, target: Target) {
        let providers: Vec<&'static str> = {
            let state = self.lock();
            if state.stopping {
                Vec::new()
            } else {
                MANAGED_RUNTIME_PROVIDERS.into_iter().filter(|provider| self.updates_automatically(&state, provider, target)).collect()
            }
        };
        for provider in providers {
            let _ = self.start_download(provider, target).await;
        }
    }

    /// `#removeBlockedCopiesEffect(runtime, target)`.
    async fn remove_blocked_copies(&self, runtime: &'static str, target: Target) {
        let target_root = self.target_root(runtime, target);
        let versions = files::names(&target_root);
        let blocked: Vec<String> = {
            let state = self.lock();
            let current = state.statuses[runtime].version.clone();
            versions.into_iter().filter(|version| Some(version) != current.as_ref() && Self::is_blocked(&state, runtime, version)).collect()
        };
        let mut unused = Vec::new();
        let in_use = self.hooks().executables_in_use();
        for version in blocked {
            let path = target_root.join(&version);
            if !runs_from(&in_use, &path) && !self.stamped_by_sibling(&path) {
                unused.push(path);
            }
        }
        self.remove_old_version_paths(unused, f64::INFINITY).await;
    }

    /// `setSystemVersion(provider, version, incomplete)`: true when a CLI of the system went away.
    pub fn set_system_version(&self, provider: &str, version: Option<&str>, incomplete: bool) -> bool {
        let Some(provider) = MANAGED_RUNTIME_PROVIDERS.into_iter().find(|known| *known == provider) else { return false };
        let present = version.filter(|version| !version.is_empty());
        let flagged = present.is_some() && incomplete;
        let mut previous = None;
        let changed = self.change_if(|state| {
            previous = state.system_versions.get(provider).cloned();
            if previous.as_deref() == version && flagged == state.incomplete_system_clis.contains(provider) {
                return false;
            }
            if flagged {
                state.incomplete_system_clis.insert(provider);
            } else {
                state.incomplete_system_clis.remove(provider);
            }
            match present {
                Some(version) => state.system_versions.insert(provider, version.to_owned()),
                None => state.system_versions.remove(provider),
            };
            true
        });
        if !changed {
            return false;
        }
        if let Some(version) = present
            && !flagged
        {
            self.clear_failure_covered_by_system_cli(provider, version);
        }
        previous.is_some() && version.is_none()
    }

    /// `#clearFailureCoveredBySystemCli(provider, systemVersion)`.
    fn clear_failure_covered_by_system_cli(&self, provider: &'static str, system_version: &str) {
        let Some(target) = self.0.target else { return };
        {
            let state = self.lock();
            if state.stopping || state.tasks.contains_key(provider) || state.statuses[provider].phase != Phase::DownloadError {
                return;
            }
            if older_version(system_version, &self.target_spec(&state, provider, target).version) {
                return;
            }
        }
        let manager = self.clone();
        self.fork(async move {
            let Ok(status) = manager.installed_status(provider, false).await else { return };
            let still = {
                let state = manager.lock();
                !state.tasks.contains_key(provider) && state.statuses[provider].phase == Phase::DownloadError
            };
            if still {
                manager.set_status(provider, status);
            }
        });
    }

    /// `providerUseChanged()`: a provider was turned on or off.
    pub async fn provider_use_changed(&self) {
        for provider in MANAGED_RUNTIME_PROVIDERS {
            let Some(executable) = self.executable_path(provider) else { continue };
            let (skip, ready) = {
                let state = self.lock();
                (!self.cli_in_use(&state, provider) || state.tasks.contains_key(provider), state.statuses[provider].phase == Phase::Ready)
            };
            if skip {
                continue;
            }
            if files::exists(&executable) {
                let root = executable.parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_default();
                self.stamp_in_use(provider, &root);
            } else if ready {
                let _ = self.inspect(provider, false).await;
            }
        }
        if let Some(target) = self.0.target {
            let check = self.lock().check.clone();
            match check {
                Some(check) => {
                    let manager = self.clone();
                    self.fork(async move {
                        let _ = tokio::time::timeout(RELEASE_CHECK_WAIT, check.wait(Ok(()))).await;
                        manager.start_automatic_updates(target).await;
                    });
                }
                None => self.start_automatic_updates(target).await,
            }
        }
        self.bump();
    }

    /// `bundledExecutables()`: the path of each provider's copy in the app (whether it is there or not).
    pub fn bundled_executables(&self) -> Map<String, Value> {
        MANAGED_RUNTIME_PROVIDERS
            .into_iter()
            .map(|provider| {
                let path = self.executable_path(provider).map_or(Value::Null, |path| Value::from(path.to_string_lossy().into_owned()));
                (provider.to_owned(), path)
            })
            .collect()
    }

    /// `executablePath(runtime)`.
    pub fn executable_path(&self, runtime: &str) -> Option<PathBuf> {
        let target = self.0.target?;
        let runtime = static_runtime(runtime)?;
        let spec = self.spec(runtime, target);
        let version = self.lock().statuses[runtime].version.clone().unwrap_or(spec.version);
        Some(self.runtime_root(runtime).join(spec.target.as_str()).join(version).join("bin").join(&spec.executable_name))
    }

    pub fn agent_executable(&self, runtime: &str) -> Option<PathBuf> {
        let activating = self.lock().activating.get(runtime).cloned();
        activating.or_else(|| self.executable_path(runtime))
    }

    async fn recheck_gone(&self, runtime: &'static str) -> Result<bool> {
        {
            let state = self.lock();
            if state.tasks.contains_key(runtime) || state.statuses[runtime].phase != Phase::Ready {
                return Ok(false);
            }
        }
        if self.executable_path(runtime).is_none_or(|path| files::exists(&path)) {
            return Ok(false);
        }
        let status = self.inspect(runtime, false).await?;
        tracing::warn!(target: "provider-runtimes", runtime, "The program of a provider is gone from its folder.");
        self.set_status(runtime, status);
        Ok(true)
    }

    pub async fn download_again_when_gone(&self, provider: &str) -> Result<()> {
        let Some(runtime) = static_runtime(provider) else { return Ok(()) };
        if !self.configured(runtime) && self.recheck_gone(runtime).await? && self.status_of(runtime).phase != Phase::Ready {
            self.download_and_wait(runtime).await?;
        }
        Ok(())
    }

    /// `ensureToolRuntimes()`: starts the Bun download when Bun is missing.
    pub async fn ensure_tool_runtimes(&self) {
        let _ = self.download("bun").await;
    }

    /// `ensureToolRuntimesReady()`.
    pub async fn ensure_tool_runtimes_ready(&self) -> Result<()> {
        self.download_and_wait("bun").await
    }

    /// `mcpToolRuntimes()`.
    pub fn tool_runtimes(&self) -> ToolRuntimes {
        let Some(target) = self.0.target else { return ToolRuntimes { bin_directory: None, bunx: None } };
        let ready = self.lock().statuses["bun"].phase == Phase::Ready;
        let executable = if ready { self.executable_path("bun") } else { None };
        let directory = executable.as_ref().and_then(|path| path.parent().map(Path::to_path_buf));
        let bunx = directory.as_ref().map(|directory| directory.join(descriptors::bunx_executable_name(target)));
        ToolRuntimes { bin_directory: directory, bunx }
    }

    /// `download(runtime)`: starts the download of a CLI (or the Hermes install) and answers at once.
    pub async fn download(&self, runtime: &str) -> Result<Value> {
        if runtime == "hermes" {
            let Some(hermes) = &self.0.hermes else { return Err(Failure::text("error.provider.runtimesUnsupported")) };
            hermes.install()?;
            return Ok(self.get_status());
        }
        let Some(runtime) = static_runtime(runtime) else { return Err(Failure::text("error.provider.runtimesUnsupported")) };
        let Some(target) = self.0.target else { return Err(Failure::text("error.provider.runtimesUnsupported")) };
        let tool = is_managed_tool_runtime(runtime);
        let (check, timer, unknown) = {
            let state = self.lock();
            if state.stopping {
                return Err(Failure::text("error.provider.closing"));
            }
            if !tool && self.configured(runtime) {
                return Err(Failure::text("error.provider.cliOverride"));
            }
            if state.tasks.contains_key(runtime) {
                return Ok(self.snapshot(&state));
            }
            (state.check.clone(), state.check_timer.is_some(), state.statuses[runtime].version.is_none())
        };
        if !(tool || self.lock().latest.contains_key(runtime)) {
            if let Some(check) = check {
                let _ = tokio::time::timeout(RELEASE_CHECK_WAIT, check.wait(Ok(()))).await;
            } else if timer && unknown {
                self.find_latest_release(runtime, target).await;
            }
            let state = self.lock();
            if state.stopping {
                return Err(Failure::text("error.provider.closing"));
            }
            if state.tasks.contains_key(runtime) {
                return Ok(self.snapshot(&state));
            }
        }
        self.start_download(runtime, target).await
    }

    /// `#findLatestRelease(provider, target)`: at most ten seconds.
    async fn find_latest_release(&self, provider: &'static str, target: Target) {
        let cancel = self.0.scope.child_token();
        let lookup = async {
            let lookup = Lookup { http: &self.0.http, cancel: &cancel };
            let blocklist = async {
                let blocked = self.0.blocklist.read(&self.0.http, &cancel).await;
                self.lock().blocked = blocked;
            };
            let release = async {
                if let Ok(release) = latest_release(provider, target, &self.0.lock, &lookup).await {
                    self.lock().latest.insert(provider, release);
                }
            };
            tokio::join!(blocklist, release);
        };
        let _ = tokio::time::timeout(RELEASE_CHECK_WAIT, lookup).await;
        cancel.cancel();
    }

    /// `#startDownload(runtime, target)`.
    async fn start_download(&self, runtime: &'static str, target: Target) -> Result<Value> {
        let removal = if is_managed_tool_runtime(runtime) { None } else { self.lock().removals.get(runtime).cloned() };
        if let Some(removal) = removal {
            removal.wait(false).await;
        }
        let (spec, current) = {
            let state = self.lock();
            if state.tasks.contains_key(runtime) {
                return Ok(self.snapshot(&state));
            }
            (self.target_spec(&state, runtime, target), state.statuses[runtime].clone())
        };
        let current = if self.recheck_gone(runtime).await? { self.status_of(runtime) } else { current };
        if let Some(version) = &current.version {
            let blocked = { Self::is_blocked(&self.lock(), runtime, version) };
            if !older_version(version, &spec.version) && !(*version != spec.version && blocked) {
                if current.phase != Phase::Ready {
                    let status = self.inspect(runtime, false).await?;
                    self.set_status(runtime, status);
                }
                return Ok(self.get_status());
            }
        }
        let controller = self.0.scope.child_token();
        let (sender, done) = Done::new();
        let started = self.change_if(|state| {
            if state.tasks.contains_key(runtime) {
                return false;
            }
            state.controllers.insert(runtime, controller.clone());
            state.transfers.insert(runtime, spec.clone());
            state.stages.insert(runtime, Stage::Prepare);
            state.cancelled.remove(runtime);
            state.tasks.insert(runtime, done);
            let version = state.statuses[runtime].version.clone();
            state.statuses.insert(runtime, Status { phase: Phase::Downloading, progress: Some(0), message: None, version });
            true
        });
        if !started {
            return Ok(self.get_status());
        }
        let manager = self.clone();
        tokio::spawn(async move {
            let outcome = manager.update_provider_runtime(&spec, &controller).await;
            if let Err(failure) = outcome {
                {
                    let mut state = manager.lock();
                    state.controllers.remove(runtime);
                    state.tasks.remove(runtime);
                }
                manager.handle_download_failure(&spec, &failure);
            }
            {
                let mut state = manager.lock();
                state.controllers.remove(runtime);
                state.tasks.remove(runtime);
                state.transfers.remove(runtime);
                state.stages.remove(runtime);
                state.activating.remove(runtime);
                state.cancelled.remove(runtime);
            }
            let _ = sender.send(Some(()));
        });
        Ok(self.get_status())
    }

    /// `downloadAndWait(runtime)`.
    pub async fn download_and_wait(&self, runtime: &str) -> Result<()> {
        self.download(runtime).await?;
        let task = self.lock().tasks.get(runtime).cloned();
        if let Some(task) = task {
            task.wait(()).await;
        }
        let status = self.status_of(runtime);
        if status.phase != Phase::Ready {
            return Err(Failure::message(status.message.unwrap_or_else(|| crate::texts::text("error.provider.runtimeUpdateIncomplete"))));
        }
        Ok(())
    }

    /// `ensureKeyProviderCli(provider)`: a key-only provider runs in Pi, so Pi must be there.
    pub async fn ensure_key_provider_cli(&self, provider: &str) -> Result<()> {
        if !is_key_only_provider(provider) {
            return Ok(());
        }
        let removal = self.lock().removals.get("pi").cloned();
        if let Some(removal) = removal {
            removal.wait(false).await;
        }
        if self.hooks().cli_found("pi", self.executable_path("pi")).await {
            return Ok(());
        }
        self.download_and_wait("pi").await
    }

    /// `startKeyProviderCli(provider)`: true when a Pi download started.
    pub async fn start_key_provider_cli(&self, provider: &str) -> Result<bool> {
        if !is_key_only_provider(provider) {
            return Ok(false);
        }
        self.start_missing_cli("pi").await
    }

    /// `startCustomProviderHarness(harness)`.
    pub fn start_custom_provider_harness(&self, harness: &str) {
        let harness: &'static str = if harness == "pi" { "pi" } else { "opencode" };
        if !self.is_provider_on(harness) {
            return;
        }
        let manager = self.clone();
        self.fork(async move {
            let _ = manager.start_missing_cli(harness).await;
        });
    }

    async fn start_missing_cli(&self, provider: &'static str) -> Result<bool> {
        let removal = self.lock().removals.get(provider).cloned();
        if let Some(removal) = removal {
            removal.wait(false).await;
        }
        if self.hooks().cli_found(provider, self.executable_path(provider)).await {
            return Ok(false);
        }
        let snapshot = self.download(provider).await?;
        let phase = snapshot["providers"][provider]["phase"].as_str().unwrap_or_default().to_owned();
        Ok(phase == "downloading" || phase == "finishing")
    }

    /// `cancel(runtime)`.
    pub async fn cancel(&self, runtime: &str) -> Result<Value> {
        if runtime == "hermes" {
            if let Some(hermes) = &self.0.hermes {
                hermes.cancel().await;
            }
            return Ok(self.get_status());
        }
        let Some(runtime) = static_runtime(runtime) else { return Ok(self.get_status()) };
        let (task, spec) = {
            let mut state = self.lock();
            if state.statuses[runtime].phase != Phase::Downloading {
                return Ok(self.snapshot(&state));
            }
            let task = state.tasks.get(runtime).cloned();
            let spec = state.transfers.get(runtime).cloned();
            state.cancelled.insert(runtime);
            if let Some(spec) = &spec {
                state.declined.insert(runtime, spec.version.clone());
            }
            if let Some(controller) = state.controllers.get(runtime) {
                controller.cancel();
            }
            (task, spec)
        };
        if let Some(task) = task {
            task.wait(()).await;
        }
        if let Some(spec) = &spec {
            self.remove_partial(spec).await?;
        }
        let status = self.inspect(runtime, false).await?;
        self.set_status(runtime, status);
        Ok(self.get_status())
    }

    /// `stop()`.
    pub async fn stop(&self) {
        let (tasks, removals) = {
            let mut state = self.lock();
            state.stopping = true;
            if let Some(timer) = state.check_timer.take() {
                timer.cancel();
            }
            for controller in state.controllers.values() {
                controller.cancel();
            }
            (state.tasks.values().cloned().collect::<Vec<_>>(), state.removals.values().cloned().collect::<Vec<_>>())
        };
        if let Some(hermes) = &self.0.hermes {
            hermes.stop().await;
        }
        for task in tasks {
            task.wait(()).await;
        }
        for removal in removals {
            removal.wait(false).await;
        }
        self.0.scope.cancel();
    }

    /// `#inspectEffect(runtime, atStart)`: reads the install folders again (no event).
    async fn inspect(&self, runtime: &'static str, at_start: bool) -> Result<Status> {
        let status = self.installed_status(runtime, at_start).await?;
        self.lock().statuses.insert(runtime, status.clone());
        Ok(status)
    }

    /// `#installedStatusEffect(runtime, atStart)`.
    async fn installed_status(&self, runtime: &'static str, at_start: bool) -> Result<Status> {
        let Some(target) = self.0.target else { return Ok(self.status_of(runtime)) };
        let pinned = self.spec(runtime, target);
        let (installed, rejected) = self.newest_installed(&pinned).await;
        if at_start && installed.is_none() && rejected {
            self.lock().rejected.insert(runtime);
        }
        Ok(match installed {
            Some(version) => Status::ready(version),
            None => Status { version: self.previous_version(&pinned).await, ..Status::not_downloaded() },
        })
    }

    fn is_on_function(&self) -> impl Fn(&str) -> bool + Send + Sync + '_ {
        move |provider: &str| self.runs_here(provider)
    }

    /// `#newestInstalledEffect(pinned)`.
    async fn newest_installed(&self, pinned: &RuntimeSpec) -> (Option<String>, bool) {
        let target_root = self.target_root(pinned.runtime, pinned.target);
        let mut versions: Vec<String> = files::folder_names(&target_root).into_iter().filter(|name| is_version(name)).collect();
        versions.sort_by(|a, b| {
            compare_releases(b, a).then_with(|| (b == &pinned.version).cmp(&(a == &pinned.version)))
        });
        let mut rejected = false;
        let is_on = self.is_on_function();
        for version in versions {
            let spec = if version == pinned.version { pinned.clone() } else { recorded_spec(pinned, &version) };
            let install_root = target_root.join(&version);
            if let Err(failure) = verify::verify_changed(&install_root, &spec, &self.0.lock, &is_on, None).await {
                let checkable = version == pinned.version
                    || (!older_version(&version, &pinned.version) && files::exists(&install_root.join(descriptors::INSTALL_RECORD)));
                if checkable {
                    rejected = true;
                    tracing::warn!(target: "provider-runtimes", runtime = pinned.runtime, version = %version, cause = %log_cause(&failure), "Provider runtime check failed.");
                }
                continue;
            }
            self.stamp_in_use(pinned.runtime, &install_root);
            return (Some(version), rejected);
        }
        (None, rejected)
    }

    /// `#readStoreEffect(spec)`.
    async fn read_store(&self, spec: &RuntimeSpec) -> Status {
        let install_root = self.install_root(spec);
        let is_on = self.is_on_function();
        if verify::verify_changed(&install_root, spec, &self.0.lock, &is_on, None).await.is_ok() {
            self.stamp_in_use(spec.runtime, &install_root);
            return Status::ready(spec.version.clone());
        }
        Status { version: self.previous_version(spec).await, ..Status::not_downloaded() }
    }

    /// `#updateProviderRuntime(spec, signal)`.
    async fn update_provider_runtime(&self, spec: &RuntimeSpec, signal: &CancellationToken) -> Result<()> {
        let previous = self.status_of(spec.runtime).version;
        let installed = self.read_store(spec).await;
        let download = installed.phase != Phase::Ready;
        if download {
            if self.lock().stopping {
                return Err(Failure::text("error.provider.closing"));
            }
            if signal.is_cancelled() {
                return Err(abort_failure());
            }
            self.set_status(spec.runtime, Status { phase: Phase::Downloading, progress: Some(0), message: None, version: installed.version });
        }
        self.activate(spec, signal, download).await?;
        let blocked = previous.as_ref().is_some_and(|previous| *previous != spec.version && Self::is_blocked(&self.lock(), spec.runtime, previous));
        if blocked {
            self.remove_blocked_copies(spec.runtime, spec.target).await;
        }
        Ok(())
    }

    /// `#previousVersionEffect(spec)`.
    async fn previous_version(&self, spec: &RuntimeSpec) -> Option<String> {
        let target_root = self.target_root(spec.runtime, spec.target);
        let version = working_backup(&target_root, spec, &spec.version);
        if let Some(version) = &version {
            self.stamp_in_use(spec.runtime, &target_root.join(version));
        }
        version
    }

    /// `#stampInUseEffect(runtime, installRoot)`: the folder's time shows other copies of the app that it is in use.
    fn stamp_in_use(&self, runtime: &str, install_root: &Path) {
        let in_use = { self.cli_in_use(&self.lock(), runtime) };
        if !in_use {
            return;
        }
        let now = files::now_ms().floor();
        let time = filetime::FileTime::from_unix_time((now / 1000.0).floor() as i64, ((now % 1000.0) * 1_000_000.0) as u32);
        if filetime::set_file_times(install_root, time, time).is_ok() {
            self.lock().own_stamps.insert(install_root.to_path_buf(), now);
        }
    }

    /// `#activateEffect(spec, signal, download)`.
    async fn activate(&self, spec: &RuntimeSpec, signal: &CancellationToken, download: bool) -> Result<()> {
        let mut installed = false;
        let result: Result<()> = async {
            if download {
                installed = self.run_download(spec, signal).await?;
            }
            let manager = self.clone();
            let install_spec = spec.clone();
            let install: Install = Box::new(move || {
                let runtime = install_spec.runtime;
                if download {
                    manager.set_finishing(runtime);
                } else {
                    let status = manager.status_of(runtime);
                    if status.message.is_some() {
                        manager.set_status(runtime, Status { message: None, ..status });
                    }
                }
                manager.set_stage(runtime, Stage::Activate);
                let executable = manager.install_root(&install_spec).join("bin").join(&install_spec.executable_name);
                manager.lock().activating.insert(runtime, executable.clone());
                executable
            });
            let manager = self.clone();
            let runtime = spec.runtime;
            let on_wait: Box<dyn Fn() + Send + Sync> = Box::new(move || {
                let status = manager.status_of(runtime);
                let (phase, progress) = if download { (Phase::Downloading, Some(100)) } else { (status.phase, status.progress) };
                manager.set_status(
                    runtime,
                    Status { phase, progress, message: Some(crate::texts::text("status.provider.updateWaiting")), version: status.version },
                );
            });
            self.0.hooks.update_runtime(spec.runtime, install, signal.clone(), on_wait).await
        }
        .await;
        if let Err(failure) = result {
            self.lock().activating.remove(spec.runtime);
            if installed && !self.lock().stopping {
                let install_root = self.install_root(spec);
                let parent = install_root.parent().map(Path::to_path_buf).unwrap_or_default();
                if signal.is_cancelled() || working_backup(&parent, spec, &spec.version).is_some() {
                    let path = install_root.clone();
                    crate::archive::blocking(move || files::rm_rf(&path)).await?;
                } else {
                    self.remove_runtime_partials(spec.runtime, spec.target).await;
                }
            }
            return Err(failure);
        }
        if download {
            self.remove_runtime_partials(spec.runtime, spec.target).await;
        }
        self.stamp_in_use(spec.runtime, &self.install_root(spec));
        self.set_status(spec.runtime, Status::ready(spec.version.clone()));
        let listeners = self.0.ready_listeners.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for listener in listeners {
            listener(spec.runtime);
        }
        Ok(())
    }

    /// `#runDownloadEffect(spec, signal)`: true when this download became the install folder.
    async fn run_download(&self, spec: &RuntimeSpec, signal: &CancellationToken) -> Result<bool> {
        self.run_download_steps(spec, signal).await.map_err(|failure| {
            if failure.disk_full() { Failure::caused(crate::texts::text("error.provider.diskSpace"), failure) } else { failure }
        })
    }

    async fn run_download_steps(&self, spec: &RuntimeSpec, signal: &CancellationToken) -> Result<bool> {
        self.set_stage(spec.runtime, Stage::Download);
        let downloads = self.0.downloads.clone();
        crate::archive::blocking(move || files::mkdir_p(&downloads)).await?;
        self.require_disk_space(spec).await?;
        let partial = self.partial_path(spec);
        let metadata_path = self.partial_metadata_path(spec);
        let previous = read_partial_state(&partial, &metadata_path, spec);
        if previous.complete && let Some(digest) = &spec.archive_digest {
            self.set_stage(spec.runtime, Stage::Verify);
            if verify::digest_matches(&partial, digest).await? {
                self.set_finishing(spec.runtime);
                return self.install(spec, &partial).await;
            }
            self.set_stage(spec.runtime, Stage::Download);
        }
        let mut offset = previous.offset;
        let etag = previous.etag.clone();
        let mut response = self.fetch_runtime(spec, signal, offset, etag.as_deref()).await?;
        if offset > 0 && !is_valid_partial_response(&response, offset, spec.download_bytes, etag.as_deref()) {
            response.cancel_body();
            self.remove_partial(spec).await?;
            offset = 0;
            response = self.fetch_runtime(spec, signal, 0, None).await?;
        }
        if !response.ok() || (offset > 0 && response.status != 206) {
            response.cancel_body();
            return Err(Failure::text_with("error.provider.downloadHttp", &[("status", response.status.to_string())]));
        }
        if matches!(response.status, 204 | 205) {
            return Err(Failure::text("error.provider.downloadNoData"));
        }
        let etag = response.header("etag");
        let metadata = format!("{}\n", json!({ "url": spec.url, "etag": etag, "expectedBytes": spec.download_bytes }));
        let path = metadata_path.clone();
        crate::archive::blocking(move || files::write_file(&path, metadata.as_bytes(), Some(0o600))).await?;
        self.stream_response(&mut response, &partial, offset, signal, spec).await?;
        self.set_finishing(spec.runtime);
        self.set_stage(spec.runtime, Stage::Verify);
        let size = std::fs::metadata(&partial).map_err(|error| Failure::io(&error, "stat", Some(&partial)))?.len();
        if size != spec.download_bytes {
            return Err(Failure::text("error.provider.downloadSize"));
        }
        if let Some(digest) = &spec.archive_digest
            && !verify::digest_matches(&partial, digest).await?
        {
            self.remove_partial(spec).await?;
            return Err(Failure::text("error.provider.downloadIntegrity"));
        }
        self.install(spec, &partial).await
    }

    /// `streamResponse(response, path, offset, signal, onProgress)`.
    async fn stream_response(
        &self,
        response: &mut Response,
        path: &Path,
        offset: u64,
        signal: &CancellationToken,
        spec: &RuntimeSpec,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        let mut options = tokio::fs::OpenOptions::new();
        options.create(true);
        if offset > 0 {
            options.append(true);
        } else {
            options.write(true).truncate(true);
        }
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(path).await.map_err(|error| Failure::io(&error, "open", Some(path)))?;
        let mut writer = tokio::io::BufWriter::with_capacity(1024 * 1024, file);
        let mut received = offset;
        let result = loop {
            if signal.is_cancelled() {
                break Err(abort_failure());
            }
            let chunk = match response.chunk(Some(DOWNLOAD_STALL)).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break Ok(()),
                Err(ChunkError::Stalled) => break Err(Failure::text("error.provider.downloadStalled")),
                Err(ChunkError::Fetch(FetchError::Aborted)) => break Err(abort_failure()),
                Err(ChunkError::Fetch(error)) => break Err(error.into_failure()),
            };
            if let Err(error) = writer.write_all(&chunk).await {
                break Err(Failure::io(&error, "write", None));
            }
            received += chunk.len() as u64;
            let progress = 99.0_f64.min(((received as f64 / spec.download_bytes as f64) * 100.0).floor()) as u32;
            let runtime = spec.runtime;
            self.change_if(|state| {
                let current = &state.statuses[runtime];
                if current.progress == Some(progress) {
                    return false;
                }
                let version = current.version.clone();
                state.statuses.insert(runtime, Status { phase: Phase::Downloading, progress: Some(progress), message: None, version });
                true
            });
        };
        response.cancel_body();
        let flushed = writer.flush().await;
        result?;
        flushed.map_err(|error| Failure::io(&error, "write", None))?;
        Ok(())
    }

    /// `#installEffect(spec, downloadedPath)`.
    async fn install(&self, spec: &RuntimeSpec, downloaded: &Path) -> Result<bool> {
        self.set_stage(spec.runtime, Stage::Install);
        let staging = self.runtime_root(spec.runtime).join(format!(
            ".staging-{}-{}-{}-{}",
            spec.target.as_str(),
            spec.version,
            std::process::id(),
            files::random_hex()
        ));
        let folder = staging.clone();
        crate::archive::blocking(move || files::mkdir_p(&folder)).await?;
        let mut committed = false;
        let result: Result<bool> = async {
            let manager = self.clone();
            let small = move |url: String, hash: Option<String>| -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send>> {
                let manager = manager.clone();
                Box::pin(async move { manager.download_small_file(&url, hash.as_deref()).await })
            };
            let context = descriptors::StageContext {
                spec,
                downloaded_path: downloaded,
                staging: &staging,
                lock: &self.0.lock,
                download_small_file: &small,
            };
            descriptors::stage(&context).await?;
            if spec.latest {
                verify::write_install_record(&staging, spec).await?;
            }
            let is_on = self.is_on_function();
            let before = verify::fingerprint(staging.clone()).await?;
            let staged = verify::verify_runtime_files(&staging, spec, &self.0.lock, &is_on, before).await?;
            let destination = self.install_root(spec);
            let parent = destination.parent().map(Path::to_path_buf).unwrap_or_default();
            crate::archive::blocking(move || files::mkdir_p(&parent)).await?;
            committed = self.commit(&staging, &destination, spec).await?;
            verify::verify_changed(&destination, spec, &self.0.lock, &is_on, if committed { staged } else { None }).await?;
            Ok(committed)
        }
        .await;
        let failure = match result {
            Ok(committed) => Ok(committed),
            Err(failure) => {
                if committed {
                    let _ = self.discard_rejected(spec).await;
                }
                Err(failure)
            }
        };
        let _ = crate::archive::blocking(move || files::rm_rf_retrying(&staging, 5)).await;
        failure
    }

    /// `#discardRejectedEffect(spec)`.
    async fn discard_rejected(&self, spec: &RuntimeSpec) -> Result<()> {
        let install_root = self.install_root(spec);
        let aside = self.runtime_root(spec.runtime).join(format!(".replaced-{}-{}-{}", spec.target.as_str(), spec.version, files::random_hex()));
        if !verify::rename_if_present(&install_root, &aside).await? {
            return Ok(());
        }
        if self.verifies(&aside, spec).await && verify::rename_if_vacant(&aside, &install_root, &self.0.held_source_waits).await? {
            return Ok(());
        }
        let _ = crate::archive::blocking(move || files::rm_rf(&aside)).await;
        Ok(())
    }

    /// `#commitEffect(staging, destination, spec)`: true when the staging folder became the install folder, false
    /// when a working copy was already there.
    async fn commit(&self, staging: &Path, destination: &Path, spec: &RuntimeSpec) -> Result<bool> {
        let mut held = false;
        let mut attempts = 0;
        let held_until = tokio::time::Instant::now() + self.0.held_stage_wait;
        while attempts < COMMIT_ATTEMPTS {
            if verify::rename_if_vacant(staging, destination, &self.0.held_source_waits).await? {
                return Ok(true);
            }
            held = !files::exists(destination);
            if held {
                if self.lock().stopping {
                    return Err(Failure::text("error.provider.closing"));
                }
                if tokio::time::Instant::now() >= held_until {
                    break;
                }
                tokio::task::yield_now().await;
                continue;
            }
            attempts += 1;
            if self.verifies(destination, spec).await {
                return Ok(false);
            }
            match self.replace_under_lock(staging, destination, spec).await? {
                Replace::Committed => return Ok(true),
                Replace::Adopted => return Ok(false),
                Replace::Moved => {}
            }
        }
        Err(Failure::text(if held { "error.provider.runtimeFilesInUse" } else { "error.provider.runtimeReplacing" }))
    }

    /// `#replaceUnderLockEffect(staging, destination, spec)`.
    async fn replace_under_lock(&self, staging: &Path, destination: &Path, spec: &RuntimeSpec) -> Result<Replace> {
        let lock = self.runtime_root(spec.runtime).join(format!(".locking-{}-{}", spec.target.as_str(), spec.version));
        let Some(claim) = verify::take_lock(&lock).await? else { return Ok(Replace::Moved) };
        let outcome = async {
            if self.verifies(destination, spec).await {
                return Ok(Replace::Adopted);
            }
            let aside = self.runtime_root(spec.runtime).join(format!(".replaced-{}-{}-{}", spec.target.as_str(), spec.version, files::random_hex()));
            if !verify::holds_claim(&lock, &claim).await {
                return Ok(Replace::Moved);
            }
            if !verify::rename_if_present(destination, &aside).await? {
                return Ok(Replace::Moved);
            }
            if self.verifies(&aside, spec).await {
                if verify::rename_if_vacant(&aside, destination, &self.0.held_source_waits).await? {
                    return Ok(Replace::Adopted);
                }
                let path = aside.clone();
                let _ = crate::archive::blocking(move || files::rm_rf(&path)).await;
                return Ok(Replace::Moved);
            }
            let committed = verify::rename_if_vacant(staging, destination, &self.0.held_source_waits).await;
            let path = aside.clone();
            let _ = crate::archive::blocking(move || files::rm_rf(&path)).await;
            Ok(if committed? { Replace::Committed } else { Replace::Moved })
        }
        .await;
        verify::release_lock(&lock, &claim).await;
        outcome
    }

    /// `#verifiesEffect(installRoot, spec)`.
    async fn verifies(&self, install_root: &Path, spec: &RuntimeSpec) -> bool {
        let is_on = self.is_on_function();
        verify::verify_installed(install_root, spec, &self.0.lock, &is_on).await.is_ok()
    }

    /// `#downloadSmallFileEffect(url, expectedSha256)`: a license or notice file of at most 4 MiB.
    async fn download_small_file(&self, url: &str, expected_sha256: Option<&str>) -> Result<Vec<u8>> {
        let request = Request {
            url: url.to_owned(),
            headers: vec![("User-Agent".into(), USER_AGENT.into())],
            timeout: Some(SMALL_FILE_TIMEOUT),
            cancel: Some(self.0.scope.clone()),
            manual_redirect: false,
            method: None,
            body: None,
        };
        let mut response = self.0.http.fetch(request).await.map_err(|error| error.request_failure(url))?;
        if !response.ok() {
            response.cancel_body();
            return Err(Failure::text_with("error.provider.metadataHttp", &[("status", response.status.to_string())]));
        }
        let value = read_limited_body(&mut response, &crate::texts::text("error.provider.metadataTooLarge")).await?;
        let Some(value) = value else { return Err(Failure::text("error.provider.metadataNoData")) };
        if let Some(expected) = expected_sha256
            && hex::encode(sha2::Sha256::digest(&value)) != expected
        {
            return Err(Failure::text("error.provider.metadataIntegrity"));
        }
        Ok(value)
    }

    /// `#fetchRuntimeEffect(spec, signal, offset, etag)`: the response headers, within the stall time.
    async fn fetch_runtime(&self, spec: &RuntimeSpec, signal: &CancellationToken, offset: u64, etag: Option<&str>) -> Result<Response> {
        let mut headers = vec![("User-Agent".to_owned(), USER_AGENT.to_owned())];
        if offset > 0 {
            headers.push(("Range".into(), format!("bytes={offset}-")));
            if let Some(etag) = etag.filter(|etag| !etag.is_empty()) {
                headers.push(("If-Range".into(), etag.to_owned()));
            }
        }
        let request = Request { url: spec.url.clone(), headers, timeout: None, cancel: Some(signal.clone()), manual_redirect: false, method: None, body: None };
        match tokio::time::timeout(DOWNLOAD_STALL, self.0.http.fetch(request)).await {
            Ok(response) => response.map_err(|error| error.request_failure(&spec.url)),
            Err(_) => Err(Failure::text("error.provider.downloadStalled")),
        }
    }

    /// `#requireDiskSpaceEffect(spec)`.
    async fn require_disk_space(&self, spec: &RuntimeSpec) -> Result<()> {
        let root = self.0.root.clone();
        let probe = self.0.available_disk_bytes.clone();
        let available = crate::archive::blocking(move || {
            let result = match probe {
                Some(probe) => probe(&root),
                None => available_disk_bytes(&root),
            };
            result.map_err(|error| Failure::io(&error, "statfs", Some(&root)))
        })
        .await?;
        let existing = std::fs::metadata(self.partial_path(spec)).map(|info| info.len()).unwrap_or(0);
        let required = spec.download_bytes.saturating_sub(existing) + spec.installed_bytes + FREE_SPACE_HEADROOM;
        if available < required {
            return Err(Failure::text("error.provider.diskSpace"));
        }
        Ok(())
    }

    /// `#handleDownloadFailure(spec, error)`.
    fn handle_download_failure(&self, spec: &RuntimeSpec, failure: &Failure) {
        let runtime = spec.runtime;
        let (stage, installed_version) = {
            let state = self.lock();
            if state.cancelled.contains(runtime) || (state.stopping && failure.aborted) {
                return;
            }
            (state.stages.get(runtime).copied().unwrap_or(Stage::Prepare), state.statuses[runtime].version.clone())
        };
        if !failure.aborted {
            tracing::warn!(
                target: "provider-runtimes",
                runtime,
                version = %spec.version,
                installed_version = ?installed_version,
                stage = stage.as_str(),
                cause = %log_cause(failure),
                "Provider runtime update failed."
            );
        }
        let message = if failure.aborted {
            crate::texts::text("status.provider.downloadStopped")
        } else if !crate::texts::matching_source_keys(&failure.message).is_empty() {
            crate::secrets::redact(&failure.message)
        } else {
            crate::texts::text("status.provider.downloadFailed")
        };
        self.change(|state| {
            let version = state.statuses[runtime].version.clone();
            state.statuses.insert(runtime, Status { phase: Phase::DownloadError, progress: None, message: Some(message), version });
        });
    }

    /// `#removeRuntimePartialsEffect(runtime, target)`.
    async fn remove_runtime_partials(&self, runtime: &str, target: Target) {
        let prefix = format!("{runtime}-{}-", target.as_str());
        let downloads = self.0.downloads.clone();
        let _ = crate::archive::blocking(move || {
            for name in files::names(&downloads) {
                if name.starts_with(&prefix) && (name.ends_with(".partial") || name.ends_with(".partial.json")) {
                    let _ = std::fs::remove_file(downloads.join(name));
                }
            }
            Ok(())
        })
        .await;
    }

    /// `#removePartialEffect(spec)`.
    async fn remove_partial(&self, spec: &RuntimeSpec) -> Result<()> {
        let (partial, metadata) = (self.partial_path(spec), self.partial_metadata_path(spec));
        crate::archive::blocking(move || {
            let first = files::rm_rf(&partial);
            let second = files::rm_rf(&metadata);
            first.and(second)
        })
        .await
    }

    /// `#removeAbandonedStagingEffect()`.
    async fn remove_abandoned_staging(&self) {
        let stale = files::now_ms() - STALE_STAGING_MS;
        for runtime in RUNTIMES {
            let root = self.runtime_root(runtime);
            for name in files::folder_names(&root) {
                if STAGING_PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
                    remove_stale_runtime_directory(root.join(name), stale).await;
                }
            }
        }
    }

    /// `#collectVersionsEffect(target, retentionMs)`.
    async fn collect_versions(&self, target: Target, retention_ms: f64) {
        let stale = files::now_ms() - retention_ms;
        let paths = self.old_version_paths(target, stale, true).await;
        self.remove_old_version_paths(paths, stale).await;
    }

    /// `#removeOldVersionPathsEffect(paths, stale)`.
    async fn remove_old_version_paths(&self, paths: Vec<PathBuf>, stale: f64) {
        let removals: Vec<_> = paths
            .into_iter()
            .map(|path| async move {
                remove_stale_runtime_directory(path.clone(), stale).await;
                if !files::exists(&path) {
                    let record = verify::record_path(&path);
                    let _ = crate::archive::blocking(move || files::rm_rf(&record)).await;
                }
            })
            .collect();
        descriptors::join_all(removals).await;
    }

    /// `#oldVersionPathsEffect(target, stale, stamp)`.
    async fn old_version_paths(&self, target: Target, stale: f64, stamp: bool) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let in_use = self.hooks().executables_in_use();
        for runtime in RUNTIMES {
            let spec = self.spec(runtime, target);
            let status = self.status_of(runtime);
            let target_root = self.target_root(runtime, target);
            if stamp && let Some(version) = &status.version {
                self.stamp_in_use(runtime, &target_root.join(version));
            }
            if stamp {
                for version in files::folder_names(&target_root) {
                    let folder = target_root.join(version);
                    if runs_from(&in_use, &folder) {
                        self.stamp_in_use(runtime, &folder);
                    }
                }
            }
            let backup = match &status.version {
                Some(version) if status.phase != Phase::Ready => working_backup(&target_root, &spec, version),
                _ => None,
            };
            if stamp && let Some(backup) = &backup {
                self.stamp_in_use(runtime, &target_root.join(backup));
            }
            out.extend(self.old_versions(&spec, backup.as_deref(), stale).into_iter().filter(|path| !runs_from(&in_use, path)));
        }
        out
    }

    /// `#oldVersionsEffect(spec, backup, stale)`.
    fn old_versions(&self, spec: &RuntimeSpec, backup: Option<&str>, stale: f64) -> Vec<PathBuf> {
        let target_root = self.target_root(spec.runtime, spec.target);
        let mut versions: Vec<String> = files::folder_names(&target_root).into_iter().filter(|name| !name.starts_with('.')).collect();
        let active = self.status_of(spec.runtime).version;
        let keep: Vec<String> = match &active {
            Some(active) => {
                let mut keep = vec![active.clone()];
                keep.extend(backup.map(str::to_owned));
                keep.extend(versions.iter().filter(|version| !older_version(version, active)).cloned());
                keep
            }
            None => {
                versions.sort_by(|a, b| compare_releases(b, a));
                let mut keep = vec![spec.version.clone()];
                keep.extend(versions.first().cloned());
                keep
            }
        };
        versions
            .into_iter()
            .filter(|version| !keep.contains(version))
            .map(|version| target_root.join(version))
            .filter(|path| files::modified_ms(path).unwrap_or(f64::INFINITY) <= stale)
            .collect()
    }

    /// `#removableVersionPathsEffect(provider, target)`.
    async fn removable_version_paths(&self, provider: &str, target: Target) -> Vec<PathBuf> {
        let target_root = self.target_root(provider, target);
        files::folder_names(&target_root)
            .into_iter()
            .filter(|name| !name.starts_with('.'))
            .map(|name| target_root.join(name))
            .filter(|path| !self.stamped_by_sibling(path))
            .collect()
    }

    /// `#stampedBySiblingEffect(path)`: another copy of the app used this folder lately.
    fn stamped_by_sibling(&self, path: &Path) -> bool {
        let stale = files::now_ms() - self.removal_retention_ms();
        let own = self.lock().own_stamps.get(path).copied().unwrap_or(f64::NEG_INFINITY) + OWN_STAMP_PRECISION_MS;
        match files::modified_ms(path) {
            Some(modified) => modified > stale.max(own),
            None => true,
        }
    }

    /// `#removeVersionsEffect(provider, target)`.
    async fn remove_versions(&self, provider: &'static str, target: Target) -> bool {
        let paths = self.removable_version_paths(provider, target).await;
        let removals: Vec<_> = paths
            .into_iter()
            .map(|path| async move {
                if self.stamped_by_sibling(&path) {
                    return true;
                }
                let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let aside = self.runtime_root(provider).join(format!(".replaced-{}-{name}-{}", target.as_str(), files::random_hex()));
                match verify::rename_if_present(&path, &aside).await {
                    Ok(true) => {}
                    _ => return !files::exists(&path),
                }
                self.lock().own_stamps.remove(&path);
                let record = verify::record_path(&path);
                let _ = crate::archive::blocking(move || {
                    let _ = files::rm_rf(&record);
                    files::rm_rf(&aside)
                })
                .await;
                true
            })
            .collect();
        let removed = descriptors::join_all(removals).await;
        self.remove_runtime_partials(provider, target).await;
        let status = match self.inspect(provider, false).await {
            Ok(status) => status,
            Err(_) => self.status_of(provider),
        };
        self.set_status(provider, status);
        removed.into_iter().all(|removed| removed)
    }
}

enum Replace {
    Committed,
    Adopted,
    Moved,
}

/// `recordedSpec(pinned, version)`: an install folder of a newer release, checked by its install record.
fn recorded_spec(pinned: &RuntimeSpec, version: &str) -> RuntimeSpec {
    RuntimeSpec {
        version: version.to_owned(),
        package_version: version.to_owned(),
        latest: true,
        url: String::new(),
        archive_digest: None,
        ..pinned.clone()
    }
}

/// `#workingBackupEffect(targetRoot, spec, version)`: the newest older version folder with the executable.
fn working_backup(target_root: &Path, spec: &RuntimeSpec, version: &str) -> Option<String> {
    let mut versions: Vec<String> = files::folder_names(target_root).into_iter().filter(|name| older_version(name, version)).collect();
    versions.sort_by(|a, b| compare_releases(b, a));
    let names: Vec<&str> = std::iter::once(spec.executable_name.as_str()).chain(descriptors::legacy_executable_names(spec.runtime).iter().copied()).collect();
    versions.into_iter().find(|candidate| {
        names.iter().any(|name| std::fs::metadata(target_root.join(candidate).join("bin").join(name)).is_ok_and(|info| info.is_file()))
    })
}

/// `removeStaleRuntimeDirectory(path, stale)`.
async fn remove_stale_runtime_directory(path: PathBuf, stale: f64) {
    if files::modified_ms(&path).unwrap_or(f64::INFINITY) > stale {
        return;
    }
    let _ = crate::archive::blocking(move || files::rm_rf(&path)).await;
}

/// `measurePaths(paths)`.
async fn measure_paths(paths: Vec<PathBuf>) -> u64 {
    crate::archive::blocking(move || Ok(paths.iter().map(|path| verify::measure_tree(path)).sum())).await.unwrap_or(0)
}

struct PartialState {
    offset: u64,
    etag: Option<String>,
    complete: bool,
}

/// `readPartialState(partialPath, metadataPath, spec)`.
fn read_partial_state(partial: &Path, metadata_path: &Path, spec: &RuntimeSpec) -> PartialState {
    let restart = PartialState { offset: 0, etag: None, complete: false };
    let (Ok(text), Ok(info)) = (std::fs::read(metadata_path), std::fs::metadata(partial)) else { return restart };
    let Ok(metadata) = serde_json::from_slice::<Value>(&text) else { return restart };
    let Some(object) = metadata.as_object() else { return restart };
    let url = object.get("url").and_then(Value::as_str);
    let etag = object.get("etag");
    let expected = object.get("expectedBytes").and_then(Value::as_f64);
    let size = info.len();
    if url != Some(spec.url.as_str())
        || !matches!(etag, Some(Value::Null | Value::String(_)))
        || expected != Some(spec.download_bytes as f64)
        || size == 0
        || size > spec.download_bytes
    {
        return restart;
    }
    if size == spec.download_bytes {
        return PartialState { complete: true, ..restart };
    }
    PartialState { offset: size, etag: etag.and_then(Value::as_str).map(str::to_owned), complete: false }
}

/// `isValidPartialResponse(response, offset, expectedBytes, previousEtag)`.
fn is_valid_partial_response(response: &Response, offset: u64, expected_bytes: u64, previous_etag: Option<&str>) -> bool {
    if response.status != 206 {
        return false;
    }
    if let Some(previous) = previous_etag.filter(|etag| !etag.is_empty())
        && response.header("etag").as_deref() != Some(previous)
    {
        return false;
    }
    let Some(range) = response.header("content-range") else { return false };
    let Some(rest) = range.strip_prefix("bytes ") else { return false };
    let Some((span, total)) = rest.split_once('/') else { return false };
    let Some((start, end)) = span.split_once('-') else { return false };
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(start) || !digits(end) || !digits(total) {
        return false;
    }
    let (Ok(start), Ok(end), Ok(total)) = (start.parse::<f64>(), end.parse::<f64>(), total.parse::<f64>()) else { return false };
    start == offset as f64 && end >= start && end < total && total == expected_bytes as f64
}

/// The free bytes of the file system of `path` (`statfs`: `bavail * bsize`).
fn available_disk_bytes(path: &Path) -> std::io::Result<u64> {
    #[cfg(unix)]
    {
        let info = nix::sys::statfs::statfs(path).map_err(std::io::Error::from)?;
        #[allow(clippy::unnecessary_cast)]
        Ok((info.blocks_available() as u64).saturating_mul(info.block_size() as u64))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(u64::MAX)
    }
}

/// `logCause(error)`: the failure for the log, without the home folder and secrets.
fn log_cause(failure: &Failure) -> String {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
    let mut text = crate::secrets::redact(&failure.message);
    if home.len() > 1 {
        text = text.replace(&home, "~");
    }
    match &failure.cause {
        Some(cause) => format!("{text} (cause: {})", log_cause(cause)),
        None => text,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::http::mock::{Answer, Handler, Seen, Server};
    use crate::texts::{text, text_with};

    const LICENSE: &str = "license text\n";
    const NOTICES: &str = "notices text\n";
    const ETAG: &str = "\"e1\"";

    struct Defaults;

    impl RuntimeHooks for Defaults {}

    fn sha(bytes: &[u8]) -> String {
        hex::encode(sha2::Sha256::digest(bytes))
    }

    fn bundled() -> Value {
        serde_json::from_str(include_str!("../../../native-runtime.lock.json")).unwrap()
    }

    /// A fake Grok CLI: a script that prints a version.
    fn fake_cli(version: &str) -> Vec<u8> {
        format!("#!/bin/sh\necho 'grok {version}'\n").into_bytes()
    }

    /// The bundled lock with the Grok artifact of darwin-arm64 replaced by `binary`.
    fn lock(binary: &[u8]) -> RuntimeLock {
        let mut value = bundled();
        let grok = &mut value["grok"];
        grok["licenseSha256"] = json!(sha(LICENSE.as_bytes()));
        grok["noticesSha256"] = json!(sha(NOTICES.as_bytes()));
        let artifact = &mut grok["artifacts"]["darwin-arm64"];
        artifact["assetSha256"] = json!(sha(binary));
        artifact["downloadBytes"] = json!(binary.len());
        artifact["installedBytes"] = json!(binary.len());
        RuntimeLock::parse(&value.to_string()).unwrap()
    }

    fn grok_version() -> String {
        bundled()["grok"]["version"].as_str().unwrap().to_owned()
    }

    fn binary_request(seen: &Seen) -> bool {
        seen.path.starts_with("/x.ai/cli/")
    }

    /// The release files of Grok; `binary` answers the asset (`None`: the asset is not found).
    fn serve(binary: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Handler {
        Arc::new(move |seen: &Seen| {
            if seen.path.ends_with("/LICENSE") {
                return Answer::new(200, LICENSE);
            }
            if seen.path.ends_with("/THIRD-PARTY-NOTICES") {
                return Answer::new(200, NOTICES);
            }
            if binary_request(seen) {
                return binary(seen);
            }
            Answer::new(404, "")
        })
    }

    fn manager(root: &Path, server: &Server, lock: RuntimeLock) -> ProviderRuntimeManager {
        let mut options = ManagerOptions::new(root.join("runtimes"), Some(root.join("downloads")), Arc::new(Defaults));
        options.platform = "darwin".into();
        options.architecture = "arm64".into();
        options.http = HttpClient::new(Some(server.rewrite()));
        options.lock = Arc::new(lock);
        options.available_disk_bytes = Some(Arc::new(|_| Ok(u64::MAX / 4)));
        ProviderRuntimeManager::new(options)
    }

    fn grok(manager: &ProviderRuntimeManager) -> Value {
        manager.get_status()["providers"]["grok"].clone()
    }

    #[tokio::test]
    async fn a_download_reports_progress_verifies_and_installs() {
        let folder = tempfile::tempdir().unwrap();
        let binary = fake_cli(&grok_version());
        let served = binary.clone();
        let server = Server::start(serve(move |_| Answer::new(200, served.clone()).header("etag", ETAG))).await;
        let manager = manager(folder.path(), &server, lock(&binary));
        manager.initialize().await.unwrap();
        assert_eq!(grok(&manager)["phase"], "not-downloaded");
        let phases = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&phases);
        manager.on_status(move |snapshot| {
            let row = &snapshot["providers"]["grok"];
            seen.lock().unwrap().push((row["phase"].as_str().unwrap_or_default().to_owned(), row["progress"].clone()));
        });
        manager.download_and_wait("grok").await.unwrap();
        let row = grok(&manager);
        assert_eq!(row["phase"], "ready");
        assert_eq!(row["version"], grok_version());
        assert_eq!(row["message"], Value::Null);
        let phases = phases.lock().unwrap().clone();
        assert_eq!(phases.first().map(|(phase, _)| phase.as_str()), Some("downloading"));
        assert_eq!(phases.last().map(|(phase, _)| phase.as_str()), Some("ready"));
        assert!(phases.iter().any(|(phase, _)| phase == "finishing"));
        let executable = manager.executable_path("grok").unwrap();
        assert_eq!(std::fs::read(&executable).unwrap(), binary);
        assert!(executable.starts_with(folder.path().join("runtimes").join("grok").join("darwin-arm64")));
        let requests = server.requests();
        let asset = requests.iter().find(|seen| binary_request(seen)).unwrap();
        assert_eq!(asset.header("user-agent"), Some(USER_AGENT));
        assert_eq!(asset.header("range"), None);
        assert!(std::fs::read_dir(folder.path().join("downloads")).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn a_ready_cli_that_is_gone_is_downloaded_again() {
        let folder = tempfile::tempdir().unwrap();
        let binary = fake_cli(&grok_version());
        let served = binary.clone();
        let server = Server::start(serve(move |_| Answer::new(200, served.clone()))).await;
        let manager = manager(folder.path(), &server, lock(&binary));
        manager.initialize().await.unwrap();
        manager.download_and_wait("grok").await.unwrap();
        let executable = manager.agent_executable("grok").unwrap();
        let downloads = || server.requests().iter().filter(|seen| binary_request(seen)).count();
        manager.download_again_when_gone("grok").await.unwrap();
        assert_eq!(downloads(), 1);
        std::fs::remove_file(&executable).unwrap();
        assert_eq!(grok(&manager)["phase"], "ready");
        manager.download_again_when_gone("grok").await.unwrap();
        assert!(executable.exists());
        std::fs::remove_file(&executable).unwrap();
        manager.download_and_wait("grok").await.unwrap();
        assert!(executable.exists());
        assert_eq!(downloads(), 3);
    }

    struct Running(PathBuf);

    impl RuntimeHooks for Running {
        fn executables_in_use(&self) -> Vec<PathBuf> {
            vec![self.0.clone()]
        }
    }

    #[tokio::test]
    async fn a_version_that_still_runs_is_not_removed() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("runtimes");
        let versions = root.join("grok").join("darwin-arm64");
        for version in ["0.0.1", "0.0.2", "0.0.3"] {
            std::fs::create_dir_all(versions.join(version)).unwrap();
        }
        let hooks = Arc::new(Running(versions.join("0.0.1").join("bin").join("grok")));
        let mut options = ManagerOptions::new(root, None, hooks);
        options.platform = "darwin".into();
        options.architecture = "arm64".into();
        let manager = ProviderRuntimeManager::new(options);
        manager.collect_versions(manager.target().unwrap(), -60_000.0).await;
        let mut left = files::folder_names(&versions);
        left.sort();
        assert_eq!(left, ["0.0.1", "0.0.3"]);
    }

    struct SeesTheNewCopy(Mutex<Option<ProviderRuntimeManager>>, Arc<Mutex<Option<PathBuf>>>);

    impl RuntimeHooks for SeesTheNewCopy {
        fn update_runtime(
            &self,
            runtime: &'static str,
            install: Install,
            _cancel: CancellationToken,
            _on_wait: Box<dyn Fn() + Send + Sync>,
        ) -> BoxFuture<Result<()>> {
            let manager = self.0.lock().unwrap().clone().unwrap();
            let seen = Arc::clone(&self.1);
            Box::pin(async move {
                let installed = install();
                assert_eq!(manager.agent_executable(runtime), Some(installed.clone()));
                assert_ne!(manager.executable_path(runtime), Some(installed.clone()));
                *seen.lock().unwrap() = Some(installed);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn the_agent_service_gets_the_new_copy_before_the_status_is_ready() {
        let folder = tempfile::tempdir().unwrap();
        let binary = fake_cli("99.0.0");
        let server = Server::start(serve(|_| Answer::new(404, ""))).await;
        let seen = Arc::default();
        let hooks = Arc::new(SeesTheNewCopy(Mutex::default(), Arc::clone(&seen)));
        let mut options = ManagerOptions::new(folder.path().join("runtimes"), None, hooks.clone());
        options.platform = "darwin".into();
        options.architecture = "arm64".into();
        options.http = HttpClient::new(Some(server.rewrite()));
        let manager = ProviderRuntimeManager::new(options);
        *hooks.0.lock().unwrap() = Some(manager.clone());
        let pinned = descriptors::spec("grok", manager.target().unwrap(), &lock(&binary));
        let newer = recorded_spec(&pinned, "99.0.0");
        manager.activate(&newer, &CancellationToken::new(), false).await.unwrap();
        assert!(seen.lock().unwrap().is_some());
        assert_eq!(manager.executable_path("grok"), *seen.lock().unwrap());
    }

    #[tokio::test]
    async fn a_partial_download_resumes_with_its_etag() {
        let folder = tempfile::tempdir().unwrap();
        let binary = fake_cli(&grok_version());
        let served = binary.clone();
        let server = Server::start(serve(move |seen| {
            let Some(range) = seen.header("range") else { return Answer::new(200, served.clone()).header("etag", ETAG) };
            let start: usize = range.trim_start_matches("bytes=").trim_end_matches('-').parse().unwrap();
            let total = served.len();
            Answer::new(206, served[start..].to_vec())
                .header("etag", ETAG)
                .header("content-range", &format!("bytes {start}-{}/{total}", total - 1))
        }))
        .await;
        let lock = lock(&binary);
        let manager = manager(folder.path(), &server, lock.clone());
        manager.initialize().await.unwrap();
        let spec = descriptors::spec("grok", manager.target().unwrap(), &lock);
        let downloads = folder.path().join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let partial = downloads.join(format!("grok-darwin-arm64-{}.partial", spec.version));
        std::fs::write(&partial, &binary[..10]).unwrap();
        let metadata = json!({ "url": spec.url, "etag": ETAG, "expectedBytes": binary.len() });
        std::fs::write(format!("{}.json", partial.display()), format!("{metadata}\n")).unwrap();
        manager.download_and_wait("grok").await.unwrap();
        assert_eq!(grok(&manager)["phase"], "ready");
        let requests = server.requests();
        let asset = requests.iter().find(|seen| binary_request(seen)).unwrap();
        assert_eq!(asset.header("range"), Some("bytes=10-"));
        assert_eq!(asset.header("if-range"), Some(ETAG));
        assert_eq!(std::fs::read(manager.executable_path("grok").unwrap()).unwrap(), binary);
    }

    #[tokio::test]
    async fn a_download_with_another_digest_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let binary = fake_cli(&grok_version());
        let mut other = binary.clone();
        other[12] ^= 1;
        let server = Server::start(serve(move |_| Answer::new(200, other.clone()))).await;
        let manager = manager(folder.path(), &server, lock(&binary));
        manager.initialize().await.unwrap();
        let failure = manager.download_and_wait("grok").await.unwrap_err();
        assert_eq!(failure.message, text("error.provider.downloadIntegrity"));
        let row = grok(&manager);
        assert_eq!(row["phase"], "download-error");
        assert_eq!(row["message"], text("error.provider.downloadIntegrity"));
        assert!(std::fs::read_dir(folder.path().join("downloads")).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn an_http_failure_names_its_status() {
        let folder = tempfile::tempdir().unwrap();
        let binary = fake_cli(&grok_version());
        let server = Server::start(serve(|_| Answer::new(503, "busy"))).await;
        let manager = manager(folder.path(), &server, lock(&binary));
        manager.initialize().await.unwrap();
        manager.download_and_wait("grok").await.unwrap_err();
        let row = grok(&manager);
        assert_eq!(row["phase"], "download-error");
        assert_eq!(row["message"], text_with("error.provider.downloadHttp", &[("status", "503".to_owned())]));
    }

    #[tokio::test]
    async fn a_cli_that_reports_another_version_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let binary = fake_cli("0.0.1");
        let served = binary.clone();
        let server = Server::start(serve(move |_| Answer::new(200, served.clone()))).await;
        let manager = manager(folder.path(), &server, lock(&binary));
        manager.initialize().await.unwrap();
        manager.download_and_wait("grok").await.unwrap_err();
        let row = grok(&manager);
        assert_eq!(row["phase"], "download-error");
        assert_eq!(row["message"], text("error.provider.unexpectedVersion"));
        assert!(!manager.executable_path("grok").unwrap().exists());
    }

    #[tokio::test]
    async fn a_cancelled_download_leaves_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let binary = fake_cli(&grok_version());
        let (first, total) = (binary[..8].to_vec(), binary.len());
        let server = Server::start(serve(move |_| Answer {
            hang: true,
            ..Answer::new(200, first.clone()).header("content-length", &total.to_string())
        }))
        .await;
        let manager = manager(folder.path(), &server, lock(&binary));
        manager.initialize().await.unwrap();
        let started = manager.download("grok").await.unwrap();
        assert_eq!(started["providers"]["grok"]["phase"], "downloading");
        while grok(&manager)["progress"].as_u64().unwrap_or(0) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let snapshot = manager.cancel("grok").await.unwrap();
        let row = &snapshot["providers"]["grok"];
        assert_eq!(row["phase"], "not-downloaded");
        assert_eq!(row["message"], Value::Null);
        assert!(std::fs::read_dir(folder.path().join("downloads")).unwrap().next().is_none());
        assert!(!manager.executable_path("grok").unwrap().exists());
    }
}
