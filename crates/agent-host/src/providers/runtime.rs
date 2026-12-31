//! [`ProviderRuntime`]: the state machine of `ProviderRuntime` (`src/backend/agent/provider-runtime.ts`).
//!
//! The TS class runs on one event loop; here its state is one [`State`] behind a mutex that is never held across an
//! `.await`, and its reactions (timers, client events, background work) go to the [`Spawner`] (the agent thread in the
//! app), so the TS order of state changes and events holds. Method names keep the TS names in snake case.
//!
//! The sign-in flows (`CodexLoginFlow`, `CliLoginFlow`) are in [`sign_in`].
mod usage;
pub use usage::{OwnUsageReads, OwnUsageRequest, UsageScope, default_usage_model, normalize_account_usage};
use super::catalog::{self, ModelCatalog};
use super::cli::{self, CliError, CliInfo, CliSource, PassedOver};
use super::client::{ClientFailure, ClientHandle, ClientProcess, ClientWait, ReaderEvent, RuntimeClient, RuntimeEvent};
use super::diagnostics::{self as diag, ExitPattern, exit_pattern, is_auth_user_error};
use super::drivers;
use super::source_match::matching_source_keys;
use super::status::{self as st, FailureKind, RowPatch};
use super::{BoxFuture, ClientFactory, DriverFactory, EmptyContext, IdleHooks, ProviderContext, ProviderHooks, ProviderSink, Spawner};
use crate::host::AgentHost;
use crate::ports::SharedClient;
use crate::texts::{Param, text, text_with};
use codebot_providers::acp_flavor::OPENCODE_INTERNAL_FAILURE;
use codebot_runtime::agent_client::ClientEvent;
use codebot_runtime::js_text::utf16_head;
use codebot_runtime::redaction::redact_text;
use codebot_runtime::turn_lifecycle::causes::classify_failure;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio::time::Instant;

const START_ACCOUNT_READ_TIMEOUT: Duration = Duration::from_millis(5_000);
const CODEX_START_ACCOUNT_READ_TIMEOUT: Duration = Duration::from_millis(20_000);
const REFRESH_ACCOUNT_READ_TIMEOUT: Duration = Duration::from_millis(5_000);
const SIGN_OUT_CONFIRM_DELAY: Duration = Duration::from_millis(3_000);
const LONG_START_TIMEOUT: Duration = Duration::from_millis(180_000);
const PROVIDER_IDLE_RELEASE: Duration = Duration::from_millis(10 * 60_000);
const CODEX_IDLE_RELEASE: Duration = Duration::from_millis(30 * 60_000);
const PROVIDER_UNASSIGNED_RELEASE: Duration = Duration::from_millis(60_000);
const PROVIDER_IDLE_CHECK: Duration = Duration::from_millis(60_000);
/// `PROVIDER_RESTART_POLL_MS`.
const PROVIDER_RESTART_POLL: Duration = Duration::from_millis(1_000);
const LAUNCH_START_CONCURRENCY: usize = 2;
const SIGN_IN_FILE_POLL: Duration = Duration::from_millis(2_000);
const SIGN_IN_RECHECK_DELAYS: [Duration; 3] =
    [Duration::from_millis(5_000), Duration::from_millis(10_000), Duration::from_millis(20_000)];
const START_FAILURE_LIMIT: u32 = 3;
const STABLE_RUN: Duration = Duration::from_millis(2 * 60_000);
const FAILED_MODEL_LIST_RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(2_000), Duration::from_millis(15_000)];
const MODEL_LIST_REREAD: Duration = PROVIDER_IDLE_RELEASE;
const DIAGNOSTIC_TEXT_LIMIT: usize = 2_000;
const EXIT_DETAIL_LIMIT: usize = 300;
const PROVIDER_BACKGROUND_WORK_WAIT: Duration = Duration::from_millis(4 * 60 * 60_000);
const CUSTOM_AGENT_MODELS_LISTED: &str = "codebot/customAgentModels/listed";
const GITHUB_CONNECTOR_MCP_SERVER_ID: &str = "codebot-github";
const SPAWN_ENVIRONMENT_PROVIDERS: [&str; 11] =
    ["grok", "opencode", "antigravity", "cursor", "cline", "kimi", "devin", "copilot", "mistral", "hermes", "acp"];
const CODEX_SERVICE_UNREACHABLE: [&str; 2] =
    ["workspace routing discovery failed", "workspace routing discovery timed out"];

/// The failure of a provider operation: the TS error classes that the runtime tells apart
/// (`ProviderOperationFailed.cause`).
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderError {
    /// `CodexCliError(message, code)`.
    Cli(CliError),
    /// `ProviderSignInError`.
    SignIn(String),
    /// A failed client call (`RequestTimeoutError`, `AppServerError`, `AgentProcessExitError`, ...).
    Client(ClientFailure),
    /// `Error(message)`.
    Other(String),
}

/// `ProviderOperationFailed`.
pub type ProviderFailed = ProviderError;

impl ProviderError {
    pub fn message(&self) -> String {
        match self {
            ProviderError::Cli(error) => error.message.clone(),
            ProviderError::SignIn(message) | ProviderError::Other(message) => message.clone(),
            ProviderError::Client(failure) => failure.message(),
        }
    }

    fn is_missing_program(&self) -> bool {
        matches!(self, ProviderError::Cli(error) if error.code == "missing")
    }

    /// `isProviderTimeout(error)`.
    pub fn is_timeout(&self) -> bool {
        match self {
            ProviderError::Cli(error) => error.code == "timeout",
            ProviderError::Client(failure) => failure.is_timeout(),
            _ => false,
        }
    }

    fn failure_kind(&self) -> FailureKind {
        match self {
            ProviderError::SignIn(_) => FailureKind::SignIn,
            ProviderError::Cli(error) => FailureKind::Cli(error.code.to_string()),
            _ => FailureKind::Other,
        }
    }

    fn is_process_exit(&self) -> bool {
        matches!(self, ProviderError::Client(ClientFailure::ProcessExit { .. }))
    }
}

impl From<ProviderError> for crate::error::AgentError {
    fn from(error: ProviderError) -> Self {
        crate::error::AgentError::new(error.message())
    }
}

impl From<CliError> for ProviderError {
    fn from(error: CliError) -> Self {
        ProviderError::Cli(error)
    }
}

impl From<ClientFailure> for ProviderError {
    fn from(failure: ClientFailure) -> Self {
        match failure {
            ClientFailure::SignIn(message) => ProviderError::SignIn(message),
            other => ProviderError::Client(other),
        }
    }
}

/// The settings of a runtime (the constructor options of TS).
#[derive(Debug, Clone)]
pub struct ProviderRuntimeOptions {
    pub off_providers: Vec<String>,
    pub installed_cli_providers: Vec<String>,
    pub preferred_provider: String,
    pub preferred_model: Option<String>,
    pub request_timeout: Duration,
    pub long_start_timeout: Duration,
    /// The runtime of the client process I/O and of the engines' blocking client calls (`None`: the multi-thread
    /// runtime of the caller of [`ProviderRuntime::new`], else a shared one; see [`super::client::io_handle`]).
    pub io: Option<tokio::runtime::Handle>,
    /// `developmentDefaults` of the agent service (`appVariant === "dev"`): a new agent of the built-in default
    /// preference starts on a development model ([`super::model_choice::development_starting_model`]).
    pub development_defaults: bool,
}

impl Default for ProviderRuntimeOptions {
    fn default() -> Self {
        Self {
            off_providers: Vec::new(),
            installed_cli_providers: Vec::new(),
            preferred_provider: "codex".into(),
            preferred_model: None,
            request_timeout: Duration::from_millis(30_000),
            long_start_timeout: LONG_START_TIMEOUT,
            io: None,
            development_defaults: false,
        }
    }
}

/// A `Deferred` of TS: the end of a pending operation that others wait for.
#[derive(Clone)]
struct Completion<T: Clone> {
    id: u64,
    sender: Arc<watch::Sender<Option<T>>>,
}

impl<T: Clone + Send + Sync + 'static> Completion<T> {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self { id: NEXT.fetch_add(1, Ordering::Relaxed), sender: Arc::new(watch::channel(None).0) }
    }

    fn finish(&self, value: T) {
        self.sender.send_replace(Some(value));
    }

    async fn wait(&self) -> Option<T> {
        let mut receiver = self.sender.subscribe();
        let value = receiver.wait_for(Option::is_some).await.ok()?;
        value.clone()
    }

    fn same(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

type StartCompletion = Completion<Result<(), ProviderError>>;

struct PendingStart {
    runtime: Arc<ProviderRuntime>,
    completion: StartCompletion,
    providers: Vec<String>,
    exit: Option<Result<(), ProviderError>>,
}

impl PendingStart {
    fn end(mut self, exit: Result<(), ProviderError>) {
        self.exit = Some(exit);
    }
}

impl Drop for PendingStart {
    fn drop(&mut self) {
        {
            let mut state = self.runtime.state();
            for provider in &self.providers {
                if state.provider_starts.get(provider).is_some_and(|start| start.same(&self.completion)) {
                    state.provider_starts.remove(provider);
                }
            }
        }
        let first = self.providers.first().map(String::as_str).unwrap_or_default();
        let exit = self.exit.take().unwrap_or_else(|| Err(ended_early(first)));
        self.completion.finish(exit);
    }
}

struct PendingCommand {
    runtime: Arc<ProviderRuntime>,
    completion: StartCompletion,
    provider: String,
    exit: Option<Result<(), ProviderError>>,
}

impl Drop for PendingCommand {
    fn drop(&mut self) {
        {
            let mut state = self.runtime.state();
            if state.connection_commands.get(&self.provider).is_some_and(|command| command.same(&self.completion)) {
                state.connection_commands.remove(&self.provider);
            }
        }
        let exit = self.exit.take().unwrap_or_else(|| Err(ended_early(&self.provider)));
        self.completion.finish(exit);
    }
}

fn ended_early(provider: &str) -> ProviderError {
    ProviderError::Other(with_provider("error.provider.cliNotReady", provider))
}

/// A `setTimeout` of TS: cleared by [`Timer::clear`].
struct Timer {
    id: u64,
    task: tokio::task::AbortHandle,
}

impl Timer {
    fn clear(&self) {
        self.task.abort();
    }
}

struct LastError {
    message: String,
    at: f64,
    serial: u64,
}

#[derive(Default)]
struct Recheck {
    attempts: usize,
    timer: Option<Timer>,
}

struct SignInFile {
    paths: Vec<String>,
    seen: String,
}

/// A JavaScript `Set` of provider ids: the insertion order is kept.
#[derive(Default, Clone)]
struct OrderedSet(Vec<String>);

impl OrderedSet {
    fn contains(&self, id: &str) -> bool {
        self.0.iter().any(|item| item == id)
    }

    fn insert(&mut self, id: String) -> bool {
        if self.contains(&id) {
            return false;
        }
        self.0.push(id);
        true
    }

    fn remove(&mut self, id: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|item| item != id);
        self.0.len() != before
    }

    fn iter(&self) -> std::slice::Iter<'_, String> {
        self.0.iter()
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// The fields of the TS class.
struct State {
    status: Map<String, Value>,
    off: HashSet<String>,
    setting_off: HashSet<String>,
    project_on: OrderedSet,
    installed_chosen: HashSet<String>,
    installed_fallback: HashSet<String>,
    /// `#clients`, in insertion order (a JavaScript `Map`).
    clients: Vec<(String, Arc<ClientHandle>)>,
    cli: HashMap<String, CliInfo>,
    cli_sources: HashMap<String, (CliSource, bool)>,
    passed_over: HashMap<String, PassedOver>,
    accounts: HashMap<String, Map<String, Value>>,
    provider_starts: HashMap<String, StartCompletion>,
    connection_commands: HashMap<String, StartCompletion>,
    replacing_cli: HashSet<String>,
    /// `#restartsWhenIdle`: the providers whose restart waits for the end of their turns, with the timer of the next look.
    idle_restarts: HashMap<String, Option<Timer>>,
    /// `#restartsKeepingTurns` with `#restartWaitsSince`: the waiting restarts that do not hold new turns.
    restarts_keeping_turns: HashMap<String, Instant>,
    /// The start settings of a provider's process (its handle id), as [`catalog::read_source`] read them last.
    start_settings: HashMap<String, (u64, String)>,
    /// `#removingCustomRuntime`.
    removing_custom_runtime: bool,
    released: OrderedSet,
    environment_reload_pending: HashSet<String>,
    environment_reload_waits_since: HashMap<String, Instant>,
    last_used: HashMap<String, Instant>,
    compaction_modes: HashMap<String, String>,
    last_errors: HashMap<String, LastError>,
    error_serial: u64,
    relisting: HashSet<String>,
    late_relists: HashSet<String>,
    held_list_timeouts: HashMap<String, ClientFailure>,
    relisted_after_failure: HashSet<u64>,
    restart_attempts: HashMap<String, u32>,
    sign_in_rechecks: HashMap<String, Recheck>,
    start_failures: HashMap<String, u32>,
    start_waits_for_user: HashSet<String>,
    slow_starts: HashMap<String, Duration>,
    activated_at: HashMap<String, Instant>,
    restart_timers: HashMap<String, Timer>,
    exit_recovery: HashSet<String>,
    activations: HashMap<String, u64>,
    config_revisions: HashMap<u64, u64>,
    disposals: u64,
    launch_starts_pending: bool,
    provider_refresh: Option<Completion<Result<Value, ProviderError>>>,
    models_read_at: Option<Instant>,
    preferred_provider: String,
    preferred_model: Option<String>,
    catalog: ModelCatalog,
    idle_check: Option<Timer>,
    sign_in_check: Option<Timer>,
    sign_in_files: Vec<(String, SignInFile)>,
    reported_mcp_failures: HashSet<String>,
    /// The clients whose events the runtime reads (by handle id), and their engine clients.
    bound: Vec<(u64, Weak<ClientHandle>)>,
    /// The clients whose events the host's reader hands to [`ProviderRuntime::client_event`].
    host_reads: HashSet<u64>,
    /// The `exit` of a client with its crash record, until the runtime reads it.
    exits: HashMap<u64, RuntimeEvent>,
    echo_readers: HashMap<u64, diag::AcpRequestEchoReader>,
}

impl State {
    fn client(&self, provider: &str) -> Option<Arc<ClientHandle>> {
        self.clients.iter().find(|(id, _)| id == provider).map(|(_, client)| Arc::clone(client))
    }

    fn has_client(&self, provider: &str) -> bool {
        self.clients.iter().any(|(id, _)| id == provider)
    }

    fn set_client(&mut self, provider: &str, client: Arc<ClientHandle>) {
        match self.clients.iter_mut().find(|(id, _)| id == provider) {
            Some(entry) => entry.1 = client,
            None => self.clients.push((provider.to_string(), client)),
        }
    }

    fn delete_client(&mut self, provider: &str) {
        self.clients.retain(|(id, _)| id != provider);
    }

    fn is_current(&self, provider: &str, client: &ClientHandle) -> bool {
        self.clients.iter().any(|(id, current)| id == provider && current.id == client.id)
    }

    fn row(&self, provider: &str) -> Option<Map<String, Value>> {
        st::provider_row(&self.status, provider).cloned()
    }

    fn providers(&self) -> Vec<Value> {
        st::provider_rows(&self.status)
    }

    fn capabilities_with(&self, changes: &[(&str, &str)]) -> Value {
        let mut capabilities = self.status.get("capabilities").and_then(Value::as_object).cloned().unwrap_or_default();
        for (key, value) in changes {
            capabilities.insert((*key).to_string(), json!(value));
        }
        Value::Object(capabilities)
    }

    fn email(&self, provider: &str) -> Value {
        self.accounts.get(provider).and_then(|account| account.get("email")).cloned().unwrap_or(Value::Null)
    }

    fn cli_version(&self, provider: &str) -> Option<String> {
        self.cli.get(provider).map(|cli| cli.version.clone())
    }

    fn start_stopped(&self, provider: &str) -> bool {
        self.start_failures.get(provider).copied().unwrap_or(0) >= START_FAILURE_LIMIT
            && self.start_waits_for_user.contains(provider)
    }

    fn start_paused(&self, provider: &str) -> bool {
        self.start_failures.get(provider).copied().unwrap_or(0) >= START_FAILURE_LIMIT && !self.has_client(provider)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read<T: ?Sized + Send + Sync>(lock: &RwLock<Arc<T>>) -> Arc<T> {
    Arc::clone(&lock.read().unwrap_or_else(PoisonError::into_inner))
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as f64).unwrap_or(0.0)
}

fn label(provider: &str) -> &'static str {
    drivers::provider_name(provider)
}

pub fn with_provider(key: &str, provider: &str) -> String {
    text_with(key, &[("provider", Param::Text(label(provider)))])
}

/// `shortenDiagnostic(message)`.
fn shorten(message: &str) -> String {
    utf16_head(message, DIAGNOSTIC_TEXT_LIMIT)
}

/// `userMustFixStart(reason)`.
fn user_must_fix_start(reason: Option<&str>) -> bool {
    let Some(reason) = reason else { return false };
    [
        "error.provider.realtimeLimitZero",
        "error.provider.cpuUnsupported",
        "error.provider.largeMemoryPages",
        "error.provider.ipv6Missing",
        "error.provider.geminiSettingsUnreadable",
        "error.provider.geminiAccountSettingsUnreadable",
        "error.provider.grokDefaultModelNotAllowed",
    ]
    .iter()
    .any(|key| text(key) == reason)
}

/// `signInFileVersion(paths)`.
fn sign_in_file_version(paths: &[String]) -> String {
    paths
        .iter()
        .map(|path| match std::fs::metadata(path) {
            Ok(metadata) => {
                #[cfg(unix)]
                let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
                #[cfg(not(unix))]
                let inode = 0;
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0);
                format!("{inode}:{}:{}", metadata.len(), crate::texts::js_number(modified))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing".to_string(),
            Err(_) => "unreadable".to_string(),
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// `driver.signInFiles?.()`: the files that a sign-in outside of the app changes.
fn sign_in_files(provider: &str) -> Vec<String> {
    use super::confinement as folders;
    let env = folders::Env(&[]);
    let (folder, names): (String, &[&str]) = match provider {
        "pi" => (folders::pi_agent_directory(&env), &["auth.json", "models.json"]),
        "codex" => {
            let home = std::env::var("CODEX_HOME").ok().map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
            (home.unwrap_or_else(|| cli::home().join(".codex").display().to_string()), &["auth.json"])
        }
        "grok" => (folders::grok_home(&env), &["auth.json"]),
        "devin" => (folders::devin_data_directory(&env), &["credentials.toml"]),
        "copilot" => (folders::copilot_home(&env), &["config.json"]),
        "mistral" => (folders::mistral_home(&env), &[".env", "config.toml"]),
        "hermes" => (folders::hermes_home(&env), &["auth.json", ".env", "config.yaml"]),
        _ => return Vec::new(),
    };
    names.iter().map(|name| std::path::Path::new(&folder).join(name).display().to_string()).collect()
}

/// The options of `#connect`.
#[derive(Default)]
struct ConnectOptions {
    preserve_check_errors: bool,
    refresh_runtime_in_background: bool,
    notify_ready: Option<bool>,
    start_timeout: Option<Duration>,
    prefer_installed: Option<bool>,
    concurrency: Option<usize>,
    others_follow: bool,
    after_starts: Option<Box<dyn FnOnce() + Send>>,
    skip_ready_hook: bool,
}

/// The options of `#startProvider`.
#[derive(Default, Clone)]
struct StartOptions {
    notify_ready: Option<bool>,
    preserve_check_errors: bool,
    refresh_runtime_in_background: bool,
    start_timeout: Option<Duration>,
}

/// `hooks.bindClient`: the engine side of a new client.
pub type BindClient = Box<dyn Fn(&Arc<AgentHost>, &SharedClient) + Send + Sync>;

/// How the runtime finds a provider CLI (`findCli` / `chooseInstalledFirst` of `src/backend/cli.ts`, which
/// `#resolveProviderCli` calls): the real lookup ([`SystemCli`]), or fixed CLIs in a test that must not run a CLI of the
/// computer.
pub trait CliLookup: Send + Sync {
    /// `chooseInstalledFirst(cliProvider, { bundled, preferInstalled, installedChosen })`.
    fn choose(
        &self,
        cli_provider: &str,
        bundled: Option<String>,
        prefer_installed: bool,
        installed_chosen: bool,
    ) -> BoxFuture<Result<cli::InstalledFirstChoice, CliError>>;
}

mod accounts;
mod cli_update;
mod custom_usage;
mod side_client;
pub(super) mod sign_in;
mod sign_out;
pub use accounts::provider_has_accounts;
pub use sign_in::{OpenPage, normalize_pasted_code};

/// The CLI lookup of the app: the login shell's `PATH`, the copy in the app, the usual install folders.
pub struct SystemCli;

impl CliLookup for SystemCli {
    fn choose(
        &self,
        cli_provider: &str,
        bundled: Option<String>,
        prefer_installed: bool,
        installed_chosen: bool,
    ) -> BoxFuture<Result<cli::InstalledFirstChoice, CliError>> {
        let cli_provider = cli_provider.to_string();
        Box::pin(async move {
            cli::choose_installed_first(&cli_provider, bundled.as_deref(), prefer_installed, installed_chosen).await
        })
    }
}

pub struct ProviderRuntime {
    me: Weak<ProviderRuntime>,
    state: Mutex<State>,
    hooks: RwLock<Arc<dyn ProviderHooks>>,
    context: RwLock<Arc<dyn ProviderContext>>,
    visibility: RwLock<Arc<dyn super::ModelVisibility>>,
    factory: RwLock<Arc<dyn ClientFactory>>,
    cli_lookup: RwLock<Arc<dyn CliLookup>>,
    bind: RwLock<Option<Arc<BindClient>>>,
    host: RwLock<Weak<AgentHost>>,
    sink: Arc<dyn ProviderSink>,
    spawner: Spawner,
    io: tokio::runtime::Handle,
    request_timeout: Duration,
    long_start_timeout: Duration,
    /// `#providerActivation` (a semaphore of one).
    activation: tokio::sync::Mutex<()>,
    /// `#providerUseChanges` of `AgentService` (a semaphore of one): the app-wide provider on/off switch and the
    /// project provider changes run one at a time.
    use_changes: tokio::sync::Mutex<()>,
    sign_in_waits: super::sign_in_waits::SignInWaits,
    development_defaults: bool,
    /// The service state of the failover (`#poolReads`, `#poolReading`, `#haikuSkipped` of `AgentService`).
    failover: Mutex<super::failover::FailoverState>,
    /// `#profileClients`: the one-shot generation clients that run now.
    profile_clients: crate::profile::clients::ProfileClients,
    /// `#poolInUse`: the account of each pool that the agents use now.
    pool_in_use: Mutex<HashMap<String, Option<String>>>,
    /// Every client handle this runtime made, apart from its state lock ([`ProviderRuntime::describe_client`]).
    described: Mutex<Vec<Weak<ClientHandle>>>,
    /// The kept usage readings (`usage.rs`) and the direct reads of OpenCode and Kimi.
    usage: Mutex<usage::UsageState>,
    own_reads: RwLock<Arc<dyn usage::OwnUsageReads>>,
    custom_usage: custom_usage::CustomAgentUsage,
    /// The sign-ins that run now (`#codexLogin`, `#cliLogin`).
    sign_ins: sign_in::SignIns,
    accounts: accounts::Accounts,
}

impl ProviderRuntime {
    pub fn new(options: ProviderRuntimeOptions, sink: Arc<dyn ProviderSink>, spawner: Spawner) -> Arc<Self> {
        let off: HashSet<String> = options.off_providers.iter().cloned().collect();
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            state: Mutex::new(State {
                status: st::initial_status(),
                off: off.clone(),
                setting_off: off,
                project_on: OrderedSet::default(),
                installed_chosen: options.installed_cli_providers.iter().cloned().collect(),
                installed_fallback: HashSet::new(),
                clients: Vec::new(),
                cli: HashMap::new(),
                cli_sources: HashMap::new(),
                passed_over: HashMap::new(),
                accounts: HashMap::new(),
                provider_starts: HashMap::new(),
                connection_commands: HashMap::new(),
                replacing_cli: HashSet::new(),
                idle_restarts: HashMap::new(),
                restarts_keeping_turns: HashMap::new(),
                start_settings: HashMap::new(),
                removing_custom_runtime: false,
                released: OrderedSet::default(),
                environment_reload_pending: HashSet::new(),
                environment_reload_waits_since: HashMap::new(),
                last_used: HashMap::new(),
                compaction_modes: HashMap::new(),
                last_errors: HashMap::new(),
                error_serial: 0,
                relisting: HashSet::new(),
                late_relists: HashSet::new(),
                held_list_timeouts: HashMap::new(),
                relisted_after_failure: HashSet::new(),
                restart_attempts: HashMap::new(),
                sign_in_rechecks: HashMap::new(),
                start_failures: HashMap::new(),
                start_waits_for_user: HashSet::new(),
                slow_starts: HashMap::new(),
                activated_at: HashMap::new(),
                restart_timers: HashMap::new(),
                exit_recovery: HashSet::new(),
                activations: HashMap::new(),
                config_revisions: HashMap::new(),
                disposals: 0,
                launch_starts_pending: false,
                provider_refresh: None,
                models_read_at: None,
                preferred_provider: options.preferred_provider.clone(),
                preferred_model: options.preferred_model.clone(),
                catalog: ModelCatalog::default(),
                idle_check: None,
                sign_in_check: None,
                sign_in_files: Vec::new(),
                reported_mcp_failures: HashSet::new(),
                bound: Vec::new(),
                host_reads: HashSet::new(),
                exits: HashMap::new(),
                echo_readers: HashMap::new(),
            }),
            hooks: RwLock::new(Arc::new(IdleHooks)),
            context: RwLock::new(Arc::new(EmptyContext)),
            visibility: RwLock::new(Arc::new(super::AllModelsVisible)),
            factory: RwLock::new(Arc::new(DriverFactory::default())),
            cli_lookup: RwLock::new(Arc::new(SystemCli)),
            bind: RwLock::new(None),
            host: RwLock::new(Weak::new()),
            sink,
            spawner,
            io: super::client::io_handle(options.io.clone()),
            request_timeout: options.request_timeout,
            long_start_timeout: options.long_start_timeout,
            activation: tokio::sync::Mutex::new(()),
            use_changes: tokio::sync::Mutex::new(()),
            sign_in_waits: super::sign_in_waits::SignInWaits::default(),
            development_defaults: options.development_defaults,
            failover: Mutex::new(super::failover::FailoverState::default()),
            profile_clients: crate::profile::clients::ProfileClients::default(),
            pool_in_use: Mutex::new(HashMap::new()),
            described: Mutex::new(Vec::new()),
            usage: Mutex::new(usage::UsageState::default()),
            own_reads: RwLock::new(Arc::new(usage::NetworkUsageReads)),
            custom_usage: custom_usage::CustomAgentUsage::default(),
            sign_ins: sign_in::SignIns::default(),
            accounts: accounts::Accounts::default(),
        })
    }

    pub fn set_hooks(&self, hooks: Arc<dyn ProviderHooks>) {
        *self.hooks.write().unwrap_or_else(PoisonError::into_inner) = hooks;
    }

    pub fn set_context(&self, context: Arc<dyn ProviderContext>) {
        *self.context.write().unwrap_or_else(PoisonError::into_inner) = context;
    }

    /// `signInWaits`: the agents whose work waits for a provider sign-in.
    pub fn sign_in_waits(&self) -> &super::sign_in_waits::SignInWaits {
        &self.sign_in_waits
    }

    /// `developmentDefaults` of the agent service.
    pub fn development_defaults(&self) -> bool {
        self.development_defaults
    }

    /// The failover state of the service ([`super::failover`]). Do not hold it across an await.
    pub(crate) fn failover_state(&self) -> MutexGuard<'_, super::failover::FailoverState> {
        lock(&self.failover)
    }

    /// The capabilities and the optional members of a client of this runtime, without its lock and without the
    /// runtime's state lock (a caller may hold either). `None` for a client that this runtime did not make or that
    /// has ended.
    pub fn describe_client(
        &self,
        client: &SharedClient,
    ) -> Option<(codebot_runtime::agent_client::Capabilities, codebot_runtime::agent_client::ClientMembers)> {
        let handle = self.described_handle(client)?;
        Some((handle.client.capabilities(), handle.client.members()))
    }

    /// The handle of `client` from the registry of [`ProviderRuntime::describe_client`].
    fn described_handle(&self, client: &SharedClient) -> Option<Arc<ClientHandle>> {
        let mut described = lock(&self.described);
        described.retain(|handle| handle.strong_count() > 0);
        described.iter().filter_map(Weak::upgrade).find(|handle| handle.is(client))
    }

    /// Adds a new client handle to the registry of [`ProviderRuntime::describe_client`].
    fn describe(&self, handle: &Arc<ClientHandle>, cli: &CliInfo) {
        handle.set_executable(&cli.executable);
        lock(&self.described).push(Arc::downgrade(handle));
    }

    pub fn running_clis(&self) -> Vec<std::path::PathBuf> {
        let handles: Vec<Arc<ClientHandle>> = lock(&self.described).iter().filter_map(Weak::upgrade).collect();
        handles.iter().filter_map(|handle| handle.running_executable()).collect()
    }

    /// The model visibility of the host settings (PROV-ADMIN's `ModelVisibility`; default: every model shows).
    pub fn set_model_visibility(&self, visibility: Arc<dyn super::ModelVisibility>) {
        *self.visibility.write().unwrap_or_else(PoisonError::into_inner) = visibility;
    }

    pub fn model_visibility(&self) -> Arc<dyn super::ModelVisibility> {
        Arc::clone(&self.visibility.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn set_client_factory(&self, factory: Arc<dyn ClientFactory>) {
        *self.factory.write().unwrap_or_else(PoisonError::into_inner) = factory;
    }

    /// The CLI lookup (default: [`SystemCli`]).
    pub fn set_cli_lookup(&self, lookup: Arc<dyn CliLookup>) {
        *self.cli_lookup.write().unwrap_or_else(PoisonError::into_inner) = lookup;
    }

    /// The host whose agent thread runs the engine side of the clients ([`ProviderRuntime::set_bind_client`]); its
    /// agents, turns and queues answer the runtime's hooks ([`super::host_hooks::HostProviderHooks`]).
    pub fn attach_host(&self, host: &Arc<AgentHost>) {
        *self.host.write().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(host);
        self.set_hooks(Arc::new(super::host_hooks::HostProviderHooks::new(Arc::downgrade(host))));
    }

    /// `hooks.bindClient(client)`: called for each new client before its first event can be read. Once a client is
    /// bound, its reader owns `next_event()` and calls [`ProviderRuntime::client_event`] for each event, after the
    /// service's own listeners. Without it, the runtime reads the events itself.
    pub fn set_bind_client(&self, bind: BindClient) {
        *self.bind.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(bind));
    }

    fn hooks(&self) -> Arc<dyn ProviderHooks> {
        read(&self.hooks)
    }

    /// The app's `customProviderChanges.save(input)` (the transfer settings' `saveCustomProvider`).
    pub async fn save_custom_provider(&self, input: Value) -> Result<Value, String> {
        self.context().save_custom_provider(input).await
    }

    /// The app's context with the host's parts (MCP servers, history store: [`super::host_context`]).
    pub(crate) fn context(&self) -> Arc<dyn ProviderContext> {
        let host = self.host.read().unwrap_or_else(PoisonError::into_inner).clone();
        Arc::new(super::host_context::HostContext::new(read(&self.context), host))
    }

    fn arc(&self) -> Arc<Self> {
        self.me.upgrade().expect("the provider runtime is alive")
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Runs `job` through the spawner (`Effect.runFork(... forkIn(this.#scope))`).
    fn fork(&self, job: impl std::future::Future<Output = ()> + Send + 'static) {
        (self.spawner)(Box::pin(job));
    }

    /// `setTimeout(job, delay)`: the job runs through the spawner.
    fn timer(&self, delay: Duration, job: impl FnOnce(Arc<Self>) -> BoxFuture<()> + Send + 'static) -> Timer {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let me = self.me.clone();
        let spawner = Arc::clone(&self.spawner);
        let task = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(runtime) = me.upgrade() {
                spawner(job(runtime));
            }
        });
        Timer { id: NEXT.fetch_add(1, Ordering::Relaxed), task: task.abort_handle() }
    }

    fn redact_mcp(&self, value: &str) -> String {
        self.context().redact_mcp(value)
    }

    // ----- status -----

    /// `status()`.
    pub fn status(&self) -> Value {
        let context = self.context();
        let hooks = self.hooks();
        let state = self.state();
        let mut status = state.status.clone();
        let Some(Value::Array(rows)) = status.get("providers").cloned() else { return Value::Object(status) };
        let mut available: HashSet<String> = HashSet::new();
        let rows: Vec<Value> = rows
            .into_iter()
            .map(|row| {
                let Value::Object(row) = row else { return row };
                let id = row.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                if !state.off.contains(&id) && st::row_state(&row) == Some("available") {
                    available.insert(id.clone());
                }
                if state.off.contains(&id) {
                    return json!({ "id": id, "state": "not-started", "version": null, "message": null, "off": true });
                }
                let resolved = state.cli.get(&id).map(|cli| (cli.source, cli.incomplete)).or_else(|| state.cli_sources.get(&id).copied());
                let source = resolved.map(|(source, _)| source);
                let passed_over = state.passed_over.get(&id);
                let last_error = state.last_errors.get(&id);
                let unverified = id == "muse"
                    && st::row_state(&row) == Some("available")
                    && state.accounts.get(&id).and_then(|account| account.get("type")).and_then(Value::as_str)
                        == Some("muse-unverified");
                let mut next = row.clone();
                if unverified {
                    next.insert("state".into(), json!("sign-in-required"));
                    next.insert("message".into(), json!(text("error.provider.museAuthUnverified")));
                }
                if let Some(source) = source {
                    next.insert("cliSource".into(), json!(source.as_str()));
                }
                if source == Some(CliSource::System) && resolved.is_some_and(|(_, incomplete)| incomplete) {
                    next.insert("cliIncomplete".into(), json!(true));
                }
                if let (Some(passed_over), Some(source)) = (passed_over, source)
                    && passed_over.source != source
                {
                    next.insert("otherCliVersion".into(), json!(passed_over.version));
                }
                if let Some(last_error) = last_error {
                    next.insert("lastError".into(), json!(last_error.message));
                    next.insert("lastErrorAt".into(), json!(last_error.at));
                }
                let api_key_in_use = (id == "antigravity" && context.api_key("antigravity").is_some())
                    || (id == "codex"
                        && state.accounts.get("codex").and_then(|account| account.get("type")).and_then(Value::as_str)
                            == Some("apiKey"))
                    || (id == "muse" && context.api_key("muse").is_some());
                if api_key_in_use {
                    next.insert("apiKeyInUse".into(), json!(true));
                }
                if let Some(source) = state.catalog.source(&id) {
                    next.insert("modelSource".into(), source);
                }
                if drivers::is_custom_provider_harness(&id)
                    && let Some(pending) = hooks.endpoints_pending(&id)
                {
                    next.insert("endpointsPending".into(), json!(pending));
                }
                if state.setting_off.contains(&id) {
                    next.insert("off".into(), json!(true));
                }
                if state.idle_restarts.contains_key(&id) {
                    next.insert("restartPending".into(), json!(true));
                }
                Value::Object(next)
            })
            .collect();
        // The account parts read the state again (`account_rows`, `account_pool_value`): the state lock is a std
        // mutex, so they run after it is released, else the status read deadlocks once a provider is available.
        drop(state);
        let rows: Vec<Value> = rows
            .into_iter()
            .map(|row| {
                let Value::Object(mut next) = row else { return row };
                let id = next.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                if available.contains(&id)
                    && id != "acp"
                    && let Some(accounts) = self.account_rows(&id, next.get("email").cloned().unwrap_or(Value::Null))
                {
                    next.insert("accounts".into(), Value::Array(accounts));
                    if id == "codex"
                        && let Some(live_voice) = self.live_voice_account()
                    {
                        next.insert("liveVoiceAccount".into(), json!(live_voice));
                    }
                    if let Some(pool) = self.account_pool_value(&id) {
                        next.insert("accountPool".into(), pool);
                    }
                    if let Some(used) = self.account_use_value(&id) {
                        next.insert("accountUse".into(), used);
                    }
                }
                Value::Object(next)
            })
            .collect();
        status.insert("providers".into(), Value::Array(rows));
        Value::Object(status)
    }

    /// `#setStatus(patch)`.
    fn set_status(&self, patch: Map<String, Value>) {
        let mut available: Vec<String> = Vec::new();
        let mut unready = false;
        {
            let mut state = self.state();
            if let Some(Value::Array(rows)) = patch.get("providers") {
                for row in rows.iter().filter_map(Value::as_object) {
                    let id = row.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                    let current = state.row(&id);
                    let current_state = current.as_ref().and_then(|current| st::row_state(current).map(String::from));
                    if st::row_state(row) == Some("not-installed") {
                        state.last_errors.remove(&id);
                    }
                    if st::row_state(row) == Some("available") && current_state.as_deref() != Some("available") {
                        available.push(id.clone());
                    }
                    let current_off = current.as_ref().and_then(|current| current.get("off")) == Some(&Value::Bool(true));
                    if current_state.as_deref() == Some("available")
                        && !current_off
                        && (st::row_state(row) != Some("available") || row.get("off") == Some(&Value::Bool(true)))
                    {
                        unready = true;
                    }
                }
            }
            st::apply_patch(&mut state.status, patch);
        }
        self.sink.emit(json!({ "type": "status", "status": self.status() }));
        let hooks = self.hooks();
        for provider in &available {
            hooks.on_provider_resumed(provider);
            self.check_all_accounts(provider);
        }
        if unready {
            hooks.on_providers_unready();
        }
    }

    fn set_rows(&self, rows: Vec<Value>) {
        let mut patch = Map::new();
        patch.insert("providers".into(), Value::Array(rows));
        self.set_status(patch);
    }

    fn update_row(&self, provider: &str, patch: &RowPatch) {
        let rows = st::update_provider_status(Some(&self.state().providers()), provider, patch);
        self.set_rows(rows);
    }

    pub(crate) fn touch_status(&self) {
        self.set_status(Map::new());
    }

    /// `lastError(provider)`.
    pub fn last_error(&self, provider: &str) -> Option<String> {
        self.state().last_errors.get(provider).map(|error| error.message.clone())
    }

    /// `isReady()`.
    pub fn is_ready(&self) -> bool {
        self.state().status.get("phase").and_then(Value::as_str) == Some("ready")
    }

    /// `signInRequired(provider)`.
    pub fn sign_in_required(&self, provider: &str) -> bool {
        self.state().row(provider).as_ref().and_then(st::row_state) == Some("sign-in-required")
    }

    /// `hasPendingOperation()`.
    pub fn has_pending_operation(&self) -> bool {
        let state = self.state();
        state.provider_starts.len() + state.connection_commands.len() + state.replacing_cli.len() > 0
    }

    /// `activeProcessCount()`: the sign-ins, starts and changes of a CLI that a restart of the app would cut off.
    pub fn active_process_count(&self) -> usize {
        let operations = {
            let state = self.state();
            state.provider_starts.len() + state.connection_commands.len() + state.replacing_cli.len()
        };
        operations + self.sign_in_count() + self.account_sign_in_count()
    }

    /// `accountKind(provider)`.
    pub fn account_kind(&self, provider: &str) -> Option<Value> {
        let state = self.state();
        let account = state.accounts.get(provider)?;
        Some(json!({ "type": account.get("type").cloned().unwrap_or(Value::Null), "planType": account.get("planType").cloned().unwrap_or(Value::Null) }))
    }

    /// `listModels()`.
    pub fn list_models(&self) -> Vec<Value> {
        let state = self.state();
        state
            .catalog
            .list()
            .into_iter()
            .filter(|model| !model.get("provider").and_then(Value::as_str).is_some_and(|provider| state.off.contains(provider)))
            .collect()
    }

    /// `accountModels(provider, accountId)`: the models that an added account listed at its last check
    /// (`ProviderAccounts.models`).
    pub fn account_models(&self, provider: &str, account_id: Option<&str>) -> Vec<Value> {
        if self.state().off.contains(provider) {
            return Vec::new();
        }
        self.listed_account_models(provider, account_id).unwrap_or_default()
    }

    /// `accountPool(provider)`.
    pub fn account_pool(&self, provider: &str) -> Option<Value> {
        self.account_pool_value(provider)
    }

    /// `poolMembers(provider, model, personal)`.
    pub fn pool_readings(&self, provider: &str, model: Option<&str>, personal: bool) -> Vec<(String, Option<Value>)> {
        self.pool_candidates(provider, model.unwrap_or_default(), personal)
    }

    /// `setPoolInUse(provider, accountId)`: the account of the pool that the agents use now (it shows in the status).
    pub fn set_pool_in_use(&self, provider: &str, account_id: Option<&str>) {
        {
            let mut in_use = lock(&self.pool_in_use);
            if in_use.get(provider).cloned().flatten().as_deref() == account_id {
                return;
            }
            in_use.insert(provider.to_string(), account_id.map(str::to_string));
        }
        self.set_status(Map::new());
    }

    /// `#poolInUse.get(provider) ?? null`.
    pub fn pool_in_use(&self, provider: &str) -> Option<String> {
        lock(&self.pool_in_use).get(provider).cloned().flatten()
    }

    /// `hasProviderKey(provider)`: an API key of the provider is saved.
    pub fn has_provider_key(&self, provider: &str) -> bool {
        self.context().api_key(provider).is_some()
    }

    /// `ownSignInUsesKey(provider)`: the provider's own sign-in is the Claude API key account.
    pub fn own_sign_in_uses_key(&self, provider: &str) -> bool {
        self.state().accounts.get(provider).and_then(|account| account.get("type")).and_then(Value::as_str)
            == Some("claude-api-key")
    }

    /// `#isProviderBusy(provider)` of the service (the `isProviderBusy` hook).
    pub fn provider_busy(&self, provider: &str) -> bool {
        self.hooks().is_provider_busy(provider)
    }

    /// `hasProviderAccount(provider, accountId)`: the context answers it (ProviderAccounts is not in the host yet).
    pub fn has_provider_account(&self, provider: &str, account_id: &str) -> bool {
        self.stored_account(provider, Some(account_id)).is_some() || self.context().has_provider_account(provider, account_id)
    }

    /// `configRevision(client)`.
    pub fn config_revision(&self, client: &SharedClient) -> u64 {
        let state = self.state();
        let Some(handle) = self.handle_of(&state, client) else { return 0 };
        state.config_revisions.get(&handle.id).copied().unwrap_or(0)
    }

    /// `isReplacingCli(provider)`.
    pub fn is_replacing_cli(&self, provider: &str) -> bool {
        let state = self.state();
        state.replacing_cli.contains(provider)
            || (state.idle_restarts.contains_key(provider) && !state.restarts_keeping_turns.contains_key(provider))
    }

    /// `reloadPending(provider)`.
    pub fn reload_pending(&self, provider: &str) -> bool {
        self.state().environment_reload_pending.contains(provider)
    }

    /// `providerSettingOn(provider)`.
    pub fn provider_setting_on(&self, provider: &str) -> bool {
        !self.state().setting_off.contains(provider)
    }

    /// `providerUse.off()`: the providers that the person switched off.
    pub fn providers_off(&self) -> Vec<String> {
        let mut off: Vec<String> = self.state().setting_off.iter().cloned().collect();
        off.sort();
        off
    }

    /// `projectProvidersOn()`.
    pub fn project_providers_on(&self) -> Vec<String> {
        self.state().project_on.iter().cloned().collect()
    }

    /// `preferredProvider()`.
    pub fn preferred_provider(&self) -> String {
        self.state().preferred_provider.clone()
    }

    /// `preferredModel()`.
    pub fn preferred_model(&self) -> Option<String> {
        self.state().preferred_model.clone()
    }

    /// `requireProviderOn(provider)`.
    pub fn require_provider_on(&self, provider: &str) -> Result<(), ProviderError> {
        if self.state().off.contains(provider) {
            return Err(ProviderError::Other(with_provider("error.provider.off", provider)));
        }
        Ok(())
    }

    // ----- clients -----

    fn handle_of(&self, state: &State, client: &SharedClient) -> Option<Arc<ClientHandle>> {
        state.clients.iter().map(|(_, handle)| handle).find(|handle| handle.is(client)).cloned()
    }

    /// `currentClient(provider)`.
    pub fn current_client(&self, provider: &str) -> Option<SharedClient> {
        self.state().client(provider).map(|client| client.shared())
    }

    /// `clientFor(provider)`.
    pub fn client_for(&self, provider: &str) -> Option<SharedClient> {
        let mut state = self.state();
        let client = state.client(provider)?;
        state.last_used.insert(provider.to_string(), Instant::now());
        Some(client.shared())
    }

    /// `clientForAgent(agent)`: the agent's own process, or the shared client of the agent's provider.
    pub fn client_for_agent(&self, agent: &Value) -> Option<SharedClient> {
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
        if let Some(client) = self.account_client_of(agent_id) {
            return Some(client.shared());
        }
        if self.own_process_for(agent).is_some() {
            return None;
        }
        self.client_for(&provider_for_agent(agent))
    }

    pub async fn holds_background_work(&self, agent: &Value, external_thread_id: &str) -> bool {
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
        let shared = || self.state().client(&provider_for_agent(agent));
        let Some(client) = self.account_client_of(agent_id).or_else(shared) else { return false };
        client.client.holds_background_work(external_thread_id).await.unwrap_or(false)
    }

    /// Ends the process of a session that the agent leaves, when it still runs background work. `agent` is the record
    /// from before the change.
    pub async fn end_background_work(&self, agent: &Value, external_thread_id: &str) {
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
        let shared = || self.state().client(&provider_for_agent(agent));
        let Some(client) = self.account_client_of(agent_id).or_else(shared) else { return };
        if client.client.holds_background_work(external_thread_id).await.unwrap_or(false)
            && let Err(failure) = client.client.release_thread(external_thread_id, false).await
        {
            tracing::warn!(agent_id, error = %redact_text(&failure.message()), "A session with background work did not close.");
        }
    }

    /// `historyClientForAgent(agent)`.
    pub fn history_client_for_agent(&self, agent: &Value) -> Option<SharedClient> {
        let Some(account) = self.agent_account(agent) else {
            return self.client_for(&provider_for_agent(agent));
        };
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
        if self.own_client_account(agent_id).as_deref() == Some(account.id.as_str()) {
            self.account_client_of(agent_id).map(|client| client.shared())
        } else {
            None
        }
    }

    /// `lastCompactionMode(agent)`.
    pub fn last_compaction_mode(&self, agent: &Value) -> Option<String> {
        self.state().compaction_modes.get(&provider_for_agent(agent)).cloned()
    }

    /// `runsOnOwnProcess(agentId)`.
    pub fn runs_on_own_process(&self, agent_id: &str) -> bool {
        self.has_or_starts_own_process(agent_id)
    }

    /// `stopAgentProcess(agentId)`: stops the agent's own (account or confined) provider process.
    pub async fn stop_agent_process(&self, agent_id: &str) -> Result<(), ProviderError> {
        self.end_own_process(agent_id).await;
        Ok(())
    }

    /// `releaseFolderProcesses(provider, folder)`: whether the provider kept a process that holds `folder` (work
    /// uses it), `None` when the client has no `releaseFolderProcesses` member, the service stops or the runtime is
    /// not ready. No Rust client has the member yet, so the answer is `None` (the caller then releases the shared
    /// process: [`ProviderRuntime::release_shared_process`]).
    pub async fn release_folder_processes(&self, _provider: &str, _folder: &str) -> Result<Option<bool>, ProviderError> {
        Ok(None)
    }

    /// `requireReadyClient(provider)`.
    pub fn require_ready_client(&self, provider: &str) -> Result<SharedClient, ProviderError> {
        if provider == "acp" && self.state().removing_custom_runtime {
            return Err(ProviderError::Other(text("error.provider.registryRemoveBusy")));
        }
        self.require_provider_on(provider)?;
        if !self.is_ready() {
            return Err(ProviderError::Other(text("error.provider.noneReady")));
        }
        self.client_for(provider).ok_or_else(|| ProviderError::Other(with_provider("error.provider.cliNotReady", provider)))
    }

    /// `requireReadyClientForAgent(agent)`.
    pub fn require_ready_client_for_agent(&self, agent: &Value) -> Result<SharedClient, ProviderError> {
        let provider = provider_for_agent(agent);
        self.refuse_unconfined_workspace_only(agent, &provider)?;
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
        if !self.has_account_client(agent_id) && self.own_process_for(agent).is_none() {
            return self.require_ready_client(&provider);
        }
        self.client_for_agent(agent).ok_or_else(|| ProviderError::Other(with_provider("error.provider.noAgentProcess", &provider)))
    }

    /// Rust only (fail closed): a Workspace only agent of a confined-process provider whose process this computer or
    /// this version cannot confine ([`crate::status::can_confine_provider`]) does not start: the shared process would
    /// let it write outside its workspace.
    fn refuse_unconfined_workspace_only(&self, agent: &Value, provider: &str) -> Result<(), ProviderError> {
        if !crate::status::needs_confined_process(provider) || crate::status::can_confine_provider(provider) {
            return Ok(());
        }
        if self.agent_lock_enforced(agent) {
            let key = if crate::status::platform_can_confine_processes() {
                "error.agent.workspaceOnlyNotConfined"
            } else {
                "error.agent.workspaceOnlyMacOnly"
            };
            return Err(ProviderError::Other(text(key)));
        }
        Ok(())
    }

    /// `agentClientCurrent(agent)`.
    pub fn agent_client_current(&self, agent: &Value) -> bool {
        self.own_client_matches(agent).unwrap_or(true)
    }

    /// `agentClientRunning(agent)`.
    pub fn agent_client_running(&self, agent: &Value) -> bool {
        if !self.state().has_client(&provider_for_agent(agent)) {
            return false;
        }
        if self.own_process_for(agent).is_none() {
            return true;
        }
        self.own_client_matches(agent) == Some(true)
    }

    /// `runningAgentClient(agent)`.
    pub fn running_agent_client(&self, agent: &Value) -> Option<SharedClient> {
        if !self.agent_client_running(agent) {
            return None;
        }
        if self.own_process_for(agent).is_some() {
            let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
            return self.account_client_of(agent_id).map(|client| client.shared());
        }
        let provider = provider_for_agent(agent);
        self.state().client(&provider).map(|client| client.shared())
    }

    /// `keepsSharedProcess(provider)`.
    pub fn keeps_shared_process(&self, provider: &str) -> bool {
        let client = self.state().client(provider);
        client.is_some_and(|client| client.client.can_release_process() == Some(false) || self.provider_in_use(provider, None))
    }

    /// `ensureAgentClient(agent)`.
    pub async fn ensure_agent_client(&self, agent: &Value) -> Result<SharedClient, ProviderError> {
        let provider = provider_for_agent(agent);
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let shared = self.state().client(&provider);
        if let Some(shared) = shared
            && !self.provider_in_use(&provider, Some(&agent_id))
            && self.must_replace(&shared).await
            && self.state().is_current(&provider, &shared)
            && !self.provider_in_use(&provider, Some(&agent_id))
        {
            tracing::info!(provider, "Replaced a provider CLI that still runs a stopped turn.");
            self.release_client(&provider, &shared).await;
        }
        self.ensure_provider(&provider).await?;
        self.refuse_unconfined_workspace_only(agent, &provider)?;
        self.refuse_lock(agent)?;
        if let Some(own) = self.own_process_for(agent) {
            self.require_provider_on(&provider)?;
            return self.ensure_own_client(agent, own).await;
        }
        if self.has_or_starts_own_process(&agent_id) {
            self.end_own_process(&agent_id).await;
        }
        self.require_ready_client(&provider)
    }

    async fn must_replace(&self, client: &Arc<ClientHandle>) -> bool {
        let threads = self.hooks().client_threads(client);
        client.client.replace_for_next_turn(&threads).await
    }

    fn provider_in_use(&self, provider: &str, apart_from: Option<&str>) -> bool {
        let hooks = self.hooks();
        let busy = match apart_from {
            None => hooks.is_provider_busy(provider),
            Some(agent) => {
                hooks.is_provider_busy_apart_from(provider, agent).unwrap_or_else(|| hooks.is_provider_busy(provider))
            }
        };
        let busy = busy || self.signs_in(provider);
        let state = self.state();
        busy || state.provider_starts.contains_key(provider)
            || state.connection_commands.contains_key(provider)
            || state.replacing_cli.contains(provider)
            || state.idle_restarts.contains_key(provider)
    }

    fn count_activation(&self, provider: &str) {
        *self.state().activations.entry(provider.to_string()).or_default() += 1;
    }

    /// `#releaseClient(provider, client)`.
    async fn release_client(&self, provider: &str, client: &Arc<ClientHandle>) {
        {
            let mut state = self.state();
            state.delete_client(provider);
            state.released.insert(provider.to_string());
            state.start_failures.remove(provider);
        }
        let hooks = self.hooks();
        hooks.unload_client_threads(client);
        client.client.stop().await;
        hooks.on_client_stopped(client).await;
    }

    /// `releaseSharedProcess(provider)`.
    pub async fn release_shared_process(&self, provider: &str) -> bool {
        let client = self.state().client(provider);
        let Some(client) = client else { return false };
        if self.hooks().is_stopping() || !self.is_ready() {
            return false;
        }
        if self.keeps_shared_process(provider) {
            tracing::info!(provider, "Kept a provider CLI that holds a deleted agent's folder, because work uses it.");
            return true;
        }
        tracing::info!(provider, "Stopped a provider CLI that holds a deleted agent's folder.");
        self.release_client(provider, &client).await;
        false
    }

    /// `#releaseIdleProviders()`.
    async fn release_idle_providers(&self) {
        if self.hooks().is_stopping() || !self.is_ready() {
            return;
        }
        let pending: Vec<String> = self.state().environment_reload_pending.iter().cloned().collect();
        for provider in pending {
            if !self.hooks().is_provider_busy(&provider) {
                self.reload_agent_environment_for(&provider).await;
            }
        }
        self.release_idle_account_clients().await;
        let now = Instant::now();
        let clients = self.state().clients.clone();
        for (provider, client) in clients {
            if client.client.can_release_process() == Some(false) || self.provider_in_use(&provider, None) {
                self.state().last_used.insert(provider.clone(), now);
                continue;
            }
            let last_used = self.state().last_used.get(&provider).copied();
            let Some(last_used) = last_used else {
                self.state().last_used.insert(provider.clone(), now);
                continue;
            };
            let limit = if self.hooks().is_provider_assigned(&provider) {
                if provider == "codex" { CODEX_IDLE_RELEASE } else { PROVIDER_IDLE_RELEASE }
            } else {
                PROVIDER_UNASSIGNED_RELEASE
            };
            if now.duration_since(last_used) < limit {
                continue;
            }
            tracing::info!(provider, "Stopped an idle provider CLI.");
            self.release_client(&provider, &client).await;
        }
    }

    // ----- start -----

    /// `start()`.
    pub async fn start(&self) -> Result<(), ProviderError> {
        let me = self.arc();
        if self.state().idle_check.is_none() {
            let timer = self.interval(PROVIDER_IDLE_CHECK, |runtime| {
                Box::pin(async move {
                    runtime.release_idle_providers().await;
                    runtime.hooks().after_idle_check().await;
                    runtime.reread_models().await;
                })
            });
            self.state().idle_check = Some(timer);
        }
        self.watch_sign_in_files();
        let (preferred, can_start): (String, Vec<&str>) = {
            let state = self.state();
            let can_start = drivers::BUILT_IN_PROVIDERS
                .iter()
                .copied()
                .filter(|provider| !state.off.contains(*provider) && !state.start_stopped(provider))
                .collect();
            (state.preferred_provider.clone(), can_start)
        };
        let first = if can_start.contains(&preferred.as_str()) {
            Some(preferred.clone())
        } else {
            can_start.first().map(|provider| provider.to_string())
        };
        let others: Vec<String> = drivers::BUILT_IN_PROVIDERS
            .iter()
            .filter(|provider| Some(**provider) != first.as_deref())
            .map(|provider| provider.to_string())
            .collect();
        let others_follow = others.iter().any(|provider| can_start.contains(&provider.as_str()));
        self.state().launch_starts_pending = others_follow;
        let completion: StartCompletion = Completion::new();
        let starting: Arc<Mutex<(bool, Vec<String>)>> = Arc::default();
        let release_starts = {
            let (runtime, completion, starting) = (Arc::clone(&me), completion.clone(), Arc::clone(&starting));
            move || {
                let providers = {
                    let mut starting = lock(&starting);
                    starting.0 = true;
                    starting.1.clone()
                };
                runtime.state().launch_starts_pending = false;
                completion.finish(Ok(()));
                let mut state = runtime.state();
                for provider in providers {
                    if state.provider_starts.get(&provider).is_some_and(|start| start.same(&completion)) {
                        state.provider_starts.remove(&provider);
                    }
                }
            }
        };
        let exit: Result<(), ProviderError> = async {
            if let Some(first) = &first {
                let options = if others_follow {
                    ConnectOptions { others_follow: true, refresh_runtime_in_background: true, skip_ready_hook: true, ..Default::default() }
                } else {
                    ConnectOptions::default()
                };
                let start = loop {
                    match self.begin_start(first) {
                        Ok(start) => break start,
                        Err(pending) => {
                            let _ = pending.wait().await;
                        }
                    }
                };
                let exit = self.connect("starting", vec![first.clone()], options).await;
                start.end(exit.clone());
                exit?;
            }
            let list: Vec<String> = {
                let mut state = self.state();
                let list: Vec<String> = others
                    .iter()
                    .filter(|provider| !state.has_client(provider) && !state.provider_starts.contains_key(*provider))
                    .cloned()
                    .collect();
                for provider in &list {
                    state.provider_starts.insert(provider.clone(), completion.clone());
                }
                list
            };
            lock(&starting).1 = list.clone();
            self.connect(
                "starting",
                list,
                ConnectOptions {
                    concurrency: Some(LAUNCH_START_CONCURRENCY),
                    after_starts: Some(Box::new(release_starts)),
                    ..Default::default()
                },
            )
            .await?;
            if lock(&starting).0 || !others_follow {
                return Ok(());
            }
            self.state().launch_starts_pending = false;
            if !self.state().clients.is_empty() {
                self.hooks().on_providers_ready().await.map_err(ProviderError::Other)?;
            }
            Ok(())
        }
        .await;
        self.state().launch_starts_pending = false;
        completion.finish(exit.clone());
        let providers = lock(&starting).1.clone();
        let mut state = self.state();
        for provider in providers {
            if state.provider_starts.get(&provider).is_some_and(|start| start.same(&completion)) {
                state.provider_starts.remove(&provider);
            }
        }
        drop(state);
        exit
    }

    /// `setInterval(job, every)`.
    fn interval(&self, every: Duration, job: impl Fn(Arc<Self>) -> BoxFuture<()> + Send + Sync + 'static) -> Timer {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let me = self.me.clone();
        let spawner = Arc::clone(&self.spawner);
        let task = tokio::spawn(async move {
            let mut ticks = tokio::time::interval_at(Instant::now() + every, every);
            loop {
                ticks.tick().await;
                let Some(runtime) = me.upgrade() else { return };
                spawner(job(runtime));
            }
        });
        Timer { id: NEXT.fetch_add(1, Ordering::Relaxed), task: task.abort_handle() }
    }

    /// `#watchSignInFiles()`.
    fn watch_sign_in_files(&self) {
        let any = {
            let mut state = self.state();
            for provider in drivers::BUILT_IN_PROVIDERS {
                let paths = sign_in_files(provider);
                if !paths.is_empty() && !state.sign_in_files.iter().any(|(id, _)| id == provider) {
                    let seen = sign_in_file_version(&paths);
                    state.sign_in_files.push((provider.to_string(), SignInFile { paths, seen }));
                }
            }
            !state.sign_in_files.is_empty() && state.sign_in_check.is_none()
        };
        if any {
            let timer = self.interval(SIGN_IN_FILE_POLL, |runtime| {
                Box::pin(async move {
                    runtime.check_sign_in_files();
                })
            });
            self.state().sign_in_check = Some(timer);
        }
    }

    /// `#checkSignInFiles()`.
    fn check_sign_in_files(&self) {
        let mut changed = Vec::new();
        let signing_in = self.signing_in();
        {
            let mut state = self.state();
            let phase = state.status.get("phase").and_then(Value::as_str).unwrap_or_default().to_string();
            if phase == "starting" || phase == "restarting" || state.provider_refresh.is_some() {
                return;
            }
            let rows: Vec<(String, Option<String>)> = state
                .sign_in_files
                .iter()
                .map(|(provider, _)| (provider.clone(), state.row(provider).as_ref().and_then(st::row_state).map(String::from)))
                .collect();
            for (provider, row_state) in rows {
                if row_state.as_deref() != Some("sign-in-required")
                    || state.connection_commands.contains_key(&provider)
                    || signing_in.contains(&provider)
                {
                    continue;
                }
                let Some((_, file)) = state.sign_in_files.iter_mut().find(|(id, _)| *id == provider) else { continue };
                let version = sign_in_file_version(&file.paths);
                if version == file.seen {
                    continue;
                }
                file.seen = version;
                changed.push(provider);
            }
        }
        for provider in changed {
            let runtime = self.arc();
            self.fork(async move {
                let _ = runtime
                    .start_provider(&provider, StartOptions { preserve_check_errors: true, ..Default::default() }, "starting")
                    .await;
            });
        }
    }

    /// `setPreferredProvider(provider, initialized, model)`.
    pub async fn set_preferred_provider(&self, provider: &str, initialized: bool, model: Option<String>) {
        {
            let mut state = self.state();
            state.preferred_provider = provider.to_string();
            state.preferred_model = model;
        }
        if !initialized {
            return;
        }
        let _ = self.ensure_provider(provider).await;
        let (has, account, version) = {
            let state = self.state();
            (state.has_client(provider), state.accounts.get(provider).cloned(), state.cli_version(provider))
        };
        let Some(account) = account.filter(|_| has) else { return };
        let mut patch = Map::new();
        patch.insert("cliVersion".into(), json!(version));
        patch.insert("auth".into(), drivers::auth_state(provider, Some(&account)));
        self.set_status(patch);
    }

    /// `ensureProvider(provider)`.
    pub async fn ensure_provider(&self, provider: &str) -> Result<(), ProviderError> {
        if provider == "acp" && self.state().removing_custom_runtime {
            return Err(ProviderError::Other(text("error.provider.registryRemoveBusy")));
        }
        self.require_provider_on(provider)?;
        let wake = {
            let mut state = self.state();
            state.last_used.insert(provider.to_string(), Instant::now());
            if state.has_client(provider) {
                return Ok(());
            }
            state.released.contains(provider)
        };
        let options = if wake {
            StartOptions { notify_ready: Some(false), start_timeout: Some(self.long_start_wait(provider)), ..Default::default() }
        } else {
            StartOptions::default()
        };
        self.start_provider(provider, options, "starting").await?;
        let state = self.state();
        if state.has_client(provider) {
            return Ok(());
        }
        let message = state
            .row(provider)
            .and_then(|row| row.get("message").and_then(Value::as_str).map(String::from))
            .unwrap_or_else(|| with_provider("error.provider.cliNotReady", provider));
        Err(ProviderError::Other(message))
    }

    /// `refreshProviders({ automatic })`.
    pub async fn refresh_providers(&self, automatic: bool) -> Result<Value, ProviderError> {
        let signs_in = !self.signing_in().is_empty();
        let pending = {
            let mut state = self.state();
            if !automatic {
                state.start_failures.clear();
            }
            if automatic && (signs_in || !state.connection_commands.is_empty()) {
                None
            } else if let Some(refresh) = &state.provider_refresh {
                Some(Err(refresh.clone()))
            } else {
                let phase = state.status.get("phase").and_then(Value::as_str).unwrap_or_default();
                if phase == "starting" || phase == "restarting" {
                    None
                } else {
                    let completion = Completion::new();
                    state.provider_refresh = Some(completion.clone());
                    Some(Ok(completion))
                }
            }
        };
        let completion = match pending {
            None => return Ok(self.status()),
            Some(Err(refresh)) => {
                return refresh.wait().await.unwrap_or_else(|| Ok(self.status()));
            }
            Some(Ok(completion)) => completion,
        };
        self.run_refresh(automatic, completion).await
    }

    fn run_refresh(
        &self,
        automatic: bool,
        completion: Completion<Result<Value, ProviderError>>,
    ) -> BoxFuture<Result<Value, ProviderError>> {
        let runtime = self.arc();
        Box::pin(async move {
            let refresh = Arc::clone(&runtime);
            let task = tokio::spawn(async move { refresh.refresh_providers_now(automatic).await });
            let end = tokio::spawn(async move {
                let exit = task.await.unwrap_or_else(|_| Ok(runtime.status()));
                {
                    let mut state = runtime.state();
                    if state.provider_refresh.as_ref().is_some_and(|refresh| refresh.same(&completion)) {
                        state.provider_refresh = None;
                    }
                }
                completion.finish(exit.clone());
                exit
            });
            end.await.unwrap_or_else(|_| Err(ProviderError::Other(text("error.provider.closing"))))
        })
    }

    /// `#refreshProviders(automatic)`.
    async fn refresh_providers_now(&self, automatic: bool) -> Result<Value, ProviderError> {
        let on: Vec<String> = {
            let state = self.state();
            drivers::BUILT_IN_PROVIDERS.iter().filter(|provider| !state.off.contains(**provider)).map(|p| p.to_string()).collect()
        };
        let mut commands = tokio::task::JoinSet::new();
        for provider in on {
            let runtime = self.arc();
            commands.spawn(async move { runtime.run_provider_connection_command(&provider, true, || Box::pin(async { Ok(()) })).await });
        }
        while let Some(result) = commands.join_next().await {
            if let Ok(Err(error)) = result {
                return Err(error);
            }
        }
        let active = self.state().clients.clone();
        if !active.is_empty() {
            let mut rows = self.state().providers();
            for (provider, _) in &active {
                let state = self.state();
                rows = st::update_provider_status(
                    Some(&rows),
                    provider,
                    &st::row([
                        ("state", json!("checking")),
                        ("version", json!(state.cli_version(provider))),
                        ("message", Value::Null),
                        ("email", state.email(provider)),
                        ("checkError", Value::Null),
                    ]),
                );
            }
            self.set_rows(rows);
        }
        let mut accounts = tokio::task::JoinSet::new();
        for (provider, client) in active {
            let runtime = self.arc();
            accounts.spawn(async move { runtime.refresh_account(&provider, &client).await });
        }
        while accounts.join_next().await.is_some() {}
        let providers: Vec<String> = {
            let state = self.state();
            drivers::BUILT_IN_PROVIDERS
                .iter()
                .filter(|provider| !state.off.contains(**provider) && !(automatic && state.start_paused(provider)))
                .map(|provider| provider.to_string())
                .collect()
        };
        loop {
            let pending: Vec<StartCompletion> = {
                let state = self.state();
                providers.iter().filter_map(|provider| state.provider_starts.get(provider).cloned()).collect()
            };
            if pending.is_empty() {
                break;
            }
            for start in pending {
                let _ = start.wait().await;
            }
        }
        let starting: Vec<String> = {
            let state = self.state();
            providers.iter().filter(|provider| !state.has_client(provider)).cloned().collect()
        };
        for provider in &starting {
            self.reset_restarts(provider);
        }
        let start = PendingStart { runtime: self.arc(), completion: Completion::new(), providers: starting, exit: None };
        {
            let mut state = self.state();
            for provider in &start.providers {
                state.provider_starts.insert(provider.clone(), start.completion.clone());
            }
        }
        let exit = self
            .connect(
                "starting",
                providers,
                ConnectOptions { preserve_check_errors: true, refresh_runtime_in_background: true, ..Default::default() },
            )
            .await;
        start.end(exit.clone());
        exit?;
        Ok(self.status())
    }

    async fn read_running_account(&self, provider: &str, client: &Arc<ClientHandle>) -> Result<drivers::AccountRead, ProviderError> {
        let answer = client
            .client
            .request("account/read", json!({ "refreshToken": false }), Some(REFRESH_ACCOUNT_READ_TIMEOUT))
            .await?;
        drivers::decode_account_for(provider, &answer).map_err(ProviderError::Other)
    }

    /// `#refreshAccount(provider, client)`.
    async fn refresh_account(&self, provider: &str, client: &Arc<ClientHandle>) {
        let result: Result<(), ProviderError> = async {
            let mut account = self.read_running_account(provider, client).await?;
            if account.account.is_none() && provider != "acp" && self.state().is_current(provider, client) {
                tokio::time::sleep(SIGN_OUT_CONFIRM_DELAY).await;
                account = self.read_running_account(provider, client).await?;
            }
            if !self.state().is_current(provider, client) {
                return Ok(());
            }
            if let Some(value) = account.account {
                drivers::validate_account(provider, &value).map_err(ProviderError::Other)?;
                let email = value.get("email").cloned().unwrap_or(Value::Null);
                self.own_account_read(provider, &value);
                let version = {
                    let mut state = self.state();
                    state.accounts.insert(provider.to_string(), value);
                    state.cli_version(provider)
                };
                self.update_row(
                    provider,
                    &st::row([
                        ("state", json!("available")),
                        ("version", json!(version)),
                        ("message", Value::Null),
                        ("email", email),
                        ("checkError", Value::Null),
                    ]),
                );
                return Ok(());
            }
            tracing::warn!(provider, "The account check found no sign-in. The app stops the processes of this provider.");
            let version = {
                let mut state = self.state();
                let version = state.cli_version(provider);
                state.delete_client(provider);
                state.cli.remove(provider);
                state.accounts.remove(provider);
                version
            };
            self.forget_usage(provider);
            self.update_row(
                provider,
                &st::row([
                    ("state", json!("sign-in-required")),
                    ("version", json!(version)),
                    ("message", json!(self.sign_in_required_message(provider))),
                    ("email", Value::Null),
                    ("checkError", Value::Null),
                ]),
            );
            client.client.stop().await;
            self.hooks().on_client_stopped(client).await;
            self.stop_own_clients(provider, true).await;
            Ok(())
        }
        .await;
        if result.is_err() && self.state().is_current(provider, client) {
            let account_label = if provider == "codex" { "ChatGPT" } else { label(provider) };
            let (version, email) = {
                let state = self.state();
                (state.cli_version(provider), state.email(provider))
            };
            self.update_row(
                provider,
                &st::row([
                    ("state", json!("available")),
                    ("version", json!(version)),
                    ("message", Value::Null),
                    ("email", email),
                    ("checkError", json!(format!("Could not verify {account_label}. Keeping the existing connection."))),
                ]),
            );
        }
    }

    /// `refreshProvider(provider)`.
    pub async fn refresh_provider(&self, provider: &str) -> Result<Value, ProviderError> {
        {
            let state = self.state();
            if state.off.contains(provider) || state.has_client(provider) {
                drop(state);
                return Ok(self.status());
            }
        }
        self.reset_restarts(provider);
        self.state().start_failures.remove(provider);
        self.start_provider(
            provider,
            StartOptions { preserve_check_errors: true, refresh_runtime_in_background: true, ..Default::default() },
            "starting",
        )
        .await?;
        Ok(self.status())
    }

    /// `refreshModels()`.
    pub async fn refresh_models(&self) -> HashSet<String> {
        let fresh = self.refresh_model_catalog().await;
        self.touch_status();
        fresh
    }

    /// `#startProvider(provider, options, phase)`.
    fn start_provider(&self, provider: &str, options: StartOptions, phase: &'static str) -> BoxFuture<Result<(), ProviderError>> {
        let runtime = self.arc();
        let provider = provider.to_string();
        Box::pin(async move {
            {
                let state = runtime.state();
                if state.off.contains(&provider) || (provider == "acp" && state.removing_custom_runtime) {
                    return Ok(());
                }
            }
            let start = match runtime.begin_start(&provider) {
                Ok(start) => start,
                Err(pending) => return pending.wait().await.unwrap_or(Ok(())),
            };
            let name = provider.clone();
            let task = tokio::spawn(async move {
                let exit = runtime
                    .connect(
                        phase,
                        vec![provider],
                        ConnectOptions {
                            preserve_check_errors: options.preserve_check_errors,
                            refresh_runtime_in_background: options.refresh_runtime_in_background,
                            notify_ready: options.notify_ready,
                            start_timeout: options.start_timeout,
                            ..Default::default()
                        },
                    )
                    .await;
                start.end(exit.clone());
                exit
            });
            task.await.unwrap_or_else(|_| Err(ended_early(&name)))
        })
    }

    fn begin_start(&self, provider: &str) -> Result<PendingStart, StartCompletion> {
        let runtime = self.arc();
        let completion: StartCompletion = Completion::new();
        let mut state = self.state();
        if let Some(pending) = state.provider_starts.get(provider) {
            return Err(pending.clone());
        }
        state.provider_starts.insert(provider.to_string(), completion.clone());
        Ok(PendingStart { runtime, completion, providers: vec![provider.to_string()], exit: None })
    }

    /// `#runProviderConnectionCommand(provider, command, requireOn)`.
    async fn run_provider_connection_command<T: Send + 'static>(
        &self,
        provider: &str,
        require_on: bool,
        command: impl FnOnce() -> BoxFuture<Result<T, ProviderError>> + Send + 'static,
    ) -> Result<T, ProviderError> {
        if require_on {
            self.require_provider_on(provider)?;
        }
        let mut pending =
            PendingCommand { runtime: self.arc(), completion: Completion::new(), provider: provider.to_string(), exit: None };
        let previous = self.state().connection_commands.insert(provider.to_string(), pending.completion.clone());
        let task = tokio::spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.wait().await;
            }
            let allowed = if require_on { pending.runtime.require_provider_on(&pending.provider) } else { Ok(()) };
            let exit = match allowed {
                Ok(()) => command().await,
                Err(error) => Err(error),
            };
            pending.exit = Some(exit.as_ref().map(|_| ()).map_err(Clone::clone));
            drop(pending);
            exit
        });
        task.await.unwrap_or_else(|_| Err(ended_early(provider)))
    }

    /// `#resolveProviderCli(provider, { preferInstalled })`.
    async fn resolve_provider_cli(&self, provider: &str, prefer_installed: bool) -> Result<CliInfo, ProviderError> {
        let resolved: Result<CliInfo, ProviderError> = async {
            self.require_provider_on(provider)?;
            // `resolveOpenCodeServerCli`: OpenCode on a server needs no CLI here; the server's address and version
            // stand for it.
            if provider == "opencode"
                && let Some(server) = self.context().opencode_server()
            {
                let url = server.url.clone();
                let version = tokio::task::spawn_blocking(move || codebot_providers::opencode_remote::resolve_server_version(&server))
                    .await
                    .map_err(|error| ProviderError::Other(error.to_string()))?
                    .map_err(|(key, values)| {
                        let params: Vec<(&str, crate::texts::Param<'_>)> =
                            values.iter().map(|(name, value)| (*name, crate::texts::Param::Text(value.as_str()))).collect();
                        ProviderError::Other(crate::texts::text_with(key, &params))
                    })?;
                let mut state = self.state();
                state.cli_sources.insert(provider.to_string(), (cli::CliSource::System, false));
                state.passed_over.remove(provider);
                return Ok(CliInfo { executable: url, version, source: cli::CliSource::System, launch_path: None, incomplete: false });
            }
            let cli_provider = drivers::cli_provider(provider);
            let context = self.context();
            context.bundled_executables_read().await;
            let bundled = context.bundled_executable(cli_provider);
            let chosen = {
                let state = self.state();
                state.installed_chosen.contains(cli_provider) || state.installed_fallback.contains(cli_provider)
            };
            let lookup = read(&self.cli_lookup);
            let choice = lookup.choose(cli_provider, bundled, prefer_installed, chosen).await?;
            let mut state = self.state();
            state.cli_sources.insert(provider.to_string(), (choice.cli.source, choice.cli.incomplete));
            match choice.passed_over {
                Some(passed_over) => state.passed_over.insert(provider.to_string(), passed_over),
                None => state.passed_over.remove(provider),
            };
            Ok(choice.cli)
        }
        .await;
        if resolved.is_err() {
            let mut state = self.state();
            state.cli_sources.remove(provider);
            state.passed_over.remove(provider);
        }
        resolved
    }

    /// `#initializeProviderClient(client, startTimeoutMs)`.
    async fn initialize_client(&self, client: &ClientHandle, timeout: Option<Duration>) -> Result<(), ProviderError> {
        let answer = client
            .client
            .request(
                "initialize",
                json!({
                    "clientInfo": { "name": "codebot", "title": "CodeBot", "version": "0.1.0" },
                    "capabilities": { "experimentalApi": true, "mcpServerOpenaiFormElicitation": true },
                }),
                timeout,
            )
            .await?;
        drivers::decode_record_response(&answer).map_err(ProviderError::Other)?;
        client.client.notify("initialized", None);
        Ok(())
    }

    /// `#defaultStartTimeoutMs(provider)`.
    fn default_start_timeout(&self, provider: &str) -> Option<Duration> {
        (provider == "codex").then_some(self.long_start_timeout)
    }

    /// `#longStartWaitMs(provider)`.
    fn long_start_wait(&self, provider: &str) -> Duration {
        self.state().slow_starts.get(provider).copied().unwrap_or(self.long_start_timeout)
    }

    /// `#connect(phase, requestedProviders, options)`.
    fn connect(&self, phase: &'static str, requested: Vec<String>, options: ConnectOptions) -> BoxFuture<Result<(), ProviderError>> {
        let runtime = self.arc();
        Box::pin(async move { runtime.connect_now(phase, requested, options).await })
    }

    async fn connect_now(self: &Arc<Self>, phase: &'static str, requested: Vec<String>, options: ConnectOptions) -> Result<(), ProviderError> {
        let ConnectOptions {
            preserve_check_errors,
            refresh_runtime_in_background,
            notify_ready,
            start_timeout,
            prefer_installed,
            concurrency,
            others_follow,
            after_starts,
            skip_ready_hook,
        } = options;
        let (requested, stopped) = {
            let state = self.state();
            let requested: Vec<String> = requested.into_iter().filter(|provider| !state.off.contains(provider)).collect();
            let stopped: Vec<String> = requested
                .iter()
                .filter(|provider| state.start_stopped(provider) && !state.has_client(provider))
                .cloned()
                .collect();
            (requested, stopped)
        };
        for provider in &stopped {
            self.show_start_stopped(provider);
        }
        let requested: Vec<String> = requested.into_iter().filter(|provider| !stopped.contains(provider)).collect();
        if requested.is_empty() {
            return Ok(());
        }
        let disposals = self.state().disposals;
        let mut previous_versions: HashMap<String, Option<String>> = HashMap::new();
        let patch = {
            let state = self.state();
            let had_clients = !state.clients.is_empty() || !state.released.is_empty();
            let mut rows = match state.status.get("providers") {
                Some(Value::Array(rows)) => rows.clone(),
                _ => st::provider_rows(&st::initial_status()),
            };
            for provider in &requested {
                let current = state.row(provider);
                let version = state.cli_version(provider).or_else(|| {
                    current.as_ref().and_then(|row| row.get("version")).and_then(Value::as_str).map(String::from)
                });
                previous_versions.insert(provider.clone(), version.clone());
                let row_state = if state.has_client(provider) || state.released.contains(provider) { "available" } else { "checking" };
                let check_error = if preserve_check_errors {
                    current.as_ref().and_then(|row| row.get("checkError")).cloned().unwrap_or(Value::Null)
                } else {
                    Value::Null
                };
                st::set_provider_status(
                    &mut rows,
                    provider,
                    &st::row([
                        ("state", json!(row_state)),
                        ("version", json!(version)),
                        ("message", Value::Null),
                        ("email", state.email(provider)),
                        ("checkError", check_error),
                    ]),
                );
            }
            let mut patch = Map::new();
            if had_clients {
                patch.insert("providers".into(), Value::Array(rows));
            } else {
                patch.insert("phase".into(), json!(phase));
                patch.insert("auth".into(), json!({ "kind": "unknown" }));
                patch.insert("providers".into(), Value::Array(rows));
                patch.insert("capabilities".into(), state.capabilities_with(&[("chat", "unavailable")]));
                patch.insert(
                    "message".into(),
                    json!(if phase == "starting" { "Starting local agent CLI…" } else { "Restarting local agent CLI…" }),
                );
            }
            patch
        };
        self.set_status(patch);

        let activated: Arc<Mutex<Vec<String>>> = Arc::default();
        let limit = Arc::new(tokio::sync::Semaphore::new(concurrency.unwrap_or(tokio::sync::Semaphore::MAX_PERMITS)));
        let single = requested.len() == 1;
        let mut starts = tokio::task::JoinSet::new();
        for (index, provider) in requested.iter().enumerate() {
            let runtime = Arc::clone(self);
            let provider = provider.clone();
            let limit = Arc::clone(&limit);
            let activated = Arc::clone(&activated);
            let previous_version = previous_versions.get(&provider).cloned().flatten();
            let start = StartOne { start_timeout, single, prefer_installed: prefer_installed.unwrap_or(true), disposals };
            starts.spawn(async move {
                let _permit = limit.acquire_owned().await;
                let result = runtime.start_one(&provider, start, previous_version, &activated).await;
                (index, result)
            });
        }
        let mut results: Vec<(usize, Option<String>)> = Vec::new();
        while let Some(joined) = starts.join_next().await {
            if let Ok(result) = joined {
                results.push(result);
            }
        }
        results.sort_by_key(|(index, _)| *index);
        if let Some(after_starts) = after_starts {
            after_starts();
        }
        if self.disposed(disposals) {
            return Ok(());
        }
        let failures: Vec<String> = results.into_iter().filter_map(|(_, message)| message).collect();
        let (final_rows, clients, released) = {
            let mut state = self.state();
            for provider in &requested {
                state.released.remove(provider);
            }
            (state.providers(), state.clients.len(), state.released.len())
        };
        if clients == 0 && (released > 0 || others_follow) {
            self.set_rows(final_rows);
            return Ok(());
        }
        if clients == 0 {
            let mut patch = Map::new();
            patch.insert("phase".into(), json!("blocked"));
            patch.insert("cliVersion".into(), Value::Null);
            patch.insert("auth".into(), json!({ "kind": "unknown" }));
            patch.insert("providers".into(), Value::Array(final_rows));
            patch.insert("capabilities".into(), self.state().capabilities_with(&[("chat", "unavailable")]));
            patch.insert("message".into(), json!(failures.join(" ")));
            self.set_status(patch);
            return Ok(());
        }
        let activated: Vec<String> = lock(&activated).clone();
        let patch = {
            let mut state = self.state();
            let primary = if state.has_client(&state.preferred_provider) {
                state.preferred_provider.clone()
            } else if state.has_client("codex") {
                "codex".to_string()
            } else {
                state.clients.first().map(|(provider, _)| provider.clone()).unwrap_or_default()
            };
            for provider in &activated {
                state.restart_attempts.remove(provider);
                if let Some(recheck) = state.sign_in_rechecks.remove(provider)
                    && let Some(timer) = recheck.timer
                {
                    timer.clear();
                }
                if notify_ready != Some(false) {
                    state.exit_recovery.remove(provider);
                }
            }
            let mut patch = Map::new();
            patch.insert("phase".into(), json!("ready"));
            patch.insert("cliVersion".into(), json!(state.cli_version(&primary)));
            patch.insert("auth".into(), drivers::auth_state(&primary, state.accounts.get(&primary)));
            patch.insert("providers".into(), Value::Array(final_rows));
            patch.insert("capabilities".into(), state.capabilities_with(&[("chat", "ready"), ("browser", "ready")]));
            patch.insert("message".into(), Value::Null);
            patch
        };
        self.set_status(patch);
        if refresh_runtime_in_background {
            let runtime = Arc::clone(self);
            self.fork(async move {
                if let Err(error) = runtime.refresh_runtime(activated, notify_ready, skip_ready_hook).await {
                    runtime.emit_error("provider_metadata_refresh_failed", &error, None, None);
                }
            });
            return Ok(());
        }
        self.refresh_runtime(activated, notify_ready, skip_ready_hook).await
    }

    /// The `refreshRuntime` step of `#connect`.
    async fn refresh_runtime(
        self: &Arc<Self>,
        activated: Vec<String>,
        notify_ready: Option<bool>,
        skip_ready_hook: bool,
    ) -> Result<(), ProviderError> {
        let fresh = self.refresh_model_catalog().await;
        for provider in activated {
            let client = self.state().client(&provider);
            if let Some(client) = client
                && fresh.contains(&provider)
            {
                let revision = self.state().config_revisions.get(&client.id).copied().unwrap_or(0);
                let hooks = self.hooks();
                self.fork(async move {
                    let _ = hooks.on_provider_activated(&provider, revision).await;
                });
            }
        }
        self.touch_status();
        let launch_starts_pending = self.state().launch_starts_pending;
        if notify_ready != Some(false) && !skip_ready_hook && !launch_starts_pending {
            self.hooks().on_providers_ready().await.map_err(ProviderError::Other)?;
        }
        Ok(())
    }

    fn disposed(&self, disposals: u64) -> bool {
        self.hooks().is_stopping() || self.state().disposals != disposals
    }

    /// One provider of `#connect`: its result is the failure message, or `None`.
    async fn start_one(
        self: &Arc<Self>,
        provider: &str,
        start: StartOne,
        previous_version: Option<String>,
        activated: &Mutex<Vec<String>>,
    ) -> Option<String> {
        let mut client: Option<Arc<ClientHandle>> = None;
        let mut cli: Option<CliInfo> = None;
        let mut stage = "cli";
        let mut start_timeout: Option<Duration> = None;
        let mut stage_started = Instant::now();
        let result: Result<Option<String>, ProviderError> = async {
            if self.state().has_client(provider) {
                return Ok(None);
            }
            let resolved = self.resolve_provider_cli(provider, start.prefer_installed).await?;
            cli = Some(resolved.clone());
            tracing::info!(
                provider,
                command = std::path::Path::new(&resolved.executable).file_name().and_then(|name| name.to_str()).unwrap_or_default(),
                version = resolved.version.as_str(),
                source = resolved.source.as_str(),
                duration_ms = stage_started.elapsed().as_millis() as u64,
                "Resolved a provider CLI."
            );
            stage = "initialize";
            stage_started = Instant::now();
            let created = read(&self.factory)
                .create(provider, &resolved, self.request_timeout, &*self.context())
                .map_err(ProviderError::Other)?;
            let candidate = ClientHandle::new(created, Some(self.io.clone()));
            self.describe(&candidate, &resolved);
            client = Some(Arc::clone(&candidate));
            self.bind_client(&candidate);
            candidate.start().map_err(ProviderError::Other)?;
            self.pump(&candidate);
            start_timeout = start
                .start_timeout
                .or_else(|| if start.single { self.state().slow_starts.get(provider).copied() } else { None });
            self.initialize_client(&candidate, start_timeout.or_else(|| self.default_start_timeout(provider))).await?;
            tracing::info!(provider, duration_ms = stage_started.elapsed().as_millis() as u64, "A provider answered initialize.");
            stage = "account";
            stage_started = Instant::now();
            let wait = if provider == "codex" { CODEX_START_ACCOUNT_READ_TIMEOUT } else { START_ACCOUNT_READ_TIMEOUT };
            let answer = candidate.client.request("account/read", json!({ "refreshToken": false }), Some(wait)).await?;
            let read = drivers::decode_account_for(provider, &answer).map_err(ProviderError::Other)?;
            let Some(account) = read.account else {
                let message = self.sign_in_required_message(provider);
                self.state().start_failures.remove(provider);
                candidate.client.stop().await;
                self.update_row(
                    provider,
                    &st::row([
                        ("state", json!("sign-in-required")),
                        ("version", json!(resolved.version)),
                        ("message", json!(message)),
                        ("email", Value::Null),
                    ]),
                );
                if !self.disposed(start.disposals) {
                    let woke = self.state().released.contains(provider);
                    self.recheck_sign_in(provider, woke);
                }
                return Ok(Some(message));
            };
            drivers::validate_account(provider, &account).map_err(ProviderError::Other)?;
            if self.disposed(start.disposals) {
                candidate.client.stop().await;
                return Ok(None);
            }
            let email = account.get("email").cloned().unwrap_or(Value::Null);
            self.own_account_read(provider, &account);
            let other_account = {
                let mut state = self.state();
                if !state.released.contains(provider) {
                    *state.activations.entry(provider.to_string()).or_default() += 1;
                }
                state.cli.insert(provider.to_string(), resolved.clone());
                state.set_client(provider, Arc::clone(&candidate));
                state.compaction_modes.insert(provider.to_string(), compaction_mode(&candidate));
                state.activated_at.insert(provider.to_string(), Instant::now());
                let before = state.accounts.insert(provider.to_string(), account.clone());
                before.is_some_and(|before| !is_same_account(&before, &account))
            };
            if other_account {
                self.forget_usage(provider);
            }
            lock(activated).push(provider.to_string());
            self.update_row(
                provider,
                &st::row([
                    ("state", json!("available")),
                    ("version", json!(resolved.version)),
                    ("message", Value::Null),
                    ("email", email),
                ]),
            );
            Ok(None)
        }
        .await;
        match result {
            Ok(message) => message,
            Err(problem) => {
                if let Some(failed) = &client {
                    failed.client.stop().await;
                }
                if self.state().has_client(provider) {
                    return None;
                }
                let error = self.with_exit_detail(problem);
                if error.is_missing_program() {
                    tracing::info!(provider, stage, "A provider is not installed.");
                } else {
                    tracing::warn!(
                        provider,
                        stage,
                        duration_ms = stage_started.elapsed().as_millis() as u64,
                        timeout = error.is_timeout(),
                        message = shorten(&self.redact_mcp(&error.message())).as_str(),
                        "A provider did not start."
                    );
                }
                let version = cli.as_ref().map(|cli| cli.version.clone());
                Some(self.start_failed(provider, error, stage, start_timeout, version, previous_version, cli.as_ref(), start.disposals))
            }
        }
    }

    /// The failure branch of `#connect` for one provider.
    #[allow(clippy::too_many_arguments)]
    fn start_failed(
        &self,
        provider: &str,
        error: ProviderError,
        stage: &str,
        start_timeout: Option<Duration>,
        version: Option<String>,
        previous_version: Option<String>,
        cli: Option<&CliInfo>,
        disposals: u64,
    ) -> String {
        if error.is_timeout() {
            self.record_provider_error(provider, &error.message());
            if stage == "initialize" {
                self.count_slow_start(provider, start_timeout);
            }
            if self.count_start_failure(provider, None) {
                return self.show_start_stopped(provider);
            }
            let message = self.retry_after_timeout(provider, !self.disposed(disposals));
            self.update_row(
                provider,
                &st::row([
                    ("state", json!("error")),
                    ("version", json!(version.or(previous_version))),
                    ("message", json!(message)),
                ]),
            );
            return message;
        }
        let unreachable = provider == "codex" && stage == "account" && is_codex_service_unreachable(&error);
        let retrying = unreachable && self.schedule_start_retry(provider, !self.disposed(disposals));
        let failed = if stage == "account" && is_auth_user_error(&error.message()) {
            ProviderError::SignIn(with_provider("error.provider.signInExpired", provider))
        } else if unreachable {
            ProviderError::Other(with_provider(
                if retrying { "error.provider.serviceUnreachable" } else { "error.provider.serviceUnreachableRefresh" },
                provider,
            ))
        } else {
            error
        };
        let message = self.redact_mcp(&failed.message());
        let mut failure =
            st::provider_failure_status(provider, &failed.failure_kind(), &redact_text(&failed.message()), version.as_deref());
        if let Some(Value::String(text)) = failure.get("message").cloned() {
            failure.insert("message".into(), json!(self.redact_mcp(&text)));
        }
        self.update_row(provider, &failure);
        if !matches!(failed, ProviderError::Cli(_) | ProviderError::SignIn(_)) {
            self.emit_provider_error(provider, "start_failed", &failed, None);
            if !unreachable && self.count_start_failure(provider, Some(&message)) {
                return if stage == "initialize" && !self.disposed(disposals) && self.fall_back_to_installed(provider, cli) {
                    message
                } else {
                    self.show_start_stopped(provider)
                };
            }
        }
        if provider == "opencode" && let Some(starting) = open_code_internal_failure(&failed) {
            let retry_message = self.retry_after_timeout(provider, !self.disposed(disposals));
            if starting {
                return self.show_open_code_still_starting(failure, retry_message);
            }
        }
        message
    }

    /// `#showOpenCodeStillStarting(failure, retryMessage)`.
    fn show_open_code_still_starting(&self, mut failure: Map<String, Value>, retry_message: String) -> String {
        let waits = self.state().restart_timers.contains_key("opencode");
        let message = if waits { text("error.provider.opencodeStillStarting") } else { retry_message };
        failure.insert("message".into(), json!(message));
        self.update_row("opencode", &failure);
        message
    }

    /// `#withExitDetail(error)`: the crash record in the message of a process exit, and the texts of the known crashes.
    fn with_exit_detail(&self, error: ProviderError) -> ProviderError {
        let ProviderError::Client(ClientFailure::ProcessExit { message, detail }) = &error else { return error };
        let detailed = match detail.as_deref().filter(|detail| !detail.is_empty()) {
            Some(detail) => format!("{message} {}", utf16_head(&self.redact_mcp(detail), EXIT_DETAIL_LIMIT)),
            None => message.clone(),
        };
        let replaced = |key: &str| ProviderError::Client(ClientFailure::ProcessExit { message: text(key), detail: None });
        if exit_pattern(ExitPattern::OpencodeNewerDatabase, &detailed) {
            return replaced("error.provider.opencodeDatabaseNewer");
        }
        if exit_pattern(ExitPattern::CodexStateBusy, &detailed) {
            return replaced("error.provider.codexStateBusy");
        }
        if exit_pattern(ExitPattern::GrokDefaultModel, &detailed) {
            return replaced("error.provider.grokDefaultModelNotAllowed");
        }
        if exit_pattern(ExitPattern::KilledBySystem, message) && has_zero_realtime_limit() {
            return replaced("error.provider.realtimeLimitZero");
        }
        if exit_pattern(ExitPattern::BunProcessorFeature, &detailed)
            || (exit_pattern(ExitPattern::IllegalInstruction, message)
                && exit_pattern(ExitPattern::ProcessorFeature, &detailed))
        {
            return replaced("error.provider.cpuUnsupported");
        }
        if exit_pattern(ExitPattern::LargeMemoryPages, &detailed) {
            return replaced("error.provider.largeMemoryPages");
        }
        if exit_pattern(ExitPattern::Ipv6Missing, &detailed) {
            return replaced("error.provider.ipv6Missing");
        }
        ProviderError::Client(ClientFailure::ProcessExit { message: detailed, detail: None })
    }

    // ----- sign-in and connection messages -----

    /// `#customProviderSignInMessage(provider)`.
    fn custom_provider_sign_in_message(&self, provider: &str) -> Option<String> {
        let count = if provider == "opencode" { self.context().custom_providers_on("opencode") } else { 0 };
        (count > 0).then(|| {
            "OpenCode could not start a session. Check your custom provider's base URL and API key, or add an OpenCode Go key if you also use OpenCode's own models.".to_string()
        })
    }

    /// `#noAccountMessage(provider)`.
    fn no_account_message(&self, provider: &str) -> String {
        self.custom_provider_sign_in_message(provider)
            .unwrap_or_else(|| with_provider("error.provider.noAuthenticatedAccount", provider))
    }

    /// `#signInRequiredMessage(provider)`.
    fn sign_in_required_message(&self, provider: &str) -> String {
        if let Some(message) = self.custom_provider_sign_in_message(provider) {
            return message;
        }
        match provider {
            "pi" => text("error.provider.piSignIn"),
            "muse" => text("error.provider.museSignIn"),
            "inception" => text("error.provider.inceptionSignIn"),
            "deepseek" => text("error.provider.deepseekSignIn"),
            "openrouter" => text("error.provider.openrouterSignIn"),
            "hermes" => text("error.provider.hermesSignIn"),
            other => drivers::descriptor_sign_in_message(other).to_string(),
        }
    }

    /// `#setProviderConnectionState(provider, "connecting", signInPending)`.
    fn set_provider_connection_state(&self, provider: &str, sign_in_pending: bool) {
        let patch = {
            let state = self.state();
            let current = state.row(provider);
            let field = |key: &str| current.as_ref().and_then(|row| row.get(key)).cloned().filter(|value| !value.is_null());
            st::row([
                (
                    "state",
                    if state.has_client(provider) { json!("available") } else { field("state").unwrap_or(json!("checking")) },
                ),
                ("version", state.cli_version(provider).map(Value::from).or_else(|| field("version")).unwrap_or(Value::Null)),
                ("message", Value::Null),
                (
                    "email",
                    state
                        .accounts
                        .get(provider)
                        .and_then(|account| account.get("email"))
                        .cloned()
                        .filter(|email| !email.is_null())
                        .or_else(|| field("email"))
                        .unwrap_or(Value::Null),
                ),
                ("connectionState", json!("connecting")),
                ("signInPending", json!(sign_in_pending)),
            ])
        };
        self.update_row(provider, &patch);
    }

    /// `#clearProviderConnectionState(provider)`.
    fn clear_provider_connection_state(&self, provider: &str) {
        let patch = {
            let state = self.state();
            let Some(current) = state.row(provider) else { return };
            if current.get("connectionState").is_none_or(|value| value.is_null() || value == "") {
                return;
            }
            let signed_out = !state.has_client(provider) && st::row_state(&current) == Some("sign-in-required");
            let field = |key: &str| current.get(key).cloned().unwrap_or(Value::Null);
            st::row([
                ("state", if state.has_client(provider) { json!("available") } else { field("state") }),
                ("version", state.cli_version(provider).map(Value::from).unwrap_or_else(|| field("version"))),
                ("message", if signed_out { json!(self.sign_in_required_message(provider)) } else { Value::Null }),
                (
                    "email",
                    state
                        .accounts
                        .get(provider)
                        .and_then(|account| account.get("email"))
                        .cloned()
                        .filter(|email| !email.is_null())
                        .or_else(|| current.get("email").cloned().filter(|email| !email.is_null()))
                        .unwrap_or(Value::Null),
                ),
            ])
        };
        self.update_row(provider, &patch);
    }

    /// `#setProviderConnectionFailure(provider, error, version, cliFailed, keepsReleased)`.
    fn set_provider_connection_failure(
        &self,
        provider: &str,
        error: &ProviderError,
        version: Option<&str>,
        cli_failed: Option<bool>,
        keeps_released: bool,
    ) {
        let cli_failed = cli_failed.unwrap_or_else(|| error.is_process_exit());
        let raw = error.message();
        let readable = !matching_source_keys(&raw).is_empty()
            || matches!(error, ProviderError::SignIn(_))
            || raw.starts_with("ChatGPT connection")
            || raw.starts_with("CodeBot");
        if error.is_timeout() || !readable {
            self.record_provider_error(provider, &raw);
        }
        let message = if readable { redact_text(&raw) } else { format!("CodeBot could not connect {}. Try again.", label(provider)) };
        let patch = {
            let state = self.state();
            let has_active = state.has_client(provider) || (keeps_released && state.released.contains(provider));
            let row = if has_active {
                st::row([
                    ("state", json!("available")),
                    ("version", json!(state.cli_version(provider).or(version.map(String::from)))),
                    ("message", json!(message)),
                    ("email", state.email(provider)),
                ])
            } else if matches!(error, ProviderError::Cli(_)) || cli_failed {
                st::provider_failure_status(provider, &error.failure_kind(), &redact_text(&raw), version)
            } else {
                st::row([
                    ("state", json!("sign-in-required")),
                    ("version", json!(version)),
                    ("message", json!(message)),
                    ("email", Value::Null),
                ])
            };
            let has_provider = !state.clients.is_empty() || !state.released.is_empty();
            let mut patch = Map::new();
            patch.insert("phase".into(), json!(if has_provider { "ready" } else { "blocked" }));
            patch.insert("providers".into(), Value::Array(st::update_provider_status(Some(&state.providers()), provider, &row)));
            patch.insert(
                "capabilities".into(),
                state.capabilities_with(&[("chat", if has_provider { "ready" } else { "unavailable" })]),
            );
            patch.insert("message".into(), if has_provider { Value::Null } else { json!(message) });
            patch
        };
        self.set_status(patch);
    }

    // ----- exit, restart and start retries -----

    /// `#handleExit(client, exit)`.
    fn handle_exit(&self, client: &Arc<ClientHandle>, exit: ProviderError) {
        let error = self.with_exit_detail(exit);
        if self.account_client_exited(client, &error) {
            return;
        }
        let provider = client.provider().to_string();
        {
            let mut state = self.state();
            if !state.is_current(&provider, client) || self.hooks().is_stopping() {
                return;
            }
            state.delete_client(&provider);
        }
        let stopping = Arc::clone(client);
        self.fork(async move { stopping.client.stop().await });
        let hooks = self.hooks();
        hooks.clear_loaded_threads();
        hooks.on_provider_lost(client);
        self.state().exit_recovery.insert(provider.clone());
        self.emit_provider_error(&provider, "exited", &error, None);
        let message = error.message();
        let ran_for = self.state().activated_at.get(&provider).map(Instant::elapsed);
        let stable = ran_for.is_none_or(|ran_for| ran_for >= STABLE_RUN);
        if stable {
            self.state().start_failures.remove(&provider);
        }
        let start_stopped = !stable && self.count_start_failure(&provider, Some(&message));
        let (patch, delay) = {
            let mut state = self.state();
            let attempts = state.restart_attempts.get(&provider).copied().unwrap_or(0);
            let stopped = start_stopped || attempts >= 3;
            let stopped_message = start_stopped.then(|| start_stopped_message(&state, &provider, Some(&message)));
            let rows = st::update_provider_status(
                Some(&state.providers()),
                &provider,
                &st::row([
                    ("state", json!("error")),
                    ("version", json!(state.cli_version(&provider))),
                    ("message", json!(stopped_message.clone().unwrap_or_else(|| self.redact_mcp(&message)))),
                ]),
            );
            let another_ready = !state.clients.is_empty() || !state.released.is_empty();
            let mut patch = Map::new();
            let delay = if stopped {
                None
            } else {
                state.restart_attempts.insert(provider.clone(), attempts + 1);
                Some(Duration::from_millis(500 * 2u64.pow(attempts)))
            };
            if another_ready {
                patch.insert("phase".into(), json!("ready"));
                patch.insert("providers".into(), Value::Array(rows));
                patch.insert("capabilities".into(), state.capabilities_with(&[("chat", "ready")]));
                patch.insert("message".into(), Value::Null);
            } else {
                patch.insert("phase".into(), json!(if stopped { "blocked" } else { "restarting" }));
                patch.insert("providers".into(), Value::Array(rows));
                patch.insert("capabilities".into(), state.capabilities_with(&[("chat", "unavailable")]));
                let text = match (&stopped_message, stopped) {
                    (Some(stopped_message), _) => stopped_message.clone(),
                    (None, true) => {
                        format!("{} stopped repeatedly. Restart CodeBot after checking the CLI.", label(&provider))
                    }
                    (None, false) => format!("{} stopped. Retrying ({}/3)…", label(&provider), attempts + 1),
                };
                patch.insert("message".into(), json!(text));
            }
            (patch, delay)
        };
        self.set_status(patch);
        if let Some(delay) = delay {
            self.schedule_restart(&provider, delay, false);
        }
    }

    /// `#scheduleRestart(provider, delayMs, afterTimeout)`.
    fn schedule_restart(&self, provider: &str, delay: Duration, after_timeout: bool) {
        let key = provider.to_string();
        let timer = self.timer(delay, move |runtime| {
            Box::pin(async move {
                runtime.state().restart_timers.remove(&key);
                runtime.restart(&key, after_timeout).await;
            })
        });
        if let Some(previous) = self.state().restart_timers.insert(provider.to_string(), timer) {
            previous.clear();
        }
    }

    /// `#restart(provider, afterTimeout)`.
    async fn restart(&self, provider: &str, after_timeout: bool) {
        let disposals = self.state().disposals;
        loop {
            let pending = self.state().provider_starts.get(provider).cloned();
            let Some(pending) = pending else { break };
            let _ = pending.wait().await;
        }
        if self.hooks().is_stopping() || self.state().disposals != disposals || self.state().has_client(provider) {
            return;
        }
        let notify_ready = {
            let state = self.state();
            !after_timeout || state.exit_recovery.contains(provider) || (state.clients.is_empty() && state.released.is_empty())
        };
        if let Err(failure) = self
            .start_provider(provider, StartOptions { notify_ready: Some(notify_ready), ..Default::default() }, "restarting")
            .await
        {
            self.emit_provider_error(provider, "restart_failed", &failure, None);
        }
    }

    /// `#countSlowStart(provider, timedOutAfterMs)`.
    fn count_slow_start(&self, provider: &str, timed_out_after: Option<Duration>) {
        let mut state = self.state();
        let next = self
            .long_start_timeout
            .max(state.slow_starts.get(provider).copied().unwrap_or_default())
            .max(2 * timed_out_after.unwrap_or_default());
        state.slow_starts.insert(provider.to_string(), next.min(4 * self.long_start_timeout));
    }

    /// `#countStartFailure(provider, reason)`.
    fn count_start_failure(&self, provider: &str, reason: Option<&str>) -> bool {
        let mut state = self.state();
        let failures = state.start_failures.get(provider).copied().unwrap_or(0) + 1;
        state.start_failures.insert(provider.to_string(), failures);
        if failures < START_FAILURE_LIMIT {
            return false;
        }
        if let Some(timer) = state.restart_timers.remove(provider) {
            timer.clear();
        }
        let waits_for_user = user_must_fix_start(reason);
        if waits_for_user {
            state.start_waits_for_user.insert(provider.to_string());
        } else {
            state.start_waits_for_user.remove(provider);
        }
        if failures == START_FAILURE_LIMIT || waits_for_user {
            tracing::warn!(provider, failures, waits_for_user, "CodeBot stopped starting a provider by itself.");
        }
        true
    }

    /// `#fallBackToInstalledCli(provider, cli)`.
    fn fall_back_to_installed(&self, provider: &str, cli: Option<&CliInfo>) -> bool {
        let cli_provider = drivers::cli_provider(provider);
        {
            let mut state = self.state();
            let installed = state.passed_over.get(provider).cloned();
            let Some(cli) = cli.filter(|cli| cli.source == CliSource::Managed) else { return false };
            let Some(installed) = installed.filter(|installed| installed.source == CliSource::System && !installed.incomplete)
            else {
                return false;
            };
            if state.installed_fallback.contains(cli_provider) {
                return false;
            }
            tracing::warn!(
                provider,
                version = cli.version.as_str(),
                installed_version = installed.version.as_str(),
                "CodeBot's provider CLI did not start, so the installed CLI runs."
            );
            state.installed_fallback.insert(cli_provider.to_string());
            state.start_failures.remove(provider);
        }
        self.reset_restarts(provider);
        self.schedule_restart(provider, Duration::ZERO, true);
        true
    }

    /// `#showStartStopped(provider)`.
    fn show_start_stopped(&self, provider: &str) -> String {
        let (message, version) = {
            let state = self.state();
            let row = state.row(provider);
            let reason = row.as_ref().and_then(|row| row.get("message")).and_then(Value::as_str).map(String::from);
            let message = start_stopped_message(&state, provider, reason.as_deref());
            let version = state.cli_version(provider).map(Value::from).unwrap_or_else(|| {
                row.as_ref().and_then(|row| row.get("version")).cloned().unwrap_or(Value::Null)
            });
            (message, version)
        };
        self.update_row(provider, &st::row([("state", json!("error")), ("version", version), ("message", json!(message))]));
        message
    }

    /// `#resetRestarts(provider)`.
    fn reset_restarts(&self, provider: &str) {
        let mut state = self.state();
        state.restart_attempts.remove(provider);
        if let Some(recheck) = state.sign_in_rechecks.remove(provider)
            && let Some(timer) = recheck.timer
        {
            timer.clear();
        }
        if let Some(timer) = state.restart_timers.remove(provider) {
            timer.clear();
        }
    }

    /// `#retryAfterTimeout(provider, schedule)`.
    fn retry_after_timeout(&self, provider: &str, schedule: bool) -> String {
        let key = if self.schedule_start_retry(provider, schedule) {
            "error.provider.cliTimedOut"
        } else {
            "error.provider.cliTimedOutRefresh"
        };
        with_provider(key, provider)
    }

    /// `signInRecheckPending(provider)`.
    pub fn sign_in_recheck_pending(&self, provider: &str) -> bool {
        self.state().sign_in_rechecks.contains_key(provider)
    }

    /// `#recheckSignIn(provider, woke)`.
    fn recheck_sign_in(&self, provider: &str, woke: bool) {
        let attempts = {
            let state = self.state();
            match state.sign_in_rechecks.get(provider) {
                None if !woke => return,
                Some(recheck) if recheck.timer.is_some() => return,
                current => current.map_or(0, |recheck| recheck.attempts),
            }
        };
        let Some(delay) = SIGN_IN_RECHECK_DELAYS.get(attempts).copied() else {
            self.state().sign_in_rechecks.remove(provider);
            return;
        };
        let key = provider.to_string();
        let timer_id = Arc::new(AtomicU64::new(0));
        let id = Arc::clone(&timer_id);
        let timer = self.timer(delay, move |runtime| {
            Box::pin(async move {
                {
                    let mut state = runtime.state();
                    let Some(recheck) = state.sign_in_rechecks.get_mut(&key) else { return };
                    if recheck.timer.as_ref().map(|timer| timer.id) != Some(id.load(Ordering::SeqCst)) {
                        return;
                    }
                    recheck.timer = None;
                    let busy = state.has_client(&key) || state.connection_commands.contains_key(&key);
                    drop(state);
                    if runtime.hooks().is_stopping() || busy || runtime.signs_in(&key) {
                        runtime.state().sign_in_rechecks.remove(&key);
                        return;
                    }
                }
                let _ = runtime.start_provider(&key, StartOptions { preserve_check_errors: true, ..Default::default() }, "starting").await;
                let mut state = runtime.state();
                if state.sign_in_rechecks.get(&key).is_some_and(|recheck| recheck.timer.is_none()) {
                    state.sign_in_rechecks.remove(&key);
                }
            })
        });
        timer_id.store(timer.id, Ordering::SeqCst);
        self.state().sign_in_rechecks.insert(provider.to_string(), Recheck { attempts: attempts + 1, timer: Some(timer) });
    }

    /// `#scheduleStartRetry(provider, schedule)`.
    fn schedule_start_retry(&self, provider: &str, schedule: bool) -> bool {
        let attempts = self.state().restart_attempts.get(provider).copied().unwrap_or(0);
        if !schedule || attempts >= 3 {
            return false;
        }
        self.state().restart_attempts.insert(provider.to_string(), attempts + 1);
        self.schedule_restart(provider, Duration::from_millis(5_000 * 2u64.pow(attempts)), true);
        true
    }

    // ----- models -----

    fn catalog_client(&self, provider: &str) -> Option<Arc<ClientHandle>> {
        let state = self.state();
        if state.off.contains(provider) { None } else { state.client(provider) }
    }

    /// `#refreshModelCatalog()`.
    async fn refresh_model_catalog(&self) -> HashSet<String> {
        let (serial_at_start, clients, signed_out) = {
            let mut state = self.state();
            state.models_read_at = Some(Instant::now());
            let clients: Vec<(String, Arc<ClientHandle>)> = drivers::BUILT_IN_PROVIDERS
                .iter()
                .filter(|provider| !state.off.contains(**provider))
                .filter_map(|provider| state.client(provider).map(|client| (provider.to_string(), client)))
                .collect();
            let signed_out: HashSet<String> = drivers::BUILT_IN_PROVIDERS
                .iter()
                .filter(|provider| state.row(provider).as_ref().and_then(st::row_state) == Some("sign-in-required"))
                .map(|provider| provider.to_string())
                .collect();
            (state.error_serial, clients, signed_out)
        };
        let mut reads = tokio::task::JoinSet::new();
        for (provider, client) in clients {
            let request_timeout = self.request_timeout;
            reads.spawn(async move {
                let started = Instant::now();
                let (read, source) = tokio::join!(catalog::read(&client, request_timeout, None), catalog::read_source(&client));
                (provider, client, read, source, started.elapsed())
            });
        }
        let mut results = HashMap::new();
        let mut source_changed = false;
        while let Some(joined) = reads.join_next().await {
            let Ok((provider, client, read, source, elapsed)) = joined else { continue };
            source_changed |= self.note_model_source(&provider, &client, source);
            match &read {
                Ok(read) => tracing::info!(
                    provider = provider.as_str(),
                    count = read.models.len(),
                    duration_ms = elapsed.as_millis() as u64,
                    "A provider listed its models."
                ),
                Err(failure) => tracing::warn!(
                    provider = provider.as_str(),
                    duration_ms = elapsed.as_millis() as u64,
                    timeout = failure.is_timeout(),
                    "A provider did not list its models."
                ),
            }
            results.insert(provider, read);
        }
        let refresh = self.state().catalog.apply_refresh(&|provider| signed_out.contains(provider), results);
        for provider in drivers::BUILT_IN_PROVIDERS {
            if let Some(failure) = refresh.failures.get(provider) {
                self.record_provider_error(provider, &failure.message());
            }
        }
        let mut changed = false;
        {
            let mut state = self.state();
            for provider in &refresh.fresh {
                if state.last_errors.get(provider).is_some_and(|error| error.serial <= serial_at_start) {
                    state.last_errors.remove(provider);
                    changed = true;
                }
            }
            for (provider, cause) in &refresh.timed_out {
                if state.relisting.contains(provider) {
                    state.held_list_timeouts.insert(provider.clone(), cause.clone());
                }
            }
        }
        if changed || source_changed {
            self.touch_status();
        }
        for provider in drivers::BUILT_IN_PROVIDERS.iter().filter(|provider| refresh.timed_out.contains_key(**provider)) {
            if !self.state().relisting.insert(provider.to_string()) {
                continue;
            }
            let (runtime, provider) = (self.arc(), provider.to_string());
            self.fork(async move {
                runtime.relist_models(&provider).await;
                runtime.release_relisting(&provider);
            });
        }
        for provider in drivers::BUILT_IN_PROVIDERS.iter().filter(|provider| refresh.failed.contains(**provider)) {
            let client = self.state().client(provider);
            let Some(client) = client else { continue };
            if !self.state().relisted_after_failure.insert(client.id) {
                continue;
            }
            let (runtime, provider) = (self.arc(), provider.to_string());
            self.fork(async move {
                for delay in FAILED_MODEL_LIST_RETRY_DELAYS {
                    tokio::time::sleep(delay).await;
                    if !runtime.state().is_current(&provider, &client) {
                        return;
                    }
                    if runtime.relist_models(&provider).await {
                        return;
                    }
                }
            });
        }
        refresh.fresh
    }

    /// `ModelCatalog.relist(provider, { quiet })`: `(relisted, quietFailure)`.
    async fn relist_catalog(&self, provider: &str, quiet: bool) -> (bool, bool) {
        let Some(client) = self.catalog_client(provider) else { return (false, false) };
        let started = Instant::now();
        let result = catalog::read(&client, self.request_timeout, Some(self.request_timeout)).await;
        if !self.catalog_client(provider).is_some_and(|current| current.id == client.id) {
            return (false, false);
        }
        let read = match result {
            Ok(read) => read,
            Err(failure) => {
                if !quiet {
                    self.record_provider_error(provider, &failure.message());
                }
                tracing::warn!(
                    provider,
                    duration_ms = started.elapsed().as_millis() as u64,
                    timeout = failure.is_timeout(),
                    "A provider did not list its models."
                );
                return (false, quiet);
            }
        };
        tracing::info!(
            provider,
            count = read.models.len(),
            duration_ms = started.elapsed().as_millis() as u64,
            "A provider listed its models."
        );
        if !self.state().catalog.apply_relist(provider, read, quiet) {
            return (false, false);
        }
        let source = catalog::read_source(&client).await;
        self.note_model_source(provider, &client, source);
        (self.catalog_client(provider).is_some_and(|current| current.id == client.id), false)
    }

    /// `ModelCatalog.#readSource(provider, client, catalog)`, with the read of the caller: true when the source that the
    /// app shows is another one. A process whose start settings changed starts again when it is idle.
    fn note_model_source(&self, provider: &str, client: &Arc<ClientHandle>, read: Option<catalog::SourceRead>) -> bool {
        let Some(read) = read else { return false };
        let mut state = self.state();
        if state.off.contains(provider) || !state.is_current(provider, client) {
            return false;
        }
        let shown = state.catalog.set_source(provider, read.source);
        let Some(settings) = read.start_settings else { return shown };
        let before = state.start_settings.insert(provider.to_string(), (client.id, settings.clone()));
        drop(state);
        if before.is_some_and(|(id, before)| id == client.id && before != settings) {
            tracing::info!(provider, "A provider's model settings changed while it ran.");
            let (runtime, provider) = (self.arc(), provider.to_string());
            self.fork(async move { runtime.start_settings_changed(&provider).await });
        }
        shown
    }

    /// `#relistModels(provider)`.
    fn relist_models(&self, provider: &str) -> BoxFuture<bool> {
        let runtime = self.arc();
        let provider = provider.to_string();
        Box::pin(async move {
            let serial_at_start = runtime.state().error_serial;
            if !runtime.relist_catalog(&provider, false).await.0 {
                return false;
            }
            {
                let mut state = runtime.state();
                if state.last_errors.get(&provider).is_some_and(|error| error.serial <= serial_at_start) {
                    state.last_errors.remove(&provider);
                }
            }
            runtime.touch_status();
            let client = runtime.state().client(&provider);
            if let Some(client) = client {
                let revision = runtime.state().config_revisions.get(&client.id).copied().unwrap_or(0);
                runtime.hooks().on_models_relisted(&provider, revision);
            }
            true
        })
    }

    /// `#rereadModels()`.
    async fn reread_models(&self) {
        if self.hooks().is_stopping() || !self.is_ready() {
            return;
        }
        let providers: Vec<String> = {
            let mut state = self.state();
            let now = Instant::now();
            if state.models_read_at.is_some_and(|at| now.duration_since(at) < MODEL_LIST_REREAD) {
                return;
            }
            state.models_read_at = Some(now);
            let providers: Vec<String> = state
                .clients
                .iter()
                .map(|(provider, _)| provider.clone())
                .filter(|provider| {
                    drivers::relists_while_running(provider) && !state.off.contains(provider) && !state.relisting.contains(provider)
                })
                .collect();
            for provider in &providers {
                state.relisting.insert(provider.clone());
            }
            providers
        };
        if providers.is_empty() {
            return;
        }
        let serial_at_start = self.state().error_serial;
        let mut rereads = tokio::task::JoinSet::new();
        for provider in providers {
            let runtime = self.arc();
            rereads.spawn(async move {
                let changed = runtime.reread_one(&provider, serial_at_start).await;
                runtime.release_relisting(&provider);
                changed
            });
        }
        let mut changed = false;
        while let Some(joined) = rereads.join_next().await {
            changed |= joined.unwrap_or(false);
        }
        if changed {
            self.touch_status();
        }
    }

    async fn reread_one(&self, provider: &str, serial_at_start: u64) -> bool {
        let list_of = |runtime: &Self| {
            let state = runtime.state();
            serde_json::to_string(&json!([state.catalog.models_of(provider), state.catalog.source(provider)])).unwrap_or_default()
        };
        let before = list_of(self);
        let mut changed = false;
        let (relisted, quiet_failure) = self.relist_catalog(provider, true).await;
        if quiet_failure {
            let held = self.state().held_list_timeouts.get(provider).cloned();
            if let Some(held) = held {
                self.record_provider_error(provider, &held.message());
                changed = true;
            }
        }
        if !relisted {
            return changed;
        }
        if list_of(self) != before {
            changed = true;
        }
        let mut state = self.state();
        if state.last_errors.get(provider).is_some_and(|error| error.serial <= serial_at_start) {
            state.last_errors.remove(provider);
            changed = true;
        }
        changed
    }

    /// `#relistLateModels(client)`.
    fn relist_late_models(&self, client: &Arc<ClientHandle>) {
        let provider = client.provider().to_string();
        {
            let mut state = self.state();
            if !state.is_current(&provider, client) {
                return;
            }
            if state.relisting.contains(&provider) {
                state.late_relists.insert(provider);
                return;
            }
            state.relisting.insert(provider.clone());
        }
        let runtime = self.arc();
        self.fork(async move {
            runtime.relist_models(&provider).await;
            runtime.release_relisting(&provider);
        });
    }

    /// `#releaseRelisting(provider)`.
    fn release_relisting(&self, provider: &str) {
        let late = {
            let mut state = self.state();
            state.relisting.remove(provider);
            state.held_list_timeouts.remove(provider);
            let client = state.client(provider);
            if state.late_relists.remove(provider) { client } else { None }
        };
        if let Some(client) = late {
            self.relist_late_models(&client);
        }
    }

    // ----- errors -----

    /// `#emitProviderError(provider, kind, error, agentId)`.
    fn emit_provider_error(&self, provider: &str, kind: &str, error: &ProviderError, agent_id: Option<&str>) {
        self.record_provider_error(provider, &error.message());
        let cause = (kind == "exited").then(|| {
            let cause = classify_failure(Some(&error_record(error)), &error.message());
            if cause == "unknown" { "provider_exited".to_string() } else { cause }
        });
        self.emit_error(&format!("{provider}_{kind}"), error, agent_id, cause);
        self.touch_status();
    }

    /// `emitError(code, error, agentId, context)` of the service: the `failure` record and the `error` event.
    fn emit_error(&self, code: &str, error: &ProviderError, agent_id: Option<&str>, cause_code: Option<String>) {
        let message = error.message();
        let mut record = Map::new();
        let cause = match cause_code {
            Some(cause) => {
                record.insert("causeCode".into(), json!(cause));
                cause
            }
            None => classify_failure(Some(&error_record(error)), &message),
        };
        record.insert("code".into(), json!(code));
        if let Some(agent_id) = agent_id {
            record.insert("agentId".into(), json!(agent_id));
        }
        record.insert("causeCode".into(), json!(cause));
        self.sink.failure(Value::Object(record));
        let message = self.redact_mcp(&message);
        tracing::warn!(code, agent_id, cause_code = cause.as_str(), message = shorten(&message).as_str(), "An agent error was reported.");
        let mut event = Map::new();
        event.insert("type".into(), json!("error"));
        if let Some(agent_id) = agent_id {
            event.insert("agentId".into(), json!(agent_id));
        }
        event.insert("code".into(), json!(code));
        event.insert("message".into(), json!(message));
        self.sink.emit(Value::Object(event));
    }

    /// `#recordProviderError(provider, error)`.
    fn record_provider_error(&self, provider: &str, message: &str) {
        let message = shorten(&self.redact_mcp(&redact_text(message)));
        let mut state = self.state();
        state.error_serial += 1;
        let serial = state.error_serial;
        state.last_errors.insert(provider.to_string(), LastError { message: message.clone(), at: now_ms(), serial });
        drop(state);
        tracing::warn!(provider, message = message.as_str(), "A provider failed.");
    }

    /// `#reportMcpServerFailure(provider, server, message, signIn)`.
    fn report_mcp_server_failure(&self, provider: &str, server: &str, message: &str, sign_in: Option<bool>) {
        let kind = if sign_in.unwrap_or_else(|| diag::is_mcp_sign_in_diagnostic(message)) {
            "sign_in"
        } else {
            diag::mcp_provider_failure_kind(message)
        };
        let key = [provider, server, kind].join("\u{0}");
        if !self.state().reported_mcp_failures.insert(key) {
            return;
        }
        let text = text_with(
            diag::mcp_provider_failure_text(kind),
            &[("provider", Param::Text(label(provider))), ("name", Param::Text(server))],
        );
        if kind == "sign_in" && self.context().report_mcp_sign_in(provider, server, &text) {
            return;
        }
        self.emit_error("mcp_server_not_started", &ProviderError::Other(text), None, None);
    }

    // ----- client events -----

    /// The start of `#bindClient(client)`: the config revision, then the engine side (`hooks.bindClient`).
    fn bind_client(&self, client: &Arc<ClientHandle>) {
        let revision = self.hooks().capture_config_revision();
        let host = self.host.read().unwrap_or_else(PoisonError::into_inner).upgrade();
        let bind = self.bind.read().unwrap_or_else(PoisonError::into_inner).clone();
        let host_reads = bind.is_some() && host.is_some();
        {
            let mut state = self.state();
            state.config_revisions.insert(client.id, revision);
            state.bound.retain(|(_, bound)| bound.strong_count() > 0);
            state.bound.push((client.id, Arc::downgrade(client)));
            if host_reads {
                state.host_reads.insert(client.id);
            }
        }
        if let (Some(bind), Some(host)) = (bind, host) {
            bind(&host, &client.shared());
        }
        self.hooks().bind_client(client);
    }

    /// Reads the client's events (on the I/O runtime): each goes to the engine's stream, then (when no host reader is
    /// bound) to the runtime's listeners through the spawner, in order.
    fn pump(&self, client: &Arc<ClientHandle>) {
        let Some(mut events) = client.take_events() else { return };
        let host_reads = self.state().host_reads.contains(&client.id);
        let me = self.me.clone();
        let spawner = Arc::clone(&self.spawner);
        let handle = Arc::clone(client);
        let task = async move {
            let mut ended = false;
            while let Some(event) = events.recv().await {
                if ended && matches!(&event, RuntimeEvent::Notification { method, .. } if method == "turn/started") {
                    tracing::warn!(provider = handle.provider(), "A turn that started after the end of its process is not shown.");
                    continue;
                }
                if matches!(event, RuntimeEvent::Exit { .. }) {
                    ended = true;
                    if let Some(runtime) = me.upgrade() {
                        runtime.state().exits.insert(handle.id, event.clone());
                    }
                }
                handle.forward(&event);
                if !host_reads {
                    let (me, handle) = (me.clone(), Arc::clone(&handle));
                    spawner(Box::pin(async move {
                        if let Some(runtime) = me.upgrade() {
                            runtime.on_client_event(&handle, event);
                        }
                    }));
                }
            }
            handle.close();
        };
        drop(self.io.spawn(task));
    }

    /// The handle of a bound client (also one that is no longer current but still lives).
    fn bound_handle(&self, client: &SharedClient) -> Option<Arc<ClientHandle>> {
        let state = self.state();
        state
            .bound
            .iter()
            .filter_map(|(_, bound)| bound.upgrade())
            .find(|bound| bound.is(client))
            .or_else(|| self.handle_of(&state, client))
    }

    /// The next item of a bound client's stream for the host's reader: the engine's events and the request
    /// cancellations in the order the provider produced them ([`super::client::ClientHandle::next_reader_event`]).
    pub fn next_reader_event(&self, client: &SharedClient) -> Option<ReaderEvent> {
        match self.bound_handle(client) {
            Some(handle) => handle.next_reader_event(),
            None => client.lock().unwrap_or_else(PoisonError::into_inner).next_event().map(ReaderEvent::Event),
        }
    }

    pub fn client_processes(&self) -> Vec<(String, String, ClientProcess)> {
        let bound: Vec<Arc<ClientHandle>> =
            self.state().bound.iter().filter_map(|(_, bound)| bound.upgrade()).collect();
        let Some(host) = self.host.read().unwrap_or_else(PoisonError::into_inner).upgrade() else { return Vec::new() };
        bound
            .iter()
            .flat_map(|handle| {
                let client = host.ports().client_id(&handle.shared());
                let provider = handle.client.provider().to_string();
                let processes = handle.client.processes().into_iter();
                processes.map(move |process| (client.clone(), provider.clone(), process))
            })
            .collect()
    }

    /// The async client under an engine client: for the `client.*` ports on the agent thread, which must not block on
    /// the engine client (its calls wait for the answer on the caller's thread).
    pub fn runtime_client(&self, client: &SharedClient) -> Option<Arc<dyn RuntimeClient>> {
        self.bound_handle(client).map(|handle| Arc::clone(&handle.client))
    }

    /// The runtime's listeners for one event of a bound client, called by the host's reader after the service's own
    /// listeners (the TS order of `#bindClient`). Server requests are not the runtime's.
    pub fn client_event(&self, client: &SharedClient, event: &ClientEvent) {
        let Some(handle) = self.bound_handle(client) else { return };
        let event = match event {
            ClientEvent::Notification(notification) => {
                RuntimeEvent::Notification { method: notification.method.clone(), params: notification.params.clone() }
            }
            ClientEvent::Request(_) => return,
            ClientEvent::Diagnostic { message, origin } => RuntimeEvent::Diagnostic {
                message: message.clone(),
                during_stop: origin.as_ref().is_some_and(|origin| origin.during_stop),
                stderr: origin.as_ref().is_some_and(|origin| origin.stderr),
            },
            ClientEvent::Exit { error } => {
                let stored = self.state().exits.remove(&handle.id);
                stored.unwrap_or_else(|| RuntimeEvent::Exit { message: error.clone(), detail: None, process_exit: false })
            }
        };
        self.on_client_event(&handle, event);
    }

    /// Waits on the caller's thread for the next event of a bound client's engine stream (for the host's reader).
    pub fn wait_client_event(&self, client: &SharedClient, timeout: Duration) -> ClientWait {
        match self.bound_handle(client) {
            Some(handle) => handle.wait_event(timeout),
            None => ClientWait::Closed,
        }
    }

    /// The listeners of `#bindClient` for one event.
    fn on_client_event(&self, client: &Arc<ClientHandle>, event: RuntimeEvent) {
        self.hooks().client_event(client, &event);
        match event {
            RuntimeEvent::Diagnostic { message, during_stop, stderr } => {
                self.on_diagnostic(client, &message, during_stop, stderr);
            }
            RuntimeEvent::Notification { method, params } => self.on_notification(client, &method, &params),
            RuntimeEvent::Exit { message, detail, process_exit } => {
                {
                    let mut state = self.state();
                    state.exits.remove(&client.id);
                    state.echo_readers.remove(&client.id);
                    state.host_reads.remove(&client.id);
                }
                self.codex_login_client_exited(client);
                let error = if process_exit {
                    ProviderError::Client(ClientFailure::ProcessExit { message, detail })
                } else {
                    ProviderError::Other(message)
                };
                self.handle_exit(client, error);
            }
            RuntimeEvent::Request { .. } | RuntimeEvent::RequestCancelled { .. } => {}
        }
    }

    /// The `diagnostic` listener of `#bindClient`.
    fn on_diagnostic(&self, client: &Arc<ClientHandle>, raw: &str, during_stop: bool, stderr: bool) {
        let provider = client.provider().to_string();
        let provider = provider.as_str();
        let echo = self.state().echo_readers.entry(client.id).or_default().read(raw);
        match echo {
            diag::EchoRead::Done(echo) => {
                let message = echo.error.as_deref().map(|error| shorten(&self.redact_mcp(error)));
                tracing::warn!(
                    provider,
                    method = echo.method.as_deref(),
                    message = message.as_deref(),
                    "A provider logged an error that it also sent as a reply."
                );
                return;
            }
            diag::EchoRead::Inside => return,
            diag::EchoRead::Other => {}
        }
        if !diag::reports_a_problem(raw) {
            return;
        }
        let redacted = self.redact_mcp(raw);
        let message = shorten(&redacted);
        let message = message.as_str();
        if during_stop {
            tracing::warn!(provider, message, "A provider wrote an error while CodeBot stopped it.");
            return;
        }
        if diag::is_mcp_session_closing_diagnostic(&redacted) {
            tracing::warn!(provider, message, "A provider did not start an MCP server of a closing session.");
            return;
        }
        if diag::is_mcp_subsystem_diagnostic(message) && !diag::is_tool_call_diagnostic(message) {
            let server = self.context().configured_mcp_server(&redacted);
            if !server.as_ref().is_some_and(|(_, built_in)| *built_in) {
                let name = server.map(|(name, _)| name);
                tracing::warn!(provider, server = name.as_deref(), message, "A provider reported an MCP server failure.");
                if let Some(name) = name
                    && provider != "codex"
                {
                    self.report_mcp_server_failure(provider, &name, &redacted, None);
                }
                return;
            }
        }
        if diag::is_telemetry_export_diagnostic(message) {
            tracing::warn!(provider, message, "A provider reported a telemetry export failure.");
            return;
        }
        if diag::is_tool_call_diagnostic(message) {
            tracing::warn!(provider, message, "A provider reported a failed tool call.");
            return;
        }
        if provider == "grok" && diag::is_usage_read_diagnostic(message) {
            tracing::warn!(provider, message, "A provider reported a failed usage reading.");
            return;
        }
        if diag::is_acp_handler_diagnostic(message) {
            tracing::warn!(provider, message, "A provider logged a request that it answered with an error.");
            return;
        }
        if diag::is_usage_limit_diagnostic(message)
            && provider != "cursor"
            && provider != "kimi"
            && drivers::reports_usage(provider)
        {
            tracing::warn!(provider, message, "A provider reported an exhausted usage limit.");
            self.refresh_usage_after_limit(&client.shared());
            return;
        }
        let logged_by = match provider {
            "codex" => Some("Codex logged a diagnostic."),
            "grok" => Some("Grok logged a diagnostic."),
            "hermes" => Some("Hermes logged a diagnostic."),
            "acp" if stderr => Some("A custom agent logged a diagnostic."),
            "mistral" => Some("Mistral Vibe logged a diagnostic."),
            _ => None,
        };
        if let Some(note) = logged_by {
            tracing::warn!(provider, message, "{note}");
            return;
        }
        if diag::is_glog_below_error_diagnostic(message)
            || diag::is_rust_log_below_error_diagnostic(message)
            || diag::is_structured_log_below_error_diagnostic(&redacted)
            || ((provider == "pi" || drivers::is_key_only_provider(provider)) && diag::is_pi_warning_diagnostic(message))
        {
            tracing::info!(provider, message, "A provider logged an info or warning record.");
            return;
        }
        if provider == "antigravity" {
            tracing::warn!(provider, message, "Gemini logged a diagnostic.");
            return;
        }
        self.emit_provider_error(provider, "diagnostic", &ProviderError::Other(diag::without_log_timestamp(message)), None);
    }

    /// The `notification` listener of `#bindClient`.
    fn on_notification(&self, client: &Arc<ClientHandle>, method: &str, params: &Value) {
        let provider = client.provider();
        let field = |key: &str| params.get(key).and_then(Value::as_str);
        match method {
            "configWarning" => {
                if let Some(summary) = field("summary").filter(|summary| diag::is_ignored_config_diagnostic(summary)) {
                    let message = shorten(&self.redact_mcp(summary));
                    tracing::warn!(provider, message = message.as_str(), "A provider ignored settings in its configuration.");
                }
            }
            "mcpServer/startupStatus/updated" => {
                let Some(key) = field("name").filter(|key| !key.is_empty()) else { return };
                if field("status") != Some("failed") {
                    return;
                }
                let message = shorten(&self.redact_mcp(field("error").unwrap_or_default()));
                match self.context().mcp_startup_failure(provider, key, &message) {
                    Some(failure) => {
                        tracing::warn!(
                            provider,
                            server = failure.server.as_deref().or(Some(failure.id.as_str())),
                            message = message.as_str(),
                            "A provider reported an MCP server failure."
                        );
                        if failure.github_tools {
                            self.report_github_tools_failure(provider);
                        }
                        if let Some(server) = failure.server {
                            let sign_in = field("failureReason") == Some("reauthenticationRequired")
                                || diag::is_mcp_sign_in_diagnostic(&message);
                            self.report_mcp_server_failure(provider, &server, &message, Some(sign_in));
                        }
                    }
                    None => {
                        tracing::warn!(provider, server = None::<&str>, message = message.as_str(), "A provider reported an MCP server failure.");
                    }
                }
            }
            CUSTOM_AGENT_MODELS_LISTED => self.relist_late_models(client),
            "account/login/completed" => self.complete_codex_login(client, params),
            "error" if field("message") == Some(with_provider("error.provider.signInExpired", provider).as_str()) => {
                self.turn_signed_out(client);
            }
            _ => {}
        }
    }

    /// `#reportGitHubToolsFailure(provider)`.
    fn report_github_tools_failure(&self, provider: &str) {
        let key = [provider, GITHUB_CONNECTOR_MCP_SERVER_ID].join("\u{0}");
        if !self.state().reported_mcp_failures.insert(key) {
            return;
        }
        let text = text_with("error.backend.githubToolsNotStarted", &[("provider", Param::Text(label(provider)))]);
        self.emit_error("mcp_server_not_started", &ProviderError::Other(text), None, None);
    }

    // ----- reloads, credentials and provider use -----

    /// `withCustomAgentRuntimeRemoval(operation)`: stops the ACP runtime and keeps it stopped while `operation` (the
    /// removal of the agent's files and records) runs. A busy ACP runtime refuses with `registryRemoveBusy`.
    pub async fn with_custom_agent_runtime_removal<T: Send + 'static>(
        &self,
        operation: impl FnOnce() -> BoxFuture<Result<T, ProviderError>> + Send + 'static,
    ) -> Result<T, ProviderError> {
        let runtime = self.arc();
        self.run_provider_connection_command("acp", false, move || -> BoxFuture<Result<T, ProviderError>> {
            Box::pin(async move {
                {
                    let mut state = runtime.state();
                    state.removing_custom_runtime = true;
                    state.replacing_cli.insert("acp".to_string());
                }
                runtime.hooks().on_provider_held("acp");
                crate::mailbox::record_restart_activity();
                let result = async {
                    let start = runtime.state().provider_starts.get("acp").cloned();
                    if let Some(start) = start {
                        let _ = start.wait().await;
                    }
                    if runtime.hooks().is_provider_busy("acp") {
                        return Err(ProviderError::Other(text("error.provider.registryRemoveBusy")));
                    }
                    runtime.stop_provider_client("acp").await;
                    operation().await
                }
                .await;
                {
                    let mut state = runtime.state();
                    state.removing_custom_runtime = false;
                    state.replacing_cli.remove("acp");
                }
                runtime.hooks().on_provider_resumed("acp");
                result
            })
        })
        .await
    }

    /// `#stopProviderClient(provider)`.
    async fn stop_provider_client(&self, provider: &str) {
        let client = {
            let mut state = self.state();
            let client = state.client(provider);
            if client.is_some() {
                state.delete_client(provider);
                state.cli.remove(provider);
                state.accounts.remove(provider);
            }
            client
        };
        if let Some(client) = client {
            let hooks = self.hooks();
            hooks.unload_client_threads(&client);
            client.client.stop().await;
            hooks.on_client_stopped(&client).await;
        }
        self.stop_own_clients(provider, false).await;
        if provider == "acp" {
            self.forget_removed_custom_agents();
        }
    }

    /// `#authenticateClient(provider, cli, { startTimeoutMs })`.
    async fn authenticate_client(
        &self,
        provider: &str,
        cli: &CliInfo,
        start_timeout: Option<Duration>,
    ) -> Result<(Arc<ClientHandle>, Map<String, Value>), ProviderError> {
        self.authenticate_client_in(provider, cli, start_timeout, self.context()).await
    }

    async fn authenticate_client_in(
        &self,
        provider: &str,
        cli: &CliInfo,
        start_timeout: Option<Duration>,
        context: Arc<dyn ProviderContext>,
    ) -> Result<(Arc<ClientHandle>, Map<String, Value>), ProviderError> {
        let created = read(&self.factory)
            .create(provider, cli, self.request_timeout, &*context)
            .map_err(|message| self.with_exit_detail(ProviderError::Other(message)))?;
        let client = ClientHandle::new(created, Some(self.io.clone()));
        self.describe(&client, cli);
        let result: Result<Map<String, Value>, ProviderError> = async {
            self.bind_client(&client);
            client.start().map_err(ProviderError::Other)?;
            self.pump(&client);
            let started = Instant::now();
            if let Err(failure) = self.initialize_client(&client, start_timeout).await {
                let error = self.with_exit_detail(failure.clone());
                if error.is_timeout() {
                    self.count_slow_start(provider, start_timeout);
                }
                tracing::warn!(
                    provider,
                    stage = "initialize",
                    duration_ms = started.elapsed().as_millis() as u64,
                    timeout = error.is_timeout(),
                    message = shorten(&self.redact_mcp(&error.message())).as_str(),
                    "A provider did not start."
                );
                return Err(failure);
            }
            tracing::info!(provider, duration_ms = started.elapsed().as_millis() as u64, "A provider answered initialize.");
            let answer = client.client.request("account/read", json!({ "refreshToken": false }), None).await?;
            let read = drivers::decode_account_for(provider, &answer).map_err(ProviderError::Other)?;
            let Some(account) = read.account else {
                return Err(ProviderError::SignIn(self.no_account_message(provider)));
            };
            drivers::validate_account(provider, &account).map_err(ProviderError::Other)?;
            Ok(account)
        }
        .await;
        match result {
            Ok(account) => Ok((client, account)),
            Err(error) => {
                client.client.stop().await;
                Err(self.with_exit_detail(error))
            }
        }
    }

    /// `#activateProviderClient(provider, client, cli, account, { notifyReady, disposals })`.
    async fn activate_provider_client(
        &self,
        provider: &str,
        client: Arc<ClientHandle>,
        cli: CliInfo,
        account: Map<String, Value>,
        notify_ready: bool,
        disposals: u64,
    ) -> Result<(), ProviderError> {
        let _permit = self.activation.lock().await;
        if self.disposed(disposals) {
            client.client.stop().await;
            return Ok(());
        }
        self.own_account_read(provider, &account);
        let (previous, other_account) = {
            let mut state = self.state();
            let previous = state.client(provider);
            let was_released = state.released.remove(provider);
            let same = previous.as_ref().is_some_and(|previous| previous.id == client.id);
            if !was_released && !same {
                *state.activations.entry(provider.to_string()).or_default() += 1;
            }
            state.set_client(provider, Arc::clone(&client));
            state.compaction_modes.insert(provider.to_string(), compaction_mode(&client));
            if !same {
                state.activated_at.insert(provider.to_string(), Instant::now());
            }
            state.cli.insert(provider.to_string(), cli.clone());
            let before = state.accounts.insert(provider.to_string(), account.clone());
            (previous, before.is_some_and(|before| !is_same_account(&before, &account)))
        };
        if other_account {
            self.forget_usage(provider);
        }
        let fresh = self.refresh_model_catalog().await;
        if !self.disposed(disposals) {
            let patch = {
                let state = self.state();
                let primary = if state.has_client(&state.preferred_provider) {
                    state.preferred_provider.clone()
                } else if state.has_client("codex") {
                    "codex".to_string()
                } else {
                    provider.to_string()
                };
                let mut patch = Map::new();
                patch.insert("phase".into(), json!("ready"));
                patch.insert("cliVersion".into(), json!(state.cli_version(&primary)));
                patch.insert("auth".into(), drivers::auth_state(&primary, state.accounts.get(&primary)));
                patch.insert(
                    "providers".into(),
                    Value::Array(st::update_provider_status(
                        Some(&state.providers()),
                        provider,
                        &st::row([
                            ("state", json!("available")),
                            ("version", json!(cli.version)),
                            ("message", Value::Null),
                            ("email", account.get("email").cloned().unwrap_or(Value::Null)),
                        ]),
                    )),
                );
                patch.insert("capabilities".into(), state.capabilities_with(&[("chat", "ready"), ("browser", "ready")]));
                patch.insert("message".into(), Value::Null);
                patch
            };
            self.hooks().clear_loaded_threads();
            self.set_status(patch);
            if fresh.contains(provider) {
                let revision = self.state().config_revisions.get(&client.id).copied().unwrap_or(0);
                let (hooks, provider) = (self.hooks(), provider.to_string());
                self.fork(async move {
                    let _ = hooks.on_provider_activated(&provider, revision).await;
                });
            }
        }
        if self.disposed(disposals) {
            let current = self.state().is_current(provider, &client);
            if current {
                self.state().delete_client(provider);
            }
            client.client.stop().await;
            if let Some(previous) = previous.filter(|previous| previous.id != client.id) {
                previous.client.stop().await;
            }
            return Ok(());
        }
        if let Some(previous) = previous.filter(|previous| previous.id != client.id) {
            let background_work = previous.client.runs_background_work();
            tracing::info!(provider, background_work, "A provider CLI replaced the one that ran.");
            previous.client.stop().await;
            self.hooks().on_client_stopped(&previous).await;
        }
        if self.disposed(disposals) {
            return Ok(());
        }
        if notify_ready && !self.disposed(disposals) {
            self.hooks().on_providers_ready().await.map_err(ProviderError::Other)?;
        }
        Ok(())
    }

    /// `#reprobeProvider(provider, { releaseOldClientOnFailure })`.
    fn reprobe_provider(&self, provider: &str, release_old_on_failure: bool) -> BoxFuture<Result<Value, ProviderError>> {
        let runtime = self.arc();
        let provider = provider.to_string();
        Box::pin(async move {
            let provider = provider.as_str();
            if runtime.hooks().is_provider_busy(provider) {
                return Err(ProviderError::Other(with_provider("error.provider.cliBusyReconnect", provider)));
            }
            runtime.set_provider_connection_state(provider, false);
            runtime.state().replacing_cli.insert(provider.to_string());
            runtime.hooks().on_provider_held(provider);
            let mut version: Option<String> = None;
            let result: Result<Value, ProviderError> = async {
                let disposals = runtime.state().disposals;
                let resolved = runtime.resolve_provider_cli(provider, true).await?;
                version = Some(resolved.version.clone());
                let wait = runtime.long_start_wait(provider);
                let (client, account) = runtime.authenticate_client(provider, &resolved, Some(wait)).await?;
                runtime.activate_provider_client(provider, client, resolved, account, false, disposals).await?;
                runtime.clear_provider_connection_state(provider);
                Ok(runtime.status())
            }
            .await;
            let result = match result {
                Err(ProviderError::SignIn(message)) => {
                    runtime.stop_provider_client(provider).await;
                    let cause = if message == runtime.no_account_message(provider) {
                        ProviderError::SignIn(runtime.sign_in_required_message(provider))
                    } else {
                        ProviderError::SignIn(message)
                    };
                    runtime.set_provider_connection_failure(provider, &cause, version.as_deref(), None, false);
                    Ok(runtime.status())
                }
                other => other,
            };
            if let Err(error) = &result {
                if release_old_on_failure {
                    runtime.release_client_with_old_credential(provider).await;
                }
                runtime.set_provider_connection_failure(provider, error, version.as_deref(), None, release_old_on_failure);
            }
            runtime.state().replacing_cli.remove(provider);
            runtime.hooks().on_provider_resumed(provider);
            result
        })
    }

    /// `#releaseClientWithOldCredential(provider)`.
    async fn release_client_with_old_credential(&self, provider: &str) {
        let client = self.state().client(provider);
        let Some(client) = client else { return };
        if self.hooks().is_provider_busy(provider) {
            return;
        }
        tracing::info!(provider, "Stopped a provider CLI that still uses the previous credential.");
        self.release_client(provider, &client).await;
    }

    /// `changeProviderCredential(provider, change)`: `change` saves the credential; then the CLI starts again with it.
    pub async fn change_provider_credential(
        &self,
        provider: &str,
        change: BoxFuture<Result<(), ProviderError>>,
    ) -> Result<Value, ProviderError> {
        let runtime = self.arc();
        let key = provider.to_string();
        self.run_provider_connection_command(provider, true, move || {
            Box::pin(async move { runtime.change_credential(&key, change).await })
        })
        .await
    }

    /// `#changeCredential(provider, change)`.
    async fn change_credential(&self, provider: &str, change: BoxFuture<Result<(), ProviderError>>) -> Result<Value, ProviderError> {
        let start = self.state().provider_starts.get(provider).cloned();
        if let Some(start) = start
            && let Some(Err(error)) = start.wait().await
        {
            return Err(error);
        }
        if self.hooks().is_provider_busy(provider) {
            return Err(ProviderError::Other(with_provider("error.provider.cliBusyRetry", provider)));
        }
        self.state().replacing_cli.insert(provider.to_string());
        self.hooks().on_provider_held(provider);
        if let Err(error) = change.await {
            self.state().replacing_cli.remove(provider);
            self.hooks().on_provider_resumed(provider);
            return Err(error);
        }
        self.count_activation(provider);
        self.forget_usage(provider);
        self.reprobe_provider(provider, true).await
    }

    /// `providerKeyChanged(provider)`: the CLI starts again with the saved key.
    pub async fn provider_key_changed(&self, provider: &str) -> Value {
        // `ProviderAccounts.keyChanged(provider)`: the account of the saved key is checked again.
        self.account_key_changed(provider).await;
        match self.change_provider_credential(provider, Box::pin(async { Ok(()) })).await {
            Ok(status) => status,
            Err(_) => self.status(),
        }
    }

    /// `reloadCustomProviderConfig(harness)`: `restarted`, `skipped-busy` or `not-running`.
    pub async fn reload_custom_provider_config(&self, harness: &str) -> &'static str {
        let (has_client, released) = {
            let mut state = self.state();
            state.environment_reload_pending.remove(harness);
            state.environment_reload_waits_since.remove(harness);
            (state.has_client(harness), state.released.contains(harness))
        };
        if !has_client {
            let runtime = self.arc();
            let key = harness.to_string();
            if released {
                self.fork(async move {
                    let _ = runtime.ensure_provider(&key).await;
                });
            } else if self.waits_for_endpoint(harness) {
                self.fork(async move {
                    let _ = runtime
                        .start_provider(&key, StartOptions { preserve_check_errors: true, ..Default::default() }, "starting")
                        .await;
                });
                return "restarted";
            }
            return "not-running";
        }
        if self.hooks().is_provider_busy(harness) || (harness == "claude" && self.runs_background_work(harness)) {
            self.state().environment_reload_pending.insert(harness.to_string());
            return "skipped-busy";
        }
        let runtime = self.arc();
        let key = harness.to_string();
        let result = self.run_provider_connection_command(harness, true, move || runtime.reprobe_provider(&key, false)).await;
        if result.is_err() && self.hooks().is_provider_busy(harness) {
            self.state().environment_reload_pending.insert(harness.to_string());
            return "skipped-busy";
        }
        "restarted"
    }

    /// `reloadCustomAgents()`: the first saved agent starts the process of the custom agents.
    pub async fn reload_custom_agents(&self) -> &'static str {
        let starts = {
            let state = self.state();
            !state.has_client("acp") && !state.released.contains("acp")
        };
        if starts && self.context().saved_custom_agents() > 0 {
            let _ = self.refresh_provider("acp").await;
            return if self.state().has_client("acp") { "restarted" } else { "not-running" };
        }
        let reloaded = self.reload_custom_provider_config("acp").await;
        if reloaded == "not-running" {
            self.forget_removed_custom_agents();
        }
        reloaded
    }

    /// The models of the custom agents leave the list with the last saved agent.
    fn forget_removed_custom_agents(&self) {
        if self.context().saved_custom_agents() == 0 {
            self.state().catalog.forget("acp");
            self.touch_status();
        }
    }

    /// `#waitsForEndpoint(harness)`.
    fn waits_for_endpoint(&self, harness: &str) -> bool {
        let waits = {
            let state = self.state();
            !state.off.contains(harness) && !state.connection_commands.contains_key(harness)
        };
        waits && !self.signs_in(harness) && self.sign_in_required(harness) && self.context().custom_providers_on(harness) > 0
    }

    /// `reloadAgentEnvironment()`: the providers that read the agent's variables at spawn start again with them.
    pub async fn reload_agent_environment(&self) {
        let mut reloads = tokio::task::JoinSet::new();
        for provider in SPAWN_ENVIRONMENT_PROVIDERS {
            let runtime = self.arc();
            reloads.spawn(async move { runtime.reload_agent_environment_for(provider).await });
        }
        while reloads.join_next().await.is_some() {}
    }

    /// `spawnSettingsChanged(provider)`: the variables of the provider changed, so its process starts again with them
    /// when it is idle (else when it stops being busy).
    pub async fn spawn_settings_changed(&self, provider: &str) {
        self.count_activation(provider);
        self.reload_agent_environment_for(provider).await;
    }

    /// `#reloadAgentEnvironment(provider)`.
    async fn reload_agent_environment_for(&self, provider: &str) {
        let waiting_since = {
            let mut state = self.state();
            if state.off.contains(provider) {
                return;
            }
            state.environment_reload_pending.remove(provider);
            let waiting_since = state.environment_reload_waits_since.remove(provider).unwrap_or_else(Instant::now);
            if !state.has_client(provider) {
                return;
            }
            waiting_since
        };
        // Claude's background commands have no time limit, so no wait ends them; a new Claude chat reads the environment
        // at its start anyway.
        let holds_background_work = (provider == "claude" || waiting_since.elapsed() < PROVIDER_BACKGROUND_WORK_WAIT)
            && self.state().client(provider).is_some_and(|client| client.client.runs_background_work());
        if self.hooks().is_provider_busy(provider) || holds_background_work {
            let mut state = self.state();
            state.environment_reload_pending.insert(provider.to_string());
            state.environment_reload_waits_since.insert(provider.to_string(), waiting_since);
            return;
        }
        let runtime = self.arc();
        let key = provider.to_string();
        let result = self.run_provider_connection_command(provider, true, move || runtime.reprobe_provider(&key, false)).await;
        if result.is_err() && self.hooks().is_provider_busy(provider) {
            self.state().environment_reload_pending.insert(provider.to_string());
        }
    }

    /// `setProviderOn(provider, on)`.
    pub async fn set_provider_on(&self, provider: &str, on: bool) -> Result<Value, ProviderError> {
        if provider == "acp" {
            return Err(ProviderError::Other("Invalid built-in provider.".into()));
        }
        let _change = self.use_changes.lock().await;
        let kept_by_project = {
            let state = self.state();
            if on == !state.setting_off.contains(provider) {
                drop(state);
                return Ok(self.status());
            }
            state.project_on.contains(provider)
        };
        let hooks = self.hooks();
        let context = self.context();
        if !on && kept_by_project {
            if hooks.is_provider_assigned(provider) {
                return Err(ProviderError::Other(with_provider("error.provider.inUse", provider)));
            }
            self.state().setting_off.insert(provider.to_string());
            if let Err(error) = context.save_provider_use(provider, on).await {
                self.state().setting_off.remove(provider);
                return Err(ProviderError::Other(error));
            }
            self.touch_status();
            return Ok(self.status());
        }
        if !on {
            if hooks.is_provider_assigned(provider) || hooks.is_provider_busy(provider) {
                return Err(ProviderError::Other(with_provider("error.provider.inUse", provider)));
            }
            let signs_in = self.signs_in(provider);
            let mut state = self.state();
            if signs_in
                || state.provider_refresh.is_some()
                || state.provider_starts.contains_key(provider)
                || state.connection_commands.contains_key(provider)
                || state.row(provider).as_ref().and_then(st::row_state) == Some("checking")
            {
                return Err(ProviderError::Other(text("error.provider.useBusy")));
            }
            state.off.insert(provider.to_string());
            state.setting_off.insert(provider.to_string());
        }
        if let Err(error) = context.save_provider_use(provider, on).await {
            if !on {
                let mut state = self.state();
                state.off.remove(provider);
                state.setting_off.remove(provider);
            }
            self.touch_status();
            return Err(ProviderError::Other(error));
        }
        if on {
            self.state().setting_off.remove(provider);
            if kept_by_project {
                self.touch_status();
                return Ok(self.status());
            }
            self.state().off.remove(provider);
            self.refresh_provider(provider).await?;
        } else {
            self.turn_off(provider).await;
        }
        Ok(self.status())
    }

    /// `setProjectProvidersOn(providers)`: true when a provider started or stopped.
    pub async fn set_project_providers_on(&self, providers: &[String]) -> Result<bool, ProviderError> {
        let _change = self.use_changes.lock().await;
        let next: Vec<String> = {
            let mut next: Vec<String> = Vec::new();
            for provider in providers.iter().filter(|provider| *provider != "acp") {
                if !next.contains(provider) {
                    next.push(provider.clone());
                }
            }
            next
        };
        let (stopping, starting) = {
            let state = self.state();
            let stopping: Vec<String> = state
                .project_on
                .iter()
                .filter(|provider| !next.contains(provider) && state.setting_off.contains(*provider))
                .cloned()
                .collect();
            let starting: Vec<String> = next
                .iter()
                .filter(|provider| !state.project_on.contains(provider) && state.setting_off.contains(*provider))
                .cloned()
                .collect();
            (stopping, starting)
        };
        for provider in &stopping {
            let busy = {
                let state = self.state();
                state.provider_starts.contains_key(provider) || state.connection_commands.contains_key(provider)
            };
            if self.hooks().is_provider_busy(provider) || busy || self.signs_in(provider) {
                return Err(ProviderError::Other(text("error.provider.useBusy")));
            }
        }
        self.state().project_on = OrderedSet(next);
        for provider in &stopping {
            self.state().off.insert(provider.clone());
            self.turn_off(provider).await;
        }
        for provider in &starting {
            self.state().off.remove(provider);
            let _ = self.refresh_provider(provider).await;
        }
        if stopping.is_empty() && starting.is_empty() {
            return Ok(false);
        }
        self.touch_status();
        Ok(true)
    }

    /// `#turnOff(provider)`.
    async fn turn_off(&self, provider: &str) {
        self.reset_restarts(provider);
        {
            let mut state = self.state();
            state.start_failures.remove(provider);
            state.released.remove(provider);
            state.exit_recovery.remove(provider);
            state.last_errors.remove(provider);
        }
        self.cancel_provider_restart(provider);
        self.stop_provider_client(provider).await;
        {
            let mut state = self.state();
            state.cli.remove(provider);
            state.accounts.remove(provider);
        }
        self.forget_usage(provider);
        self.update_row(provider, &st::row([("state", json!("not-started")), ("version", Value::Null), ("message", Value::Null)]));
        let patch = {
            let state = self.state();
            let remaining: Vec<String> =
                state.clients.iter().map(|(provider, _)| provider.clone()).chain(state.released.iter().cloned()).collect();
            let primary = if remaining.contains(&state.preferred_provider) {
                Some(state.preferred_provider.clone())
            } else {
                remaining.first().cloned()
            };
            let mut patch = Map::new();
            patch.insert("phase".into(), json!(if primary.is_some() { "ready" } else { "blocked" }));
            patch.insert(
                "cliVersion".into(),
                primary
                    .as_ref()
                    .and_then(|primary| state.row(primary))
                    .and_then(|row| row.get("version").cloned())
                    .unwrap_or(Value::Null),
            );
            patch.insert(
                "auth".into(),
                match &primary {
                    Some(primary) => drivers::auth_state(primary, state.accounts.get(primary)),
                    None => json!({ "kind": "unknown" }),
                },
            );
            patch.insert("message".into(), Value::Null);
            patch.insert(
                "capabilities".into(),
                state.capabilities_with(&[("chat", if primary.is_some() { "ready" } else { "unavailable" })]),
            );
            patch
        };
        self.set_status(patch);
    }

    /// `cancelProviderRestart(provider)`: ends a restart that waits for the provider's turns.
    pub fn cancel_provider_restart(&self, provider: &str) -> Value {
        let waits = matches!(self.state().idle_restarts.get(provider), Some(Some(_)));
        if waits {
            self.end_idle_restart(provider);
        }
        self.status()
    }

    /// `restartProviderWhenIdle(provider)`: now, or after the turns that run. New turns wait for the restart.
    pub async fn restart_provider(&self, provider: &str) -> Result<Value, ProviderError> {
        let (has_client, released, waits) = {
            let mut state = self.state();
            state.start_failures.remove(provider);
            (state.has_client(provider), state.released.contains(provider), state.idle_restarts.contains_key(provider))
        };
        if waits {
            let kept_turns = self.state().restarts_keeping_turns.remove(provider).is_some();
            if kept_turns {
                self.hooks().on_provider_held(provider);
                self.touch_status();
            }
            return Ok(self.status());
        }
        if !has_client {
            if released {
                let _ = self.ensure_provider(provider).await;
                return Ok(self.status());
            }
            return self.refresh_provider(provider).await;
        }
        if self.hooks().is_provider_busy(provider) {
            self.state().idle_restarts.insert(provider.to_string(), None);
            self.hooks().on_provider_held(provider);
            self.touch_status();
            self.check_idle_restart(provider).await;
            return Ok(self.status());
        }
        let runtime = self.arc();
        let key = provider.to_string();
        self.run_provider_connection_command(provider, true, move || runtime.reprobe_provider(&key, false)).await
    }

    /// `startSettingsChanged(provider)`: the provider's process starts again when it is idle, and new turns do not wait
    /// for that.
    async fn start_settings_changed(&self, provider: &str) {
        self.count_activation(provider);
        self.restart_when_idle(provider).await;
    }

    /// `#restartWhenIdle(provider, false)`: new turns do not wait for the restart.
    async fn restart_when_idle(&self, provider: &str) {
        {
            let mut state = self.state();
            if state.idle_restarts.contains_key(provider) || !state.has_client(provider) {
                return;
            }
            state.start_failures.remove(provider);
            state.idle_restarts.insert(provider.to_string(), None);
            state.restarts_keeping_turns.insert(provider.to_string(), Instant::now());
        }
        self.touch_status();
        self.check_idle_restart(provider).await;
    }

    /// `#checkRestartWhenIdle(provider)`: looks again each second until the provider is idle, then restarts it.
    fn check_idle_restart(&self, provider: &str) -> BoxFuture<()> {
        let runtime = self.arc();
        let provider = provider.to_string();
        Box::pin(async move {
            if !runtime.waits_for_restart(&provider) {
                return;
            }
            let busy = runtime.hooks().is_provider_busy(&provider);
            let (starting, waits_since, client) = {
                let state = runtime.state();
                let starting = state.provider_starts.contains_key(&provider)
                    || state.connection_commands.contains_key(&provider)
                    || state.replacing_cli.contains(&provider);
                (starting, state.restarts_keeping_turns.get(&provider).copied(), state.client(&provider))
            };
            // Claude's background work has no time limit, so no wait ends it.
            let background = waits_since.is_some_and(|since| provider == "claude" || since.elapsed() < PROVIDER_BACKGROUND_WORK_WAIT)
                && client.is_some_and(|client| client.client.runs_background_work());
            if busy || background || starting || runtime.signs_in(&provider) || !runtime.is_ready() {
                if busy && waits_since.is_none() {
                    runtime.hooks().release_person_waits(&provider);
                    runtime.hooks().end_dropped_turns(&provider);
                }
                runtime.look_again_for_restart(&provider);
                return;
            }
            runtime.state().idle_restarts.insert(provider.clone(), None);
            let kept_turns = runtime.state().restarts_keeping_turns.remove(&provider);
            if kept_turns.is_some() {
                runtime.hooks().on_provider_held(&provider);
            }
            let disposals = runtime.state().disposals;
            let (command, key) = (Arc::clone(&runtime), provider.clone());
            let result = runtime
                .run_provider_connection_command(&provider, true, move || {
                    Box::pin(async move {
                        if command.state().has_client(&key) { command.reprobe_provider(&key, false).await } else { Ok(command.status()) }
                    })
                })
                .await;
            if runtime.disposed(disposals) || !runtime.waits_for_restart(&provider) {
                return;
            }
            if result.is_ok() || !runtime.hooks().is_provider_busy(&provider) {
                runtime.end_idle_restart(&provider);
            } else {
                if let Some(since) = kept_turns {
                    runtime.state().restarts_keeping_turns.insert(provider.clone(), since);
                    runtime.hooks().on_provider_resumed(&provider);
                }
                runtime.look_again_for_restart(&provider);
            }
        })
    }

    fn waits_for_restart(&self, provider: &str) -> bool {
        self.state().idle_restarts.contains_key(provider)
    }

    fn look_again_for_restart(&self, provider: &str) {
        let key = provider.to_string();
        let timer = self.timer(PROVIDER_RESTART_POLL, move |runtime| Box::pin(async move { runtime.check_idle_restart(&key).await }));
        self.state().idle_restarts.insert(provider.to_string(), Some(timer));
    }

    /// `#endRestartWhenIdle(provider)`.
    fn end_idle_restart(&self, provider: &str) {
        let ended = {
            let mut state = self.state();
            state.restarts_keeping_turns.remove(provider);
            state.idle_restarts.remove(provider)
        };
        let Some(timer) = ended else { return };
        if let Some(timer) = timer {
            timer.clear();
        }
        self.touch_status();
        self.hooks().on_provider_resumed(provider);
    }

    pub async fn choose_installed_cli(&self, provider: &str, installed: bool) -> Result<Value, ProviderError> {
        self.require_provider_on(provider)?;
        let chosen = {
            let mut state = self.state();
            state.installed_fallback.remove(provider);
            state.installed_chosen.contains(provider)
        };
        if installed != chosen {
            self.context().save_installed_cli_choice(provider, installed).await.map_err(ProviderError::Other)?;
            let mut state = self.state();
            if installed {
                state.installed_chosen.insert(provider.to_string());
            } else {
                state.installed_chosen.remove(provider);
            }
        }
        self.restart_provider(provider).await
    }

    /// `markStopped()`.
    pub fn mark_stopped(&self) {
        let mut patch = Map::new();
        patch.insert("phase".into(), json!("stopped"));
        patch.insert("message".into(), Value::Null);
        self.set_status(patch);
    }

    /// `dispose()`: stops the timers and gives the clients to stop.
    pub fn dispose(&self) -> Vec<Arc<ClientHandle>> {
        self.dispose_sign_ins();
        let account_clients = self.dispose_accounts();
        let mut state = self.state();
        state.disposals += 1;
        for (_, timer) in state.restart_timers.drain() {
            timer.clear();
        }
        for timer in state.idle_restarts.drain().filter_map(|(_, timer)| timer) {
            timer.clear();
        }
        state.restarts_keeping_turns.clear();
        for (_, recheck) in state.sign_in_rechecks.drain() {
            if let Some(timer) = recheck.timer {
                timer.clear();
            }
        }
        if let Some(timer) = state.idle_check.take() {
            timer.clear();
        }
        if let Some(timer) = state.sign_in_check.take() {
            timer.clear();
        }
        state.sign_in_files.clear();
        state.released.clear();
        state.connection_commands.clear();
        std::mem::take(&mut state.clients).into_iter().map(|(_, client)| client).chain(account_clients).collect()
    }
}

/// The options of one provider's start in `#connect`.
#[derive(Clone, Copy)]
struct StartOne {
    start_timeout: Option<Duration>,
    single: bool,
    prefer_installed: bool,
    disposals: u64,
}

/// The usage limits of `before` are also those of `now`.
fn is_same_account(before: &Map<String, Value>, now: &Map<String, Value>) -> bool {
    let field = |account: &Map<String, Value>, key: &str| account.get(key).filter(|value| !value.is_null()).cloned();
    ["type", "email", "organization", "planType"].into_iter().all(|key| field(before, key) == field(now, key))
}

/// `client.contextCompaction ?? "unsupported"`.
fn compaction_mode(client: &ClientHandle) -> String {
    use codebot_runtime::agent_client::ContextCompaction;
    match client.client.capabilities().context_compaction {
        Some(ContextCompaction::Events) => "events",
        Some(ContextCompaction::Request) => "request",
        Some(ContextCompaction::Native) => "native",
        Some(ContextCompaction::Handoff) => "handoff",
        Some(ContextCompaction::Unsupported) | None => "unsupported",
    }
    .to_string()
}

/// `#startStoppedMessage(provider, reason)`.
fn start_stopped_message(state: &State, provider: &str, reason: Option<&str>) -> String {
    match reason {
        Some(reason) if state.start_waits_for_user.contains(provider) && user_must_fix_start(Some(reason)) => reason.to_string(),
        _ => with_provider("error.provider.startPaused", provider),
    }
}

/// `isCodexServiceUnreachable(error)`.
fn is_codex_service_unreachable(error: &ProviderError) -> bool {
    matches!(error, ProviderError::Client(ClientFailure::Rpc { message, .. }) if CODEX_SERVICE_UNREACHABLE.contains(&message.as_str()))
}

/// `isOpenCodeInternalFailure(error)`; `Some(true)`: OpenCode still loads (`isOpenCodeStarting`).
fn open_code_internal_failure(error: &ProviderError) -> Option<bool> {
    let ProviderError::Client(ClientFailure::Rpc { code: -32603, message, data }) = error else { return None };
    let name = data.as_ref().and_then(|data| data.get("errorName")).and_then(Value::as_str);
    (message == OPENCODE_INTERNAL_FAILURE).then_some(name == Some("ServiceUnavailableError"))
}

/// The error as `classifyFailure` reads it.
fn error_record(error: &ProviderError) -> Value {
    match error {
        ProviderError::Cli(error) => json!({ "name": "CodexCliError", "message": error.message, "code": error.code }),
        ProviderError::Client(ClientFailure::Rpc { code, message, data }) => {
            json!({ "name": "AppServerError", "message": message, "code": code, "data": data })
        }
        ProviderError::Client(ClientFailure::Timeout { .. }) => json!({ "name": "RequestTimeoutError", "message": error.message() }),
        ProviderError::Client(ClientFailure::TimedOut(message)) => json!({ "name": "TimeoutError", "message": message }),
        ProviderError::Client(ClientFailure::ProcessExit { .. }) => {
            json!({ "name": "AgentProcessExitError", "message": error.message() })
        }
        ProviderError::SignIn(message) => json!({ "name": "ProviderSignInError", "message": message }),
        ProviderError::Client(ClientFailure::MissingSession(message)) => {
            json!({ "name": "MissingPiSessionError", "message": message })
        }
        _ => json!({ "name": "Error", "message": error.message() }),
    }
}

/// `hasZeroRealtimeLimit()`: Linux only.
fn has_zero_realtime_limit() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    std::fs::read_to_string("/proc/self/limits").is_ok_and(|limits| {
        limits.lines().any(|line| {
            let mut words = line.strip_prefix("Max realtime timeout").map(str::split_whitespace).into_iter().flatten();
            line.starts_with("Max realtime timeout") && words.next().is_some() && words.next() == Some("0")
        })
    })
}

/// `providerForAgent(agent)`.
pub fn provider_for_agent(agent: &Value) -> String {
    agent.get("provider").and_then(Value::as_str).unwrap_or("codex").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_outside_of_the_app_is_seen_for_each_provider_that_has_a_file_for_it() {
        let names = |provider: &str| -> Vec<String> {
            sign_in_files(provider)
                .iter()
                .map(|file| std::path::Path::new(file).file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        for (provider, files) in [
            ("pi", vec!["auth.json", "models.json"]),
            ("codex", vec!["auth.json"]),
            ("grok", vec!["auth.json"]),
            ("devin", vec!["credentials.toml"]),
            ("copilot", vec!["config.json"]),
            ("mistral", vec![".env", "config.toml"]),
            ("hermes", vec!["auth.json", ".env", "config.yaml"]),
        ] {
            assert_eq!(names(provider), files, "{provider}");
        }
        assert!(names("claude").is_empty());
    }
}
