//! `PiAgentClient` of `src/backend/pi-client.ts`: the Codex-shaped client of the Pi CLI. Each thread has its own
//! `pi --mode rpc` process (`PiRpc`); its records become `item/*`, `turn/*`, `error` and usage notifications, and
//! Pi's questions become `item/tool/requestUserInput` server requests. Model lists and history reads of a thread that
//! is not open use a short process.

use super::extensions::{
    PiExtension, RelayOptions, create_custom_endpoint_extension, create_key_extension, create_mcp_extension,
    custom_endpoint_secrets, js_number, pi_mcp_server_keys, pi_mcp_start_failures, write_private,
};
use super::failure::{
    FailureText, failure_text, is_context_too_small_failure, is_pi_compaction_no_op, pi_failure_cause,
};
use super::messages::{get_string, pi_message_items, pi_prompt, pi_shell_command, pi_text, node_fs_error};
use super::redaction::{
    redact_mcp_record, redact_mcp_secret_values, redact_mcp_values, secret_forms, with_own_ids,
};
use super::rpc::{PiRpc, RpcSignal, RpcSignals, Wait};
use super::{
    PiBridge, PiFailure, PiHistory, PiMcpServers, PiMcpSession, PiSignal, PiStdioRelay, PiToolCaller, texts,
};
use crate::acp_failure::classify_failure;
use crate::acp_history::without_turn_context;
use crate::process::{Platform, SpawnTarget, cli_spawn_target};
use base64::Engine;
use codebot_runtime::attention_prompts::secret_elicitation_field;
use codebot_runtime::context_budget::CONTEXT_COMPACTION_THRESHOLD;
use codebot_runtime::prompts::turn_context::{TurnContext, js_number_string};
use codebot_runtime::redaction::{process_redactor, redact_text};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// `PI_REQUEST_TIMEOUT_MS`.
const PI_REQUEST_TIMEOUT: Duration = super::rpc::PI_REQUEST_TIMEOUT;

/// `PI_IDLE_THREAD_LIMIT`.
const PI_IDLE_THREAD_LIMIT: usize = 1;

/// `PI_LONG_CACHE_TTL_MS`.
const PI_LONG_CACHE_TTL_MS: u64 = 60 * 60_000;

/// The time limit of `get_session_stats` after a turn and a compaction.
const STATS_TIMEOUT: Duration = Duration::from_secs(2);

/// The default time limit of `thread/compact/start`.
const COMPACTION_TIMEOUT: Duration = Duration::from_secs(120);

/// `PI_SESSION_HEADER_BYTES`.
const PI_SESSION_HEADER_BYTES: usize = 65_536;

/// `PI_THINKING_LEVELS`.
const PI_THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

const UI_METHODS: [&str; 4] = ["confirm", "select", "input", "editor"];

const CANCELLED_REQUEST: &str = "The provider cancelled the request.";

/// The timers of the client (TS constants), so that a test can make them short.
#[derive(Debug, Clone, Copy)]
pub struct PiTimers {
    /// `PI_TURN_STALL_MS`.
    pub turn_stall: Duration,
    /// `PI_THREAD_IDLE_RELEASE_MS`.
    pub idle_release: Duration,
    /// `PI_START_TIMEOUT_MS`.
    pub start: Duration,
    /// `PI_CATALOG_REFRESH_TIMEOUT_MS`.
    pub catalog_refresh: Duration,
}

impl Default for PiTimers {
    fn default() -> Self {
        Self {
            turn_stall: Duration::from_secs(10 * 60),
            idle_release: Duration::from_secs(5 * 60),
            start: Duration::from_secs(120),
            catalog_refresh: Duration::from_secs(4),
        }
    }
}

/// `keyProvider`: the key-only provider (inception, deepseek, openrouter) and its saved key.
#[derive(Clone)]
pub struct PiKeyProvider {
    pub id: String,
    pub api_key: Arc<dyn Fn() -> Option<String> + Send + Sync>,
}

/// `PiProviderOptions` and the CLI (`AgentCliInfo`).
#[derive(Clone)]
pub struct PiOptions {
    /// `cli.executable`.
    pub executable: String,
    /// `cli.launchPath` (`cliPathEnvironment`: the `PATH` of the process).
    pub launch_path: Option<String>,
    /// `process.env`; `None`: the environment of this process.
    pub base_environment: Option<Vec<(String, String)>>,
    /// `os.homedir()`; `None`: `HOME` (`USERPROFILE` on Windows).
    pub home: Option<PathBuf>,
    pub request_timeout: Option<Duration>,
    pub discovery_cwd: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    pub confine: Option<Arc<dyn Fn(SpawnTarget) -> SpawnTarget + Send + Sync>>,
    pub extra_env: Option<Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync>>,
    pub key_provider: Option<PiKeyProvider>,
    /// `customEndpoints()`: `CustomProviderConfig` values.
    pub custom_endpoints: Option<Arc<dyn Fn() -> Vec<Value> + Send + Sync>>,
    pub provider_state_directory: Option<PathBuf>,
    pub profile_generation: bool,
    pub mcp_servers: Option<PiMcpServers>,
    /// `mcpSecretValues(options.mcpServers?.() ?? [])`.
    pub mcp_secret_values: Option<Arc<dyn Fn() -> Vec<String> + Send + Sync>>,
    /// `reportMcpDrops(provider, dropped)`.
    pub report_mcp_drops: Option<Arc<dyn Fn(&str, &Value) + Send + Sync>>,
    pub bridge: Option<Arc<dyn PiBridge>>,
    pub stdio_relay: Option<Arc<dyn PiStdioRelay>>,
    pub history: Option<Arc<dyn PiHistory>>,
    pub timers: PiTimers,
    /// `process.platform === "win32"`.
    pub platform: Platform,
}

impl Default for PiOptions {
    fn default() -> Self {
        Self {
            executable: "pi".into(),
            launch_path: None,
            base_environment: None,
            home: None,
            request_timeout: None,
            discovery_cwd: None,
            confine: None,
            extra_env: None,
            key_provider: None,
            custom_endpoints: None,
            provider_state_directory: None,
            profile_generation: false,
            mcp_servers: None,
            mcp_secret_values: None,
            report_mcp_drops: None,
            bridge: None,
            stdio_relay: None,
            history: None,
            timers: PiTimers::default(),
            platform: Platform::current(),
        }
    }
}

/// What the client emits (`notification`, `request`, `diagnostic` and `exit` events of TS), in order.
#[derive(Debug, Clone, PartialEq)]
pub enum PiEvent {
    Notification { method: String, params: Value },
    /// A server request; answer it with [`PiClient::respond`] or [`PiClient::respond_error`].
    Request { id: String, method: String, params: Value, detach_after_ms: Option<u64> },
    /// The `signal` of a request aborted (`provider_stopped_waiting`: the reason is `PROVIDER_STOPPED_WAITING`).
    RequestCancelled { id: String, provider_stopped_waiting: bool },
    /// `diagnostic(text, origin)`: `during_stop` is the `duringStop` of the origin, `None` without origin.
    Diagnostic { message: String, during_stop: Option<bool> },
    /// The client cannot go on (`exit`).
    Exit { message: String },
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn now_seconds() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |elapsed| elapsed.as_millis() as f64 / 1_000.0)
}

/// The model keys that Pi knows only with its extensions on (`extensionModels`, shared by every client).
fn extension_models() -> MutexGuard<'static, HashSet<String>> {
    static CELL: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    lock(CELL.get_or_init(Mutex::default))
}

/// A list of keys in insertion order, as a JS `Map`.
struct Ordered<T> {
    entries: Vec<(String, T)>,
}

impl<T> Default for Ordered<T> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<T> Ordered<T> {
    fn get(&self, key: &str) -> Option<&T> {
        self.entries.iter().find(|(known, _)| known == key).map(|(_, value)| value)
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut T> {
        self.entries.iter_mut().find(|(known, _)| known == key).map(|(_, value)| value)
    }

    fn set(&mut self, key: &str, value: T) {
        match self.get_mut(key) {
            Some(slot) => *slot = value,
            None => self.entries.push((key.to_string(), value)),
        }
    }

    fn remove(&mut self, key: &str) -> Option<T> {
        let at = self.entries.iter().position(|(known, _)| known == key)?;
        Some(self.entries.remove(at).1)
    }

    fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

struct PiTurn {
    seq: u64,
    id: String,
    started_at: f64,
    message_index: u64,
    items: Ordered<Value>,
    stopped: bool,
    failure: Option<String>,
    failure_cause: Option<String>,
    finishing: bool,
    last_activity: Instant,
    open_tools: HashSet<String>,
    waiting_on_user: u32,
    compacting: bool,
    stalled: Option<String>,
    unprompted: bool,
}

#[derive(Default)]
struct ThreadState {
    turn: Option<PiTurn>,
    closed: bool,
    idle_release: Option<CancellationToken>,
    idle_since: u64,
    held_records: Option<Vec<Map<String, Value>>>,
}

struct PiThread {
    id: String,
    cwd: String,
    params: Value,
    rpc: PiRpc,
    mcp: Option<Arc<dyn PiMcpSession>>,
    extension: PiExtension,
    key_extension: Option<PiExtension>,
    deferred_mcp: bool,
    configured: bool,
    gate: Arc<Semaphore>,
    state: Mutex<ThreadState>,
}

impl PiThread {
    fn lock(&self) -> MutexGuard<'_, ThreadState> {
        lock(&self.state)
    }

    fn turn_id(&self) -> Option<String> {
        self.lock().turn.as_ref().map(|turn| turn.id.clone())
    }

    fn has_turn(&self, seq: u64) -> bool {
        self.lock().turn.as_ref().is_some_and(|turn| turn.seq == seq)
    }

    fn closed(&self) -> bool {
        self.lock().closed
    }
}

struct ClientState {
    running: bool,
    scope: CancellationToken,
    threads: Ordered<Arc<PiThread>>,
    released: Ordered<Value>,
    secrets: Vec<String>,
    cache_ttls: HashMap<String, u64>,
    turn_context: TurnContext,
    starting: Vec<PiRpc>,
    requests: HashMap<String, oneshot::Sender<Result<Value, String>>>,
}

struct Shared {
    options: PiOptions,
    provider: String,
    events: mpsc::UnboundedSender<PiEvent>,
    state: Mutex<ClientState>,
    opening: tokio::sync::Mutex<()>,
    turns: AtomicU64,
}

/// The thread of a process while it opens (`let thread: PiThread | null` of `#open`).
#[derive(Default)]
struct Slot {
    thread: Mutex<Option<Arc<PiThread>>>,
}

impl Slot {
    fn get(&self) -> Option<Arc<PiThread>> {
        lock(&self.thread).clone()
    }
}

/// The Pi client.
#[derive(Clone)]
pub struct PiClient {
    shared: Arc<Shared>,
}

fn record_of(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn get_record<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    record_of(value).and_then(|record| record.get(key)).filter(|inner| inner.is_object())
}

fn get_array<'a>(value: Option<&'a Value>, key: &str) -> &'a [Value] {
    record_of(value).and_then(|record| record.get(key)).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn command(kind: &str) -> Map<String, Value> {
    let mut command = Map::new();
    command.insert("type".into(), Value::String(kind.to_string()));
    command
}

fn command_with(kind: &str, fields: Value) -> Map<String, Value> {
    let mut out = command(kind);
    if let Value::Object(fields) = fields {
        out.extend(fields);
    }
    out
}

/// `requiredString(params, key)`.
fn required_string(params: &Value, key: &str) -> Result<String, PiFailure> {
    match get_string(Some(params), key) {
        Some(value) if !value.is_empty() => Ok(value.to_string()),
        _ => Err(PiFailure::Other(format!("{key} is required."))),
    }
}

fn truthy_text(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

/// `providerModelValue(model)`: a `b64:` model id is base64url text.
pub fn provider_model_value(model: &str) -> String {
    let Some(encoded) = model.strip_prefix("b64:") else { return model.to_string() };
    let mut clean: String =
        encoded.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/')).collect();
    clean = clean.replace('-', "+").replace('_', "/");
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    );
    String::from_utf8_lossy(&engine.decode(clean).unwrap_or_default()).into_owned()
}

/// `encodedModelId(prefix, value)`.
pub fn encoded_model_id(prefix: &str, value: &str) -> String {
    let plain = format!("{prefix}{value}");
    if crate::models::is_agent_model(&plain) && !value.starts_with("b64:") {
        return plain;
    }
    format!("{prefix}b64:{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.as_bytes()))
}

/// `piModelSelection(provider, model)`: `{ provider, modelId }`.
fn pi_model_selection(provider: &str, model: &str) -> Option<(String, String)> {
    if provider != "pi" {
        return Some((provider.to_string(), provider_model_value(model)));
    }
    let separator = model.find('/')?;
    if separator < 1 {
        return None;
    }
    Some((model[..separator].to_string(), provider_model_value(&model[separator + 1..])))
}

/// `piThinkingLevels(model)`.
fn pi_thinking_levels(model: &Value) -> Vec<&'static str> {
    if model.get("reasoning") != Some(&Value::Bool(true)) {
        return Vec::new();
    }
    let map = get_record(Some(model), "thinkingLevelMap");
    PI_THINKING_LEVELS
        .iter()
        .copied()
        .filter(|level| {
            let mapped = map.and_then(|map| map.get(*level));
            if mapped == Some(&Value::Null) {
                return false;
            }
            if *level == "xhigh" || *level == "max" { mapped.is_some() } else { true }
        })
        .collect()
}

/// `PI_CATALOG_KEY_VARIABLES`.
fn catalog_key_variable(provider: &str) -> Option<&'static str> {
    match provider {
        "deepseek" => Some("DEEPSEEK_API_KEY"),
        "openrouter" => Some("OPENROUTER_API_KEY"),
        _ => None,
    }
}

/// A finite JSON number at or above `min` (`more`: above it), as `Schema.Finite.check(...)`.
fn finite_at_least(value: Option<&Value>, min: f64, more: bool) -> Option<(f64, Value)> {
    let number = value.filter(|value| value.is_number())?;
    let float = number.as_f64()?;
    let ok = float.is_finite() && if more { float > min } else { float >= min };
    ok.then(|| (float, number.clone()))
}

/// `PiContextUsage` of `stats.contextUsage`: the tokens and the window.
fn context_usage(stats: &Map<String, Value>) -> Option<((f64, Value), (f64, Value))> {
    let usage = stats.get("contextUsage").filter(|usage| usage.is_object())?;
    let tokens = finite_at_least(usage.get("tokens"), 0.0, false)?;
    let window = finite_at_least(usage.get("contextWindow"), 0.0, true)?;
    Some((tokens, window))
}

fn set_env(environment: &mut Vec<(String, String)>, key: &str, value: &str) {
    match environment.iter_mut().find(|(known, _)| known == key) {
        Some(entry) => entry.1 = value.to_string(),
        None => environment.push((key.to_string(), value.to_string())),
    }
}

/// Node's `path.resolve(base, path)`.
fn node_resolve(base: &str, path: &str) -> String {
    if cfg!(windows) {
        return codebot_bridge::node_path::win32_resolve(base, path, &|_| None);
    }
    let joined = if path.starts_with('/') { path.to_string() } else { format!("{base}/{path}") };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `piToolFilePaths(tool, args, cwd)`.
fn pi_tool_file_paths(tool: Option<&Value>, args: Option<&Value>, cwd: &str, home: &str, windows: bool) -> Option<Vec<String>> {
    let tool = tool.and_then(Value::as_str)?;
    if !matches!(tool, "read" | "write" | "edit") {
        return None;
    }
    let path = args.and_then(|args| args.get("path")).and_then(Value::as_str).map(|path| path.strip_prefix('@').unwrap_or(path))?;
    if path.is_empty() {
        return None;
    }
    let in_home = path.starts_with("~/") || (windows && path.starts_with("~\\"));
    if path == "~" || in_home {
        let rest: String = path.chars().skip(2).collect();
        return Some(vec![node_resolve(home, &rest)]);
    }
    Some(vec![node_resolve(cwd, path)])
}

/// `isNamespace(value)`.
fn is_namespace(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("namespace")
        && value.get("name").is_some_and(Value::is_string)
        && value.get("tools").and_then(Value::as_array).is_some_and(|tools| {
            tools.iter().all(|tool| {
                tool.get("type").and_then(Value::as_str) == Some("function")
                    && tool.get("name").is_some_and(Value::is_string)
                    && tool.get("inputSchema").is_some_and(Value::is_object)
            })
        })
}

/// `isToolResult(value)`.
fn is_tool_result(value: &Value) -> bool {
    value.get("success").is_some_and(Value::is_boolean)
        && value.get("contentItems").and_then(Value::as_array).is_some_and(|items| {
            items.iter().all(|item| match item.get("type").and_then(Value::as_str) {
                Some("inputText") => item.get("text").is_some_and(Value::is_string),
                Some("inputImage") => item.get("imageUrl").is_some_and(Value::is_string),
                _ => false,
            })
        })
}

/// `requireSessionFile(sessionFile)`.
async fn require_session_file(session_file: &str) -> Result<(), PiFailure> {
    if !Path::new(session_file).is_absolute() {
        return Err(PiFailure::MissingSession(texts::PI_SESSION_MISSING.into()));
    }
    match tokio::fs::metadata(session_file).await {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(PiFailure::MissingSession(texts::PI_SESSION_MISSING.into()))
        }
        Err(_) => Err(PiFailure::Other(texts::PI_SESSION_MISSING.into())),
    }
}

/// `piSessionOpensAtStart(sessionFile)`: Pi can open the file with `--session` (its header names a folder that is
/// there, or none).
async fn pi_session_opens_at_start(session_file: &str) -> bool {
    use tokio::io::AsyncReadExt;
    let Ok(mut file) = tokio::fs::File::open(session_file).await else { return false };
    let mut buffer = vec![0u8; PI_SESSION_HEADER_BYTES];
    let mut read = 0;
    while read < buffer.len() {
        match file.read(&mut buffer[read..]).await {
            Ok(0) => break,
            Ok(count) => read += count,
            Err(_) => return false,
        }
    }
    if read == 0 {
        return true;
    }
    let text = String::from_utf8_lossy(&buffer[..read]);
    let Some(end) = text.find('\n') else { return false };
    let Ok(Value::Object(header)) = serde_json::from_str::<Value>(&text[..end]) else { return false };
    if header.get("type").and_then(Value::as_str) != Some("session") {
        return false;
    }
    match header.get("cwd") {
        None => true,
        Some(Value::String(cwd)) if cwd.is_empty() => true,
        Some(Value::String(cwd)) => tokio::fs::metadata(cwd).await.is_ok(),
        Some(_) => false,
    }
}

/// `keepEmptySession(sessionFile)`: an empty file, when there is none yet (`wx`, `0600`).
async fn keep_empty_session(session_file: &str) {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let _ = options.open(session_file).await;
}

fn turn_value(id: &str, status: &str) -> Value {
    json!({ "id": id, "status": status })
}

impl PiClient {
    pub fn thread_processes(&self) -> Vec<(String, u32)> {
        let state = lock(&self.shared.state);
        state.threads.entries.iter().filter_map(|(id, thread)| Some((id.clone(), thread.rpc.pid()?))).collect()
    }

    /// `new PiAgentClient(cli, options)`.
    pub fn new(options: PiOptions) -> (PiClient, mpsc::UnboundedReceiver<PiEvent>) {
        let (events, receiver) = mpsc::unbounded_channel();
        let provider = options.key_provider.as_ref().map_or_else(|| "pi".to_string(), |key| key.id.clone());
        let client = PiClient {
            shared: Arc::new(Shared {
                options,
                provider,
                events,
                state: Mutex::new(ClientState {
                    running: false,
                    scope: CancellationToken::new(),
                    threads: Ordered::default(),
                    released: Ordered::default(),
                    secrets: Vec::new(),
                    cache_ttls: HashMap::new(),
                    turn_context: TurnContext::new(),
                    starting: Vec::new(),
                    requests: HashMap::new(),
                }),
                opening: tokio::sync::Mutex::new(()),
                turns: AtomicU64::new(0),
            }),
        };
        (client, receiver)
    }

    fn state(&self) -> MutexGuard<'_, ClientState> {
        lock(&self.shared.state)
    }

    fn options(&self) -> &PiOptions {
        &self.shared.options
    }

    pub fn provider(&self) -> &str {
        &self.shared.provider
    }

    pub fn running(&self) -> bool {
        self.state().running
    }

    /// `start()`.
    pub fn start(&self) {
        let mut state = self.state();
        if !state.running {
            state.scope = CancellationToken::new();
            state.running = true;
        }
    }

    /// `deferredMcpTools(id)`.
    pub fn deferred_mcp_tools(&self, id: &str) -> bool {
        self.state().threads.get(id).is_some_and(|thread| thread.deferred_mcp)
    }

    fn threads(&self) -> Vec<Arc<PiThread>> {
        self.state().threads.entries.iter().map(|(_, thread)| Arc::clone(thread)).collect()
    }

    /// `canReleaseProcess()`: no thread is in a turn.
    pub fn can_release_process(&self) -> bool {
        self.threads().iter().all(|thread| thread.lock().turn.is_none())
    }

    /// `imageInput()`.
    pub fn image_input(&self) -> bool {
        true
    }

    /// `promptCacheTtlMs(externalThreadId)`.
    pub fn prompt_cache_ttl_ms(&self, thread_id: &str) -> Option<u64> {
        self.state().cache_ttls.get(thread_id).copied()
    }

    /// `notify()`: Pi has no client notifications.
    pub fn notify(&self) {}

    /// `respond(id, value)`.
    pub fn respond(&self, id: &str, value: Value) {
        if let Some(pending) = self.state().requests.remove(id) {
            let _ = pending.send(Ok(value));
        }
    }

    /// `respondError(id, error)`.
    pub fn respond_error(&self, id: &str, message: &str) {
        if let Some(pending) = self.state().requests.remove(id) {
            let _ = pending.send(Err(message.to_string()));
        }
    }

    fn emit(&self, event: PiEvent) {
        let _ = self.shared.events.send(event);
    }

    fn diagnostic(&self, message: String, during_stop: Option<bool>) {
        self.emit(PiEvent::Diagnostic { message, during_stop });
    }

    fn is_current(&self, thread: &Arc<PiThread>) -> bool {
        self.state().threads.get(&thread.id).is_some_and(|known| Arc::ptr_eq(known, thread))
    }

    fn current(&self, id: &str) -> Option<Arc<PiThread>> {
        self.state().threads.get(id).cloned()
    }

    fn add_secrets(&self, values: impl IntoIterator<Item = String>) {
        let mut state = self.state();
        for value in values {
            if !state.secrets.contains(&value) {
                state.secrets.push(value);
            }
        }
    }

    /// `#secretValues()`.
    fn secret_values(&self) -> Vec<String> {
        let mut values = self.state().secrets.clone();
        if let Some(source) = &self.options().mcp_secret_values {
            values.extend(source());
        }
        secret_forms(values)
    }

    /// `#redact(text)`.
    fn redact(&self, text: &str) -> String {
        redact_mcp_values(&redact_text(text), &self.secret_values())
    }

    fn redactor(&self) -> Arc<dyn Fn(&str) -> String + Send + Sync> {
        let weak = Arc::downgrade(&self.shared);
        Arc::new(move |text: &str| match weak.upgrade() {
            Some(shared) => PiClient { shared }.redact(text),
            None => redact_text(text),
        })
    }

    fn home(&self) -> String {
        if let Some(home) = &self.options().home {
            return home.to_string_lossy().into_owned();
        }
        let variable = if self.options().platform == Platform::Windows { "USERPROFILE" } else { "HOME" };
        std::env::var(variable).unwrap_or_else(|_| "/".into())
    }

    fn discovery_cwd(&self) -> String {
        match &self.options().discovery_cwd {
            Some(cwd) => cwd(),
            None => std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_else(|_| ".".into()),
        }
    }

    fn base_environment(&self) -> Vec<(String, String)> {
        let mut environment = self.options().base_environment.clone().unwrap_or_else(|| codebot_bridge::process::environment().collect());
        if let Some(path) = &self.options().launch_path {
            set_env(&mut environment, "PATH", path);
        }
        environment
    }

    /// `#environment()`: the values of `extraEnv` count as secrets.
    fn environment(&self) -> Vec<(String, String)> {
        let extra = self.options().extra_env.as_ref().map(|extra| extra()).unwrap_or_default();
        self.add_secrets(extra.iter().map(|(_, value)| value.clone()));
        let mut environment = self.base_environment();
        for (key, value) in &extra {
            set_env(&mut environment, key, value);
        }
        environment
    }

    fn comspec(&self) -> Option<String> {
        self.base_environment().into_iter().find(|(key, _)| key.eq_ignore_ascii_case("ComSpec")).map(|(_, value)| value)
    }

    /// `#spawn(rpc, cwd, args, environment)`.
    fn spawn(&self, rpc: &PiRpc, cwd: &str, args: &[String], extra: &[(String, String)]) -> Result<(), PiFailure> {
        let mut argv = vec!["--mode".to_string(), "rpc".to_string()];
        argv.extend(args.iter().cloned());
        let target = cli_spawn_target(&self.options().executable, &argv, self.options().platform, self.comspec().as_deref());
        let target = match &self.options().confine {
            Some(confine) => confine(target),
            None => target,
        };
        let mut environment = self.environment();
        for (key, value) in extra {
            set_env(&mut environment, key, value);
        }
        rpc.start(&target, Path::new(cwd), &environment)
    }

    /// `#notify(method, thread, params)`, with the turn the thread has now.
    fn notify_thread(&self, method: &str, thread: &PiThread, params: Value) {
        let turn = thread.turn_id();
        self.notify_with(method, &thread.id, turn.as_deref(), params);
    }

    fn notify_with(&self, method: &str, thread_id: &str, turn_id: Option<&str>, params: Value) {
        let safe = if matches!(method, "codebot/usage" | "thread/tokenUsage/updated" | "turn/started" | "turn/completed") {
            params
        } else {
            with_own_ids(redact_mcp_record(&params, &self.secret_values()), &params)
        };
        let mut out = Map::new();
        out.insert("threadId".into(), json!(thread_id));
        if let Some(turn) = turn_id {
            out.insert("turnId".into(), json!(turn));
        }
        if let Value::Object(fields) = safe {
            for (key, value) in fields {
                out.insert(key, value);
            }
        }
        self.emit(PiEvent::Notification { method: method.to_string(), params: Value::Object(out) });
    }

    /// `#background(effect)`: runs in the client's scope; a failure becomes a diagnostic.
    fn background<F>(&self, work: F)
    where
        F: std::future::Future<Output = Result<(), PiFailure>> + Send + 'static,
    {
        let scope = self.state().scope.clone();
        let client = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = scope.cancelled() => {}
                result = work => {
                    if let Err(failure) = result {
                        client.diagnostic(client.redact(&failure.js_string()), None);
                    }
                }
            }
        });
    }

    /// `Effect.forkIn(effect, this.#scope)`.
    fn fork<F>(&self, work: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let scope = self.state().scope.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = scope.cancelled() => {}
                () = work => {}
            }
        });
    }

    /// `#requests.call(method, params, signal, detachAfterMs)`.
    async fn call_server(
        &self,
        method: &str,
        params: Value,
        signal: Option<PiSignal>,
        detach_after_ms: Option<u64>,
    ) -> Result<Value, PiFailure> {
        if signal.as_ref().is_some_and(PiSignal::is_aborted) {
            return Err(PiFailure::Other(CANCELLED_REQUEST.into()));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (resume, answer) = oneshot::channel();
        self.state().requests.insert(id.clone(), resume);
        self.emit(PiEvent::Request { id: id.clone(), method: method.to_string(), params, detach_after_ms });
        let aborted = async {
            match &signal {
                Some(signal) => signal.aborted().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            result = answer => match result {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(message)) => Err(PiFailure::Other(message)),
                Err(_) => Err(PiFailure::Other(texts::PI_STOPPED.into())),
            },
            () = aborted => {
                let stopped = signal.as_ref().is_some_and(PiSignal::provider_stopped_waiting);
                self.emit(PiEvent::RequestCancelled { id: id.clone(), provider_stopped_waiting: stopped });
                self.state().requests.remove(&id);
                Err(PiFailure::Other(CANCELLED_REQUEST.into()))
            }
        }
    }

    /// `stop()`.
    pub async fn stop(&self) {
        let (pending, starting) = {
            let mut state = self.state();
            state.running = false;
            (std::mem::take(&mut state.requests), state.starting.clone())
        };
        for (_, resume) in pending {
            let _ = resume.send(Err(texts::PI_STOPPED.into()));
        }
        for rpc in starting {
            rpc.stop().await;
        }
        drop(self.shared.opening.lock().await);
        for thread in self.threads() {
            let _ = self.close(&thread).await;
        }
        let scope = {
            let mut state = self.state();
            state.threads.clear();
            state.released.clear();
            state.scope.clone()
        };
        scope.cancel();
        if let Some(bridge) = &self.options().bridge {
            bridge.close().await;
        }
    }

    /// `#close(thread)`.
    async fn close(&self, thread: &Arc<PiThread>) -> Result<(), PiFailure> {
        {
            let mut state = thread.lock();
            state.closed = true;
            if let Some(idle) = state.idle_release.take() {
                idle.cancel();
            }
        }
        thread.rpc.stop().await;
        keep_empty_session(&thread.id).await;
        if let Some(mcp) = &thread.mcp {
            mcp.close();
        }
        let closed = thread.extension.close().await;
        if let Some(key) = &thread.key_extension {
            let _ = key.close().await;
        }
        closed
    }

    /// `releaseThread(id)`.
    pub async fn release_thread(&self, id: &str) -> Result<(), PiFailure> {
        let Some(thread) = self.current(id) else {
            let mut state = self.state();
            state.released.remove(id);
            state.turn_context.forget(id);
            return Ok(());
        };
        if thread.lock().turn.is_some() {
            return Err(PiFailure::Other(texts::PI_SESSION_BUSY.into()));
        }
        self.close(&thread).await?;
        let mut state = self.state();
        state.threads.remove(id);
        state.released.remove(id);
        state.turn_context.forget(id);
        Ok(())
    }

    /// `releaseIdleThreads()`.
    pub async fn release_idle_threads(&self) -> Result<(), PiFailure> {
        for thread in self.threads() {
            self.release_idle(&thread).await?;
        }
        Ok(())
    }

    /// `#releaseIdle(thread)`.
    async fn release_idle(&self, thread: &Arc<PiThread>) -> Result<(), PiFailure> {
        match Arc::clone(&thread.gate).try_acquire_owned() {
            Ok(_permit) => {
                if thread.lock().turn.is_some() || !self.is_current(thread) {
                    return Ok(());
                }
                {
                    let mut state = self.state();
                    if thread.configured {
                        state.released.set(&thread.id, thread.params.clone());
                    }
                    state.threads.remove(&thread.id);
                }
                self.close(thread).await
            }
            Err(_) => {
                if thread.lock().turn.is_none() && self.is_current(thread) {
                    self.arm_idle(thread);
                }
                Ok(())
            }
        }
    }

    /// `#armIdle(thread)`.
    fn arm_idle(&self, thread: &Arc<PiThread>) {
        let token = CancellationToken::new();
        {
            let mut state = thread.lock();
            if let Some(old) = state.idle_release.replace(token.clone()) {
                old.cancel();
            }
        }
        let client = self.clone();
        let target = Arc::clone(thread);
        let wait = self.options().timers.idle_release;
        tokio::spawn(async move {
            tokio::select! {
                () = token.cancelled() => {}
                () = tokio::time::sleep(wait) => {
                    {
                        let mut state = target.lock();
                        if state.idle_release.as_ref().is_some_and(|armed| armed.is_cancelled() || std::ptr::eq(armed, &token)) {
                            state.idle_release = None;
                        }
                    }
                    let inner = client.clone();
                    client.background(async move { inner.release_idle(&target).await });
                }
            }
        });
    }

    /// `#markIdle(thread)`.
    async fn mark_idle(&self, thread: Arc<PiThread>) -> Result<(), PiFailure> {
        if thread.lock().turn.is_some() || !self.is_current(&thread) {
            return Ok(());
        }
        thread.lock().idle_since = now_ms();
        self.arm_idle(&thread);
        let mut idle: Vec<(u64, Arc<PiThread>)> = self
            .threads()
            .into_iter()
            .filter_map(|candidate| {
                let state = candidate.lock();
                (state.turn.is_none() && state.idle_since > 0).then(|| (state.idle_since, Arc::clone(&candidate)))
            })
            .collect();
        idle.sort_by_key(|(since, _)| *since);
        let extra = idle.len().saturating_sub(PI_IDLE_THREAD_LIMIT);
        for (_, candidate) in idle.into_iter().take(extra) {
            self.release_idle(&candidate).await?;
        }
        Ok(())
    }

    /// `request(method, params, decoder, timeoutMs)`: the answer before the decoder.
    pub async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, PiFailure> {
        if !self.running() {
            return Err(PiFailure::Other(texts::PI_STOPPED.into()));
        }
        match method {
            "initialize" => Ok(json!({})),
            "account/rateLimits/read" => Ok(json!({ "rateLimits": null, "rateLimitsByLimitId": null })),
            "plugin/list" => Ok(json!({ "marketplaces": [] })),
            "account/read" => {
                let own = self.options().request_timeout.unwrap_or(PI_REQUEST_TIMEOUT);
                let start = timeout.unwrap_or_default().max(own);
                let models = self.models(timeout, Some(start)).await?;
                let account = if models.is_empty() { Value::Null } else { json!({ "type": self.provider(), "email": null }) };
                Ok(json!({ "account": account, "requiresOpenaiAuth": false }))
            }
            "model/list" => {
                self.refresh_catalog().await;
                let models = self.models(timeout, timeout).await?;
                Ok(json!({ "data": models }))
            }
            "thread/start" | "thread/resume" => {
                let resume = method == "thread/resume";
                let thread = {
                    let _opening = self.shared.opening.lock().await;
                    self.open(params.clone(), resume, true).await?
                };
                let resumed = resume && get_string(Some(&params), "threadId") == Some(thread.id.as_str());
                self.state().turn_context.set(&thread.id, &params, resumed);
                Ok(json!({ "thread": { "id": thread.id } }))
            }
            "thread/read" => {
                let id = required_string(&params, "threadId")?;
                let mut turns: Vec<Value> = Vec::new();
                if params.get("includeTurns") == Some(&Value::Bool(true)) {
                    let mut request = Map::new();
                    request.insert("threadId".into(), json!(id));
                    request.insert("items".into(), json!("full"));
                    if let Some(cwd) = truthy_text(get_string(Some(&params), "cwd")) {
                        request.insert("cwd".into(), json!(cwd));
                    }
                    for fragment in self.read_history(&Value::Object(request)).await? {
                        let mut turn = Map::new();
                        turn.insert("id".into(), fragment.get("turnId").cloned().unwrap_or(Value::Null));
                        if let Some(status) = fragment.get("status").filter(|status| super::messages::js_truthy(status)) {
                            turn.insert("status".into(), status.clone());
                        }
                        if let Some(started) = fragment.get("startedAt").filter(|started| super::messages::js_truthy(started)) {
                            turn.insert("startedAt".into(), started.clone());
                        }
                        turn.insert("items".into(), fragment.get("items").cloned().unwrap_or_else(|| json!([])));
                        turns.insert(0, Value::Object(turn));
                    }
                } else {
                    self.thread(&id, &params).await?;
                }
                Ok(json!({ "thread": { "id": id, "turns": turns } }))
            }
            "turn/start" | "turn/steer" => {
                let id = required_string(&params, "threadId")?;
                let thread = self.thread(&id, &params).await?;
                let _permit = Arc::clone(&thread.gate).acquire_owned().await.map_err(|_| PiFailure::Other(texts::PI_STOPPED.into()))?;
                if method == "turn/steer" { self.steer(&thread, &params).await } else { self.prompt(&thread, &params).await }
            }
            "turn/interrupt" => {
                let id = required_string(&params, "threadId")?;
                if let Some(thread) = self.current(&id) {
                    let active = {
                        let mut state = thread.lock();
                        match state.turn.as_mut() {
                            Some(turn) => {
                                turn.stopped = true;
                                true
                            }
                            None => false,
                        }
                    };
                    if active {
                        thread.rpc.request(command("clear_queue"), Wait::Default).await?;
                        thread.rpc.request(command("abort"), Wait::Default).await?;
                    }
                }
                Ok(json!({}))
            }
            "thread/compact/start" => {
                let id = required_string(&params, "threadId")?;
                let thread = self.thread(&id, &params).await?;
                let compacted = {
                    let _permit =
                        Arc::clone(&thread.gate).acquire_owned().await.map_err(|_| PiFailure::Other(texts::PI_STOPPED.into()))?;
                    thread.rpc.request(command("compact"), Wait::For(timeout.unwrap_or(COMPACTION_TIMEOUT))).await
                };
                if let Err(failure) = compacted {
                    self.compaction_failure(&thread, failure).await?;
                }
                if let Ok(stats) = thread.rpc.request(command("get_session_stats"), Wait::For(STATS_TIMEOUT)).await {
                    self.notify_context_usage(&thread, &stats);
                }
                Ok(json!({}))
            }
            _ => Err(PiFailure::Other(format!("Pi adapter does not implement {method}."))),
        }
    }

    /// `#compactionFailure(thread, failure)`: "nothing to compact" of a session that is not full is no failure.
    async fn compaction_failure(&self, thread: &Arc<PiThread>, failure: PiFailure) -> Result<(), PiFailure> {
        let message = failure.message();
        let no_op = is_pi_compaction_no_op(&message);
        let too_small = is_context_too_small_failure(&message);
        if !no_op && !too_small {
            return Err(failure);
        }
        let used_share = match thread.rpc.request(command("get_session_stats"), Wait::For(STATS_TIMEOUT)).await {
            Ok(stats) => context_usage(&stats).map(|((tokens, _), (window, _))| tokens / window),
            Err(_) => None,
        };
        let full = used_share.is_some_and(|share| share >= CONTEXT_COMPACTION_THRESHOLD);
        if full && too_small {
            return Err(PiFailure::Other(self.context_too_small()));
        }
        if !no_op || full || used_share.is_none() {
            return Err(failure);
        }
        Ok(())
    }

    /// `#contextTooSmall(reason)`.
    fn context_too_small(&self) -> String {
        texts::CONTEXT_TOO_SMALL.to_string()
    }

    /// `#failureText(message)`.
    fn failure_text(&self, message: Option<&str>) -> String {
        let redact = |text: &str| self.redact(text);
        match failure_text(self.provider(), message, &redact) {
            FailureText::Fixed(text) | FailureText::Plain(text) => text,
            FailureText::ContextTooSmall => self.context_too_small(),
        }
    }

    /// Pumps the records of a short process: Pi's questions are cancelled.
    fn pump_short(&self, rpc: &PiRpc, mut signals: RpcSignals, stopping: Option<Arc<AtomicBool>>, cancel_questions: bool) {
        let client = self.clone();
        let rpc = rpc.clone();
        tokio::spawn(async move {
            while let Some(signal) = signals.recv().await {
                match signal {
                    RpcSignal::Diagnostic(text) => {
                        let during = stopping.as_ref().map(|flag| flag.load(Ordering::SeqCst));
                        client.diagnostic(text, during);
                    }
                    RpcSignal::Record(record) => {
                        if cancel_questions {
                            cancel_question(&rpc, &record);
                        }
                    }
                    RpcSignal::Exit(_) => {}
                }
            }
        });
    }

    /// `#models(timeoutMs, startMs)`.
    async fn models(&self, timeout: Option<Duration>, start: Option<Duration>) -> Result<Vec<Value>, PiFailure> {
        let key_provider = self.options().key_provider.clone();
        if let Some(key) = &key_provider
            && truthy_text((key.api_key)().as_deref()).is_none()
        {
            return Ok(Vec::new());
        }
        let (rpc, signals) = PiRpc::new(self.provider(), self.redactor());
        self.pump_short(&rpc, signals, None, true);
        let key_extension = self.key_extension().await?;
        let mut args = vec!["--no-session".to_string(), "--no-tools".to_string()];
        if let Some(extension) = &key_extension {
            args.push("--extension".into());
            args.push(extension.path.to_string_lossy().into_owned());
        }
        let environment = key_extension.as_ref().map(|extension| extension.environment.clone()).unwrap_or_default();
        if let Err(error) = self.spawn(&rpc, &self.discovery_cwd(), &args, &environment) {
            if let Some(extension) = &key_extension {
                let _ = extension.close().await;
            }
            return Err(error);
        }
        let listed = async {
            let state = rpc.request(command("get_state"), Wait::or_default(start)).await?;
            let listed = rpc.request(command("get_available_models"), Wait::or_default(timeout)).await?;
            Ok::<_, PiFailure>((state, listed))
        }
        .await;
        rpc.stop().await;
        if let Some(extension) = &key_extension {
            let _ = extension.close().await;
        }
        let (state, listed) = listed?;
        let state = Value::Object(state);
        let listed = Value::Object(listed);
        let mut models = Vec::new();
        for model in get_array(Some(&listed), "models") {
            let (Some(provider), Some(id)) = (get_string(Some(model), "provider"), get_string(Some(model), "id")) else {
                continue;
            };
            if provider.is_empty() || id.is_empty() || key_provider.as_ref().is_some_and(|key| provider != key.id) {
                continue;
            }
            if provider == "openrouter" && id.ends_with(":batch") {
                continue;
            }
            let levels: Vec<&str> =
                pi_thinking_levels(model).into_iter().map(|level| if level == "off" { "none" } else { level }).collect();
            let thinking = get_string(Some(&state), "thinkingLevel");
            let preferred = thinking.map(|level| if level == "off" { "none" } else { level });
            let default_level = match preferred {
                Some(level) if !level.is_empty() && levels.contains(&level) => Some(level),
                _ => levels.first().copied(),
            };
            let prefix = if key_provider.is_some() { String::new() } else { format!("{provider}/") };
            let mut entry = Map::new();
            entry.insert("model".into(), json!(encoded_model_id(&prefix, id)));
            entry.insert("displayName".into(), json!(get_string(Some(model), "name").unwrap_or(id)));
            if let Some(level) = default_level {
                entry.insert("defaultReasoningEffort".into(), json!(level));
            }
            entry.insert(
                "supportedReasoningEfforts".into(),
                Value::Array(levels.iter().map(|level| json!({ "reasoningEffort": level })).collect()),
            );
            entry.insert("reasoningEffortConfigurable".into(), json!(!levels.is_empty()));
            models.push(Value::Object(entry));
        }
        Ok(models)
    }

    /// `#refreshCatalog()`: `pi update --models`, at most `catalog_refresh` long; a failure is only logged.
    async fn refresh_catalog(&self) {
        let mut extra: Vec<(String, String)> = Vec::new();
        if let Some(key) = &self.options().key_provider {
            let variable = catalog_key_variable(&key.id);
            let value = (key.api_key)();
            let (Some(variable), Some(value)) = (variable, value.filter(|value| !value.is_empty())) else { return };
            extra.push((variable.to_string(), value));
        }
        let target = cli_spawn_target(
            &self.options().executable,
            &["update".to_string(), "--models".to_string()],
            self.options().platform,
            self.comspec().as_deref(),
        );
        let mut environment = self.base_environment();
        for (key, value) in self.options().extra_env.as_ref().map(|extra| extra()).unwrap_or_default() {
            set_env(&mut environment, &key, &value);
        }
        for (key, value) in &extra {
            set_env(&mut environment, key, value);
        }
        let mut child = tokio::process::Command::new(&target.command);
        #[cfg(windows)]
        {
            if target.windows_verbatim {
                for argument in &target.args {
                    child.raw_arg(argument);
                }
            } else {
                child.args(&target.args);
            }
            child.creation_flags(0x0800_0000);
        }
        #[cfg(not(windows))]
        child.args(&target.args);
        child
            .env_clear()
            .envs(environment.iter().map(|(key, value)| (key, value)))
            .current_dir(self.home())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let Ok(mut child) = child.spawn() else { return };
        if tokio::time::timeout(self.options().timers.catalog_refresh, child.wait()).await.is_err() {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }

    /// `#keyExtension()`.
    async fn key_extension(&self) -> Result<Option<PiExtension>, PiFailure> {
        let directory = self.options().provider_state_directory.clone();
        let Some(key) = &self.options().key_provider else {
            let endpoints = self.options().custom_endpoints.as_ref().map(|source| source()).unwrap_or_default();
            let extension = create_custom_endpoint_extension(&endpoints, directory.as_deref()).await?;
            if let Some(extension) = &extension {
                self.add_secrets(extension.secrets.clone());
            }
            return Ok(extension);
        };
        let Some(value) = (key.api_key)().filter(|value| !value.is_empty()) else { return Ok(None) };
        let extension = create_key_extension(&key.id, &value, directory.as_deref()).await?;
        self.add_secrets(extension.secrets.clone());
        Ok(Some(extension))
    }

    /// `#thread(id, params)`: the open thread, or the thread opened again with its saved params.
    async fn thread(&self, id: &str, params: &Value) -> Result<Arc<PiThread>, PiFailure> {
        if let Some(existing) = self.current(id) {
            return Ok(existing);
        }
        let saved = self.state().released.get(id).cloned();
        let mut merged = Map::new();
        if let Some(Value::Object(saved)) = &saved {
            merged.extend(saved.clone());
        }
        if let Value::Object(own) = params {
            for (key, value) in own {
                merged.insert(key.clone(), value.clone());
            }
        }
        merged.insert("threadId".into(), json!(id));
        let _opening = self.shared.opening.lock().await;
        self.open(Value::Object(merged), true, saved.as_ref().is_some_and(Value::is_object)).await
    }

    /// `#open(params, resume, configured)`.
    async fn open(&self, params: Value, resume: bool, configured: bool) -> Result<Arc<PiThread>, PiFailure> {
        loop {
            let model_key = match self.open_once(&params, resume, configured).await {
                Ok(Some(thread)) => return Ok(thread),
                Ok(None) => self.model_key(&params),
                Err(error) => return Err(error),
            };
            match Box::pin(self.open_once(&params, resume, configured)).await {
                Ok(Some(thread)) => return Ok(thread),
                Ok(None) => continue,
                Err(error) => {
                    if let Some(key) = model_key {
                        extension_models().remove(&key);
                    }
                    return Err(error);
                }
            }
        }
    }

    fn model_key(&self, params: &Value) -> Option<String> {
        let model = truthy_text(get_string(Some(params), "model"))?;
        let (provider, id) = pi_model_selection(self.provider(), model)?;
        Some(format!("{provider}/{id}"))
    }

    /// One try of `#open`: `None` when Pi knows the model only with its extensions (then the next try loads them).
    async fn open_once(&self, params: &Value, resume: bool, configured: bool) -> Result<Option<Arc<PiThread>>, PiFailure> {
        let requested = get_string(Some(params), "threadId").map(str::to_string);
        if resume && let Some(requested) = requested.as_deref().filter(|id| !id.is_empty()) {
            if let Some(live) = self.current(requested) {
                if live.configured || !configured {
                    return Ok(Some(live));
                }
                let replaced = {
                    let _permit = Arc::clone(&live.gate).acquire_owned().await.map_err(|_| PiFailure::Other(texts::PI_STOPPED.into()))?;
                    if live.lock().turn.is_some() {
                        false
                    } else {
                        self.state().threads.remove(requested);
                        self.close(&live).await?;
                        true
                    }
                };
                if !replaced {
                    return Ok(Some(live));
                }
            }
            require_session_file(requested).await?;
        }
        let cwd = required_string(params, "cwd")?;
        let slot = Arc::new(Slot::default());
        let (rpc, signals) = PiRpc::new(self.provider(), self.redactor());
        let mcp = match &self.options().bridge {
            Some(bridge) => {
                let namespaces: Vec<Value> = get_array(Some(params), "dynamicTools").iter().filter(|tool| is_namespace(tool)).cloned().collect();
                let turn_slot = Arc::clone(&slot);
                let active: super::PiActiveTurn = Arc::new(move || turn_slot.get().and_then(|thread| thread.turn_id()));
                let caller_client = self.clone();
                let caller: PiToolCaller = Arc::new(move |call, signal, detach| {
                    let client = caller_client.clone();
                    Box::pin(async move { client.call_tool(call, signal, detach).await.map_err(|failure| failure.message()) })
                });
                let thread_id = requested.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                Some(bridge.create_session(thread_id, namespaces, active, caller).await.map_err(PiFailure::Other)?)
            }
            None => None,
        };
        self.state().starting.push(rpc.clone());
        let model = truthy_text(get_string(Some(params), "model")).map(str::to_string);
        let selection = model.as_deref().and_then(|model| pi_model_selection(self.provider(), model));
        let model_key = selection.as_ref().map(|(provider, id)| format!("{provider}/{id}"));
        let mut extension: Option<PiExtension> = None;
        let mut key_extension: Option<PiExtension> = None;
        let opened = self
            .open_process(
                params,
                resume,
                configured,
                &cwd,
                requested.as_deref(),
                &rpc,
                signals,
                &slot,
                mcp.clone(),
                selection,
                model_key,
                &mut extension,
                &mut key_extension,
            )
            .await;
        self.state().starting.retain(|known| !known.same(&rpc));
        match opened {
            Ok(Some(thread)) => Ok(Some(thread)),
            other => {
                rpc.stop().await;
                if let Some(mcp) = &mcp {
                    mcp.close();
                }
                if let Some(extension) = &extension {
                    let _ = extension.close().await;
                }
                if let Some(extension) = &key_extension {
                    let _ = extension.close().await;
                }
                other
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn open_process(
        &self,
        params: &Value,
        resume: bool,
        configured: bool,
        cwd: &str,
        requested: Option<&str>,
        rpc: &PiRpc,
        signals: RpcSignals,
        slot: &Arc<Slot>,
        mcp: Option<Arc<dyn PiMcpSession>>,
        selection: Option<(String, String)>,
        model_key: Option<String>,
        extension_out: &mut Option<PiExtension>,
        key_extension_out: &mut Option<PiExtension>,
    ) -> Result<Option<Arc<PiThread>>, PiFailure> {
        let options = self.options();
        let handoff = match &options.mcp_servers {
            Some(source) => source(params.clone()).await.map_err(PiFailure::Other)?,
            None => super::PiMcpHandoff { servers: Vec::new(), dropped: json!([]) },
        };
        if let Some(report) = &options.report_mcp_drops {
            report(self.provider(), &handoff.dropped);
        }
        let relay = match (&options.confine, options.profile_generation, &options.stdio_relay) {
            (Some(_), false, Some(relay)) => {
                Some(RelayOptions { relay: relay.as_ref(), environment: self.environment(), cwd: cwd.to_string() })
            }
            _ => None,
        };
        let local = mcp.as_ref().map(|session| session.servers()).unwrap_or_default();
        let extension = create_mcp_extension(&handoff.servers, &local, options.provider_state_directory.as_deref(), relay).await?;
        self.add_secrets(extension.secrets.clone());
        let extension_path = extension.path.clone();
        let mut environment = extension.environment.clone();
        *extension_out = Some(extension);
        let key_extension = self.key_extension().await?;
        let key_path = key_extension.as_ref().map(|extension| extension.path.clone());
        for (key, value) in key_extension.as_ref().map(|extension| extension.environment.clone()).unwrap_or_default() {
            set_env(&mut environment, &key, &value);
        }
        *key_extension_out = key_extension;
        let server_keys = pi_mcp_server_keys(&handoff.servers);
        self.pump_thread(rpc, signals, slot, server_keys);
        let requested_resume = if resume { requested.filter(|id| !id.is_empty()) } else { None };
        let starts_on_session = match requested_resume {
            Some(id) => pi_session_opens_at_start(id).await,
            None => false,
        };
        let switches_session = requested_resume.is_some() && !starts_on_session;
        let mut args: Vec<String> = Vec::new();
        if starts_on_session && let Some(id) = requested_resume {
            args.extend(["--session".to_string(), id.to_string()]);
        }
        if let Some(path) = &key_path {
            args.extend(["--extension".to_string(), path.to_string_lossy().into_owned()]);
        }
        let with_extensions = model_key.as_ref().is_some_and(|key| extension_models().contains(key));
        if options.profile_generation {
            args.push("--no-tools".into());
            if !with_extensions {
                args.push("--no-extensions".into());
            }
            args.push("--no-mcp".into());
        } else {
            args.extend(["--extension".to_string(), extension_path.to_string_lossy().into_owned()]);
        }
        if !options.profile_generation && options.platform == Platform::Windows {
            let shell = super::windows_shell::pi_windows_shell_arguments(cwd, &self.environment(), Path::new(&self.home())).await;
            args.extend(shell);
        }
        if let Some(instructions) = truthy_text(get_string(Some(params), "developerInstructions")) {
            let folder = extension_path.parent().map(Path::to_path_buf).unwrap_or_default();
            let path = folder.join("instructions.md");
            write_private(&path, instructions).await?;
            args.extend(["--append-system-prompt".to_string(), path.to_string_lossy().into_owned()]);
        }
        if !self.running() {
            return Err(PiFailure::Other(texts::PI_STOPPED.into()));
        }
        self.spawn(rpc, cwd, &args, &environment)?;
        if switches_session && let Some(id) = requested_resume {
            let loaded = rpc.request(command_with("switch_session", json!({ "sessionPath": id })), Wait::For(options.timers.start)).await?;
            if loaded.get("cancelled") == Some(&Value::Bool(true)) {
                return Err(PiFailure::Other(texts::PI_RESUME_CANCELLED.into()));
            }
        }
        let wait = if switches_session { Wait::Default } else { Wait::For(options.timers.start) };
        let state = Value::Object(rpc.request(command("get_state"), wait).await?);
        let id = match truthy_text(get_string(Some(&state), "sessionFile")) {
            Some(id) if !resume || requested == Some(id) => id.to_string(),
            _ => return Err(PiFailure::Other(texts::PI_SESSION_IDENTITY.into())),
        };
        if options.profile_generation
            && let (Some((provider, model_id)), Some(key)) = (&selection, &model_key)
            && !with_extensions
        {
            let listed = Value::Object(rpc.request(command("get_available_models"), Wait::Default).await?);
            let known = get_array(Some(&listed), "models").iter().any(|item| {
                get_string(Some(item), "provider") == Some(provider.as_str()) && get_string(Some(item), "id") == Some(model_id.as_str())
            });
            if !known {
                extension_models().insert(key.clone());
                return Ok(None);
            }
        }
        if let Some(mcp) = &mcp {
            mcp.set_thread_id(&id);
        }
        let thread = Arc::new(PiThread {
            id: id.clone(),
            cwd: cwd.to_string(),
            params: params.clone(),
            rpc: rpc.clone(),
            mcp,
            extension: extension_out.take().expect("extension"),
            key_extension: key_extension_out.take(),
            deferred_mcp: !options.profile_generation && !handoff.servers.is_empty(),
            configured,
            gate: Arc::new(Semaphore::new(1)),
            state: Mutex::new(ThreadState::default()),
        });
        *lock(&slot.thread) = Some(Arc::clone(&thread));
        if let Err(error) = self.configure(&thread, params).await {
            *extension_out = None;
            let _ = thread.extension.close().await;
            if let Some(key) = &thread.key_extension {
                let _ = key.close().await;
            }
            return Err(error);
        }
        {
            let mut state = self.state();
            state.threads.set(&id, Arc::clone(&thread));
            state.released.remove(&id);
        }
        self.arm_idle(&thread);
        Ok(Some(thread))
    }

    /// The `diagnostic`, `record` and `exit` listeners of a thread's process.
    fn pump_thread(&self, rpc: &PiRpc, mut signals: RpcSignals, slot: &Arc<Slot>, keys: HashMap<String, String>) {
        let client = self.clone();
        let rpc = rpc.clone();
        let slot = Arc::clone(slot);
        tokio::spawn(async move {
            while let Some(signal) = signals.recv().await {
                let thread = slot.get();
                match signal {
                    RpcSignal::Diagnostic(text) => {
                        let during = thread.as_ref().is_some_and(|thread| thread.closed());
                        client.diagnostic(text, Some(during));
                    }
                    RpcSignal::Record(record) => {
                        if record.get("type").and_then(Value::as_str) == Some("extension_ui_request")
                            && record.get("method").and_then(Value::as_str) == Some("notify")
                        {
                            let message = record.get("message").and_then(Value::as_str).unwrap_or_default();
                            client.report_mcp_start_failures(&keys, message);
                        }
                        match thread {
                            Some(thread) if !thread.closed() => client.record(&thread, record),
                            _ => cancel_question(&rpc, &record),
                        }
                    }
                    RpcSignal::Exit(error) => client.process_exited(thread, error),
                }
            }
        });
    }

    /// The `exit` listener of `#open`.
    fn process_exited(&self, thread: Option<Arc<PiThread>>, error: PiFailure) {
        if let Some(thread) = &thread {
            if thread.closed() {
                return;
            }
            if self.is_current(thread) {
                let client = self.clone();
                let thread = Arc::clone(thread);
                self.background(async move { client.thread_exited(thread, error).await });
                return;
            }
            if thread.lock().turn.is_some() {
                let client = self.clone();
                let target = Arc::clone(thread);
                let message = error.message();
                self.background(async move {
                    client.finish(target, "failed", Some(message), Some("provider_exited".into()), false).await;
                    Ok(())
                });
            }
        }
        self.emit(PiEvent::Exit { message: error.message() });
    }

    /// `#threadExited(thread, error)`: only that thread ends.
    async fn thread_exited(&self, thread: Arc<PiThread>, error: PiFailure) -> Result<(), PiFailure> {
        if !self.is_current(&thread) {
            return Ok(());
        }
        {
            let mut state = self.state();
            if thread.configured {
                state.released.set(&thread.id, thread.params.clone());
            }
            state.threads.remove(&thread.id);
        }
        if thread.lock().turn.is_some() {
            match &error {
                PiFailure::Closed(_) => self.end_after_exit(Arc::clone(&thread)).await,
                _ => self.finish(Arc::clone(&thread), "failed", Some(error.message()), Some("provider_exited".into()), false).await,
            }
        }
        self.close(&thread).await
    }

    /// `#endAfterExit(thread)`.
    async fn end_after_exit(&self, thread: Arc<PiThread>) {
        let stopped = thread.lock().turn.as_ref().is_some_and(|turn| turn.stopped);
        if stopped {
            self.finish(thread, "interrupted", None, None, false).await;
        } else {
            self.finish(thread, "failed", Some(texts::PI_THREAD_STOPPED.into()), Some("provider_exited".into()), false).await;
        }
    }

    /// `#reportMcpStartFailures(keys, message)`.
    fn report_mcp_start_failures(&self, keys: &HashMap<String, String>, message: &str) {
        for mut failure in pi_mcp_start_failures(message, keys) {
            let error = failure.get("error").and_then(Value::as_str).unwrap_or_default().to_string();
            failure["error"] = json!(self.redact(&error));
            self.emit(PiEvent::Notification { method: "mcpServer/startupStatus/updated".into(), params: failure });
        }
    }

    /// `#configure(thread, params)`: the model and the thinking level of the params.
    async fn configure(&self, thread: &Arc<PiThread>, params: &Value) -> Result<(), PiFailure> {
        if let Some(model) = truthy_text(get_string(Some(params), "model")) {
            let Some((provider, model_id)) = pi_model_selection(self.provider(), model) else {
                return Err(PiFailure::Other(texts::PI_MODEL_INVALID.into()));
            };
            thread.rpc.request(command_with("set_model", json!({ "provider": provider, "modelId": model_id })), Wait::Default).await?;
        }
        let effort = get_string(Some(params), "effort").or_else(|| get_string(Some(params), "reasoningEffort"));
        if let Some(effort) = truthy_text(effort) {
            let level = if effort == "none" { "off" } else { effort };
            thread.rpc.request(command_with("set_thinking_level", json!({ "level": level })), Wait::Default).await?;
        }
        Ok(())
    }

    /// `#modelReadsImages(thread)`.
    async fn model_reads_images(&self, thread: &Arc<PiThread>) -> Result<bool, PiFailure> {
        let state = Value::Object(thread.rpc.request(command("get_state"), Wait::Default).await?);
        let input = get_array(get_record(Some(&state), "model"), "input");
        Ok(input.is_empty() || input.contains(&json!("image")))
    }

    fn turn_active_error(&self, unprompted: bool) -> PiFailure {
        if unprompted {
            PiFailure::TurnActive(format!("{} is in a turn that it started itself.", texts::provider_name(self.provider())))
        } else {
            PiFailure::Other(texts::PI_SESSION_BUSY.into())
        }
    }

    fn busy(&self, thread: &PiThread) -> Option<PiFailure> {
        thread.lock().turn.as_ref().map(|turn| self.turn_active_error(turn.unprompted))
    }

    /// `#openTurn(thread, id, unprompted)`.
    fn open_turn(&self, state: &mut ThreadState, id: String, unprompted: bool) -> u64 {
        let seq = self.shared.turns.fetch_add(1, Ordering::SeqCst) + 1;
        state.turn = Some(PiTurn {
            seq,
            id,
            started_at: now_seconds(),
            message_index: 0,
            items: Ordered::default(),
            stopped: false,
            failure: None,
            failure_cause: None,
            finishing: false,
            last_activity: Instant::now(),
            open_tools: HashSet::new(),
            waiting_on_user: 0,
            compacting: false,
            stalled: None,
            unprompted,
        });
        if let Some(idle) = state.idle_release.take() {
            idle.cancel();
        }
        seq
    }

    /// `#addUserMessage(turn, message)`.
    fn add_user_message(&self, thread: &PiThread, seq: u64, message: &str) {
        let text = redact_mcp_secret_values(&codebot_runtime::redaction::redact_secrets(message), &self.secret_values());
        let mut state = thread.lock();
        let Some(turn) = state.turn.as_mut().filter(|turn| turn.seq == seq) else { return };
        let id = format!("{}:user:{}", turn.id, uuid::Uuid::new_v4());
        turn.items.set(&id, json!({ "id": id, "type": "userMessage", "content": [{ "type": "text", "text": text }] }));
    }

    /// `#prompt(thread, params)`.
    async fn prompt(&self, thread: &Arc<PiThread>, params: &Value) -> Result<Value, PiFailure> {
        if let Some(busy) = self.busy(thread) {
            return Err(busy);
        }
        self.configure(thread, params).await?;
        let prompt = pi_prompt(params).await?;
        if self.options().profile_generation && !prompt.images.is_empty() && !self.model_reads_images(thread).await? {
            return Err(PiFailure::Other(texts::MODEL_IMAGE_UNSUPPORTED.into()));
        }
        if let Some(busy) = self.busy(thread) {
            return Err(busy);
        }
        let context = self.state().turn_context.take(&thread.id, prompt.message.starts_with('/'), &process_redactor());
        let message = if context.is_empty() {
            prompt.message.clone()
        } else {
            let mut parts = context;
            parts.push(prompt.message.clone());
            parts.join("\n\n")
        };
        let turn_id = get_string(Some(params), "clientTurnId")
            .or_else(|| get_string(Some(params), "clientUserMessageId"))
            .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_string);
        let seq = self.open_turn(&mut thread.lock(), turn_id.clone(), false);
        self.add_user_message(thread, seq, &prompt.message);
        self.notify_with("turn/started", &thread.id, Some(&turn_id), json!({ "turn": turn_value(&turn_id, "inProgress") }));
        let answered = Arc::new(AtomicBool::new(false));
        let request = thread.rpc.begin(prompt.command("prompt", &message), Wait::Forever);
        {
            let client = self.clone();
            let target = Arc::clone(thread);
            let answered = Arc::clone(&answered);
            self.fork(async move {
                let result = request.await;
                answered.store(true, Ordering::SeqCst);
                match result {
                    Ok(response) => {
                        if response.get("disposition").and_then(Value::as_str) == Some("handled") && target.has_turn(seq) {
                            client.finish(target, "completed", None, None, true).await;
                        }
                    }
                    Err(failure) => client.prompt_failed(target, seq, failure).await,
                }
            });
        }
        {
            let client = self.clone();
            let target = Arc::clone(thread);
            let answered = Arc::clone(&answered);
            let wait = self.options().request_timeout.unwrap_or(PI_REQUEST_TIMEOUT);
            let own = self.options().request_timeout;
            self.fork(async move {
                tokio::time::sleep(wait).await;
                if answered.load(Ordering::SeqCst) || !target.has_turn(seq) {
                    return;
                }
                match target.rpc.request(command("get_state"), Wait::or_default(own)).await {
                    Ok(state) => {
                        let waiting = target.lock().turn.as_ref().filter(|turn| turn.seq == seq).map_or(0, |turn| turn.waiting_on_user);
                        let busy = state.get("isStreaming") == Some(&Value::Bool(true))
                            || state.get("isCompacting") == Some(&Value::Bool(true));
                        if !(answered.load(Ordering::SeqCst) || waiting > 0 || busy) {
                            let timeout = PiFailure::Timeout { provider_name: "Pi".into(), method: "prompt".into() };
                            client.prompt_failed(target, seq, timeout).await;
                        }
                    }
                    Err(failure) => {
                        if !answered.load(Ordering::SeqCst) {
                            client.prompt_failed(target, seq, failure).await;
                        }
                    }
                }
            });
        }
        {
            let client = self.clone();
            let target = Arc::clone(thread);
            self.fork(async move { client.watch_stall(target, seq).await });
        }
        Ok(json!({ "turn": turn_value(&turn_id, "inProgress"), "turnId": turn_id }))
    }

    /// The `fail` of `#prompt`.
    async fn prompt_failed(&self, thread: Arc<PiThread>, seq: u64, failure: PiFailure) {
        if !thread.has_turn(seq) {
            return;
        }
        if matches!(failure, PiFailure::Closed(_)) {
            self.end_after_exit(thread).await;
            return;
        }
        let text = self.redact(&failure.js_string());
        let cause = classify_failure(&failure.message()).to_string();
        self.finish(thread, "failed", Some(text), Some(cause), false).await;
    }

    /// `#openSelfStartedTurn(thread)`: Pi started a turn without a prompt (a queued message, an extension).
    fn open_self_started_turn(&self, _thread: &Arc<PiThread>, state: &mut ThreadState) -> (u64, String) {
        let id = uuid::Uuid::new_v4().to_string();
        let seq = self.open_turn(state, id.clone(), true);
        (seq, id)
    }

    /// `#watchStall(thread, turn)`.
    async fn watch_stall(&self, thread: Arc<PiThread>, seq: u64) {
        let stall = self.options().timers.turn_stall;
        loop {
            let (silent, quiet, turn_id) = {
                let state = thread.lock();
                let Some(turn) = state.turn.as_ref().filter(|turn| turn.seq == seq && !turn.finishing && !turn.stopped) else {
                    return;
                };
                let quiet = turn.open_tools.is_empty() && turn.waiting_on_user == 0 && !turn.compacting;
                (turn.last_activity.elapsed(), quiet, turn.id.clone())
            };
            if silent < stall || !quiet {
                tokio::time::sleep(if silent < stall { stall - silent } else { stall }).await;
                continue;
            }
            self.diagnostic(format!("Pi sent nothing for {} ms; ending turn {turn_id}.", silent.as_millis()), None);
            let failure = texts::with(texts::TURN_STALLED, &[("provider", texts::provider_name(self.provider()))]);
            if let Some(turn) = thread.lock().turn.as_mut().filter(|turn| turn.seq == seq) {
                turn.stalled = Some(failure.clone());
            }
            let _ = thread.rpc.request(command("clear_queue"), Wait::Default).await;
            let _ = thread.rpc.request(command("abort"), Wait::Default).await;
            self.finish(Arc::clone(&thread), "failed", Some(failure), Some("stalled".into()), false).await;
        }
    }

    /// `#steer(thread, params)`.
    async fn steer(&self, thread: &Arc<PiThread>, params: &Value) -> Result<Value, PiFailure> {
        let expected = get_string(Some(params), "expectedTurnId");
        let (seq, turn_id) = {
            let state = thread.lock();
            match state.turn.as_ref() {
                Some(turn) if Some(turn.id.as_str()) == expected && !turn.stopped && !turn.finishing => (turn.seq, turn.id.clone()),
                _ => return Err(PiFailure::Other(texts::STEER_TURN_CHANGED.into())),
            }
        };
        let prompt = pi_prompt(params).await?;
        let steered = thread.rpc.request(prompt.command("steer", &prompt.message), Wait::or_default(self.options().request_timeout)).await;
        if let Err(failure) = steered {
            if matches!(failure, PiFailure::Timeout { .. }) {
                self.drop_steer(thread, seq, &prompt.message).await;
            }
            return Err(failure);
        }
        let changed = {
            let state = thread.lock();
            !state.turn.as_ref().is_some_and(|turn| turn.seq == seq && !turn.finishing && !turn.stopped)
        };
        if changed {
            let _ = thread.rpc.request(command("clear_queue"), Wait::Default).await;
            return Err(PiFailure::Other(texts::STEER_TURN_CHANGED.into()));
        }
        self.add_user_message(thread, seq, &without_turn_context(&prompt.message));
        Ok(json!({ "turn": turn_value(&turn_id, "inProgress"), "turnId": turn_id }))
    }

    /// `#dropSteer(thread, turn, message)`: takes back a steer that timed out, and steers the others again.
    async fn drop_steer(&self, thread: &Arc<PiThread>, seq: u64, message: &str) {
        let Ok(cleared) = thread.rpc.request(command("clear_queue"), Wait::Default).await else { return };
        let cleared = Value::Object(cleared);
        let mut steering: Vec<String> =
            get_array(Some(&cleared), "steering").iter().filter_map(Value::as_str).map(str::to_string).collect();
        if let Some(index) = steering.iter().position(|text| text == message) {
            steering.remove(index);
        }
        for text in steering {
            let live = thread.lock().turn.as_ref().is_some_and(|turn| turn.seq == seq && !turn.stopped && !turn.finishing);
            if !live {
                return;
            }
            if let Err(failure) = thread.rpc.request(command_with("steer", json!({ "message": text })), Wait::Default).await {
                self.diagnostic(self.redact(&failure.js_string()), None);
            }
        }
    }

    /// `#observeCacheWrite(threadId, usage)`.
    fn observe_cache_write(&self, thread_id: &str, usage: Option<&Value>) {
        let number = |key: &str| usage.and_then(|usage| usage.get(key)).and_then(Value::as_f64).unwrap_or(0.0);
        let written = number("cacheWrite");
        let for_hour = number("cacheWrite1h");
        if written <= 0.0 {
            return;
        }
        let mut state = self.state();
        if for_hour >= written {
            state.cache_ttls.insert(thread_id.to_string(), PI_LONG_CACHE_TTL_MS);
        } else {
            state.cache_ttls.remove(thread_id);
        }
    }

    /// `#notifyContextUsage(thread, stats)`.
    fn notify_context_usage(&self, thread: &PiThread, stats: &Map<String, Value>) {
        let Some(((_, tokens), (_, window))) = context_usage(stats) else { return };
        self.notify_thread(
            "thread/tokenUsage/updated",
            thread,
            json!({ "tokenUsage": { "last": { "totalTokens": tokens }, "modelContextWindow": window, "estimated": true } }),
        );
    }

    /// `#record(thread, record)`.
    fn record(&self, thread: &Arc<PiThread>, record: Map<String, Value>) {
        let kind = record.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
        if kind == "extension_ui_request" {
            let client = self.clone();
            let target = Arc::clone(thread);
            self.background(async move { client.ui(target, record).await });
            return;
        }
        let mut state = thread.lock();
        if let Some(held) = state.held_records.as_mut() {
            held.push(record);
            return;
        }
        if kind == "compaction_end" {
            self.state().turn_context.resend(&thread.id);
        }
        if kind == "agent_start" && !self.options().profile_generation && self.is_current(thread) {
            if state.turn.as_ref().is_some_and(|turn| turn.finishing) {
                state.held_records = Some(vec![record]);
                return;
            }
            if state.turn.is_none() {
                let (seq, id) = self.open_self_started_turn(thread, &mut state);
                drop(state);
                self.notify_with(
                    "turn/started",
                    &thread.id,
                    Some(&id),
                    json!({ "turn": turn_value(&id, "inProgress"), "unprompted": true }),
                );
                let client = self.clone();
                let target = Arc::clone(thread);
                self.background(async move {
                    client.watch_stall(target, seq).await;
                    Ok(())
                });
                state = thread.lock();
            }
        }
        let Some(turn) = state.turn.as_mut() else { return };
        if turn.finishing {
            return;
        }
        turn.last_activity = Instant::now();
        let turn_id = turn.id.clone();
        let record_value = Value::Object(record);
        match kind.as_str() {
            "agent_settled" => {
                let failure = turn.stalled.clone().or_else(|| turn.failure.clone());
                let failed = turn.stalled.is_some() || (!turn.stopped && failure.as_deref().is_some_and(|text| !text.is_empty()));
                let status = if failed {
                    "failed"
                } else if turn.stopped {
                    "interrupted"
                } else {
                    "completed"
                };
                let cause = if turn.stalled.is_some() { Some("stalled".to_string()) } else { turn.failure_cause.clone() };
                state.held_records.get_or_insert_with(Vec::new);
                drop(state);
                let client = self.clone();
                let target = Arc::clone(thread);
                self.background(async move {
                    client.finish(target, status, failure, cause, false).await;
                    Ok(())
                });
            }
            "compaction_start" | "compaction_end" => {
                turn.compacting = kind == "compaction_start";
            }
            "message_update" => {
                let update = get_record(Some(&record_value), "assistantMessageEvent");
                let delta_kind = get_string(update, "type");
                let text = match delta_kind {
                    Some("text_delta") => true,
                    Some("thinking_delta") => false,
                    _ => return,
                };
                let delta = get_string(update, "delta").unwrap_or_default().to_string();
                let index = match update.and_then(|update| update.get("contentIndex")) {
                    Some(Value::Number(number)) => super::redaction::number_text(number),
                    _ => "0".to_string(),
                };
                let id = format!("{turn_id}:message:{}:{}:{index}", turn.message_index, if text { "text" } else { "thinking" });
                let known = turn.items.has(&id);
                let mut item = turn
                    .items
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| json!({ "id": id, "type": if text { "agentMessage" } else { "reasoning" }, "text": "" }));
                let started = (!known).then(|| item.clone());
                let before = item.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
                item["text"] = Value::String(format!("{before}{delta}"));
                turn.items.set(&id, item);
                drop(state);
                if let Some(item) = started {
                    self.notify_with("item/started", &thread.id, Some(&turn_id), json!({ "item": item }));
                }
                let method = if text { "item/agentMessage/delta" } else { "item/reasoning/summaryTextDelta" };
                self.notify_with(method, &thread.id, Some(&turn_id), json!({ "itemId": id, "delta": delta, "summaryIndex": 0 }));
            }
            "message_end" => {
                let Some(message) = get_record(Some(&record_value), "message") else { return };
                if get_string(Some(message), "role") != Some("assistant") {
                    return;
                }
                self.observe_cache_write(&thread.id, get_record(Some(message), "usage"));
                let id = format!("{turn_id}:message:{}", turn.message_index);
                turn.message_index += 1;
                let prefix = format!("{id}:");
                turn.items.entries.retain(|(key, _)| !key.starts_with(&prefix));
                let items = pi_message_items(message, &id);
                for item in &items {
                    if let Some(item_id) = truthy_text(item.get("id").and_then(Value::as_str)) {
                        turn.items.set(item_id, item.clone());
                    }
                }
                let stop = get_string(Some(message), "stopReason").map(str::to_string);
                let error_message = get_string(Some(message), "errorMessage").map(str::to_string);
                if stop.as_deref() == Some("aborted") {
                    turn.stopped = true;
                }
                drop(state);
                for item in items {
                    self.notify_with("item/completed", &thread.id, Some(&turn_id), json!({ "item": item }));
                }
                let (failure, cause) = if stop.as_deref() == Some("error") {
                    (Some(self.failure_text(error_message.as_deref())), Some(pi_failure_cause(error_message.as_deref()).to_string()))
                } else {
                    (None, None)
                };
                if let Some(turn) = thread.lock().turn.as_mut().filter(|turn| turn.id == turn_id) {
                    turn.failure = failure;
                    turn.failure_cause = cause;
                }
            }
            "tool_execution_start" | "tool_execution_end" => {
                let Some(id) = truthy_text(get_string(Some(&record_value), "toolCallId")).map(str::to_string) else { return };
                let done = kind == "tool_execution_end";
                if done {
                    turn.open_tools.remove(&id);
                } else {
                    turn.open_tools.insert(id.clone());
                }
                let tool = get_string(Some(&record_value), "toolName").map(str::to_string);
                let existing = turn.items.get(&id).cloned();
                let args = record_value
                    .get("args")
                    .filter(|args| !args.is_null())
                    .cloned()
                    .or_else(|| existing.as_ref().and_then(|item| item.get("arguments")).cloned());
                let mut item = existing.and_then(|item| item.as_object().cloned()).unwrap_or_default();
                item.insert("id".into(), json!(id));
                item.insert("type".into(), json!("dynamicToolCall"));
                item.insert("tool".into(), tool.as_ref().map_or(Value::Null, |tool| json!(tool)));
                match &args {
                    Some(args) => {
                        item.insert("arguments".into(), args.clone());
                    }
                    None => {
                        item.shift_remove("arguments");
                    }
                }
                if let Some(command) = pi_shell_command(tool.as_deref(), args.as_ref()) {
                    item.insert("command".into(), json!(command));
                }
                let failed = record_value.get("isError") == Some(&Value::Bool(true));
                item.insert("status".into(), json!(if done { if failed { "failed" } else { "completed" } } else { "inProgress" }));
                if done {
                    let content = get_record(Some(&record_value), "result").and_then(|result| result.get("content"));
                    item.insert("contentItems".into(), json!([{ "type": "inputText", "text": pi_text(content) }]));
                }
                let item = Value::Object(item);
                turn.items.set(&id, item.clone());
                drop(state);
                let mut params = Map::new();
                let paths = pi_tool_file_paths(
                    item.get("tool"),
                    item.get("arguments"),
                    &thread.cwd,
                    &self.home(),
                    self.options().platform == Platform::Windows,
                );
                params.insert("item".into(), item);
                if let Some(paths) = paths {
                    params.insert("filePaths".into(), json!(paths));
                }
                self.notify_with(if done { "item/completed" } else { "item/started" }, &thread.id, Some(&turn_id), Value::Object(params));
            }
            _ => {}
        }
    }

    /// `#finish(thread, status, failure, causeCode, handledCommand)`.
    async fn finish(&self, thread: Arc<PiThread>, status: &str, failure: Option<String>, cause: Option<String>, handled: bool) {
        let (seq, turn_id, started_at) = {
            let mut state = thread.lock();
            let Some(turn) = state.turn.as_mut() else { return };
            if turn.finishing {
                return;
            }
            turn.finishing = true;
            (turn.seq, turn.id.clone(), turn.started_at)
        };
        let mut status = status.to_string();
        if status == "failed" {
            self.state().turn_context.resend(&thread.id);
        }
        if let Some(failure) = failure.as_deref().filter(|failure| !failure.is_empty()) {
            let mut params = Map::new();
            params.insert("error".into(), json!({ "message": self.redact(failure) }));
            params.insert("willRetry".into(), json!(false));
            if let Some(cause) = cause.as_deref().filter(|cause| !cause.is_empty()) {
                params.insert("causeCode".into(), json!(cause));
            }
            self.notify_thread("error", &thread, Value::Object(params));
        }
        if let Ok(stats) = thread.rpc.request(command("get_session_stats"), Wait::For(STATS_TIMEOUT)).await {
            self.notify_context_usage(&thread, &stats);
            let tokens = stats.get("tokens").filter(|tokens| tokens.is_object());
            let field = |key: &str| tokens.and_then(|tokens| tokens.get(key)).filter(|value| value.is_number()).cloned();
            if let (Some(input), Some(output), Some(read), Some(write)) =
                (field("input"), field("output"), field("cacheRead"), field("cacheWrite"))
            {
                let sum = input.as_f64().unwrap_or(0.0) + read.as_f64().unwrap_or(0.0) + write.as_f64().unwrap_or(0.0);
                let mut params = Map::new();
                params.insert(
                    "usage".into(),
                    json!({ "inputTokens": js_number(sum), "outputTokens": output, "cachedReadTokens": read, "cachedWriteTokens": write }),
                );
                if let Some((_, cost)) = finite_at_least(stats.get("cost"), 0.0, false) {
                    params.insert("cost".into(), cost);
                }
                self.notify_thread("codebot/usage", &thread, Value::Object(params));
            }
        }
        let keeps_history = thread.params.get("persistSession") != Some(&Value::Bool(false)) || !thread.params.is_object();
        if keeps_history && let Some(history) = &self.options().history {
            let items: Vec<Value> = {
                let state = thread.lock();
                state.turn.as_ref().filter(|turn| turn.seq == seq).map_or_else(Vec::new, |turn| {
                    turn.items.entries.iter().map(|(_, item)| item.clone()).collect()
                })
            };
            let fragment = json!({
                "turnId": turn_id,
                "startedAt": js_number(started_at),
                "status": status,
                "items": self.safe_items(&items),
                "complete": true,
            });
            if let Some(append) = history.append(thread.id.clone(), fragment)
                && append.await.is_err()
            {
                status = "failed".into();
            }
        }
        let held = {
            let mut state = thread.lock();
            if state.turn.as_ref().is_some_and(|turn| turn.seq == seq) {
                state.turn = None;
            }
            state.held_records.take()
        };
        let mut turn = Map::new();
        turn.insert("id".into(), json!(turn_id));
        turn.insert("status".into(), json!(status));
        if handled {
            turn.insert("handledCommand".into(), json!(true));
        }
        self.notify_thread("turn/completed", &thread, json!({ "turn": turn }));
        for record in held.unwrap_or_default() {
            self.record(&thread, record);
        }
        if thread.lock().turn.is_none() {
            let client = self.clone();
            let target = Arc::clone(&thread);
            self.background(async move { client.mark_idle(target).await });
        }
    }

    /// `#ui(thread, record)`: Pi's question as `item/tool/requestUserInput`.
    async fn ui(&self, thread: Arc<PiThread>, record: Map<String, Value>) -> Result<(), PiFailure> {
        let record = Value::Object(record);
        let (Some(id), Some(method)) = (truthy_text(get_string(Some(&record), "id")), truthy_text(get_string(Some(&record), "method"))) else {
            return Ok(());
        };
        if !UI_METHODS.contains(&method) {
            return Ok(());
        }
        if self.options().profile_generation {
            let mut answer = command("extension_ui_response");
            answer.insert("id".into(), json!(id));
            answer.insert("cancelled".into(), json!(true));
            let _ = thread.rpc.send(&answer);
            return Ok(());
        }
        let options: Vec<String> = if method == "confirm" {
            vec![texts::CONFIRM_CONTINUE.into(), texts::CONFIRM_CANCEL.into()]
        } else {
            get_array(Some(&record), "options").iter().filter_map(Value::as_str).map(str::to_string).collect()
        };
        let question = get_string(Some(&record), "message").or_else(|| get_string(Some(&record), "title")).unwrap_or("Pi").to_string();
        let seq = {
            let mut state = thread.lock();
            state.turn.as_mut().map(|turn| {
                turn.waiting_on_user += 1;
                turn.seq
            })
        };
        let turn_id = thread.turn_id().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let choices = if options.is_empty() {
            Value::Null
        } else {
            Value::Array(options.iter().map(|label| json!({ "label": label, "description": label })).collect())
        };
        let params = json!({
            "threadId": thread.id,
            "turnId": turn_id,
            "questions": [{
                "id": id,
                "header": "Pi",
                "question": self.redact(&question),
                "isSecret": secret_elicitation_field(&question, None),
                "options": choices,
            }],
        });
        let result = self.call_server("item/tool/requestUserInput", params, None, None).await.unwrap_or(Value::Null);
        if let Some(seq) = seq
            && let Some(turn) = thread.lock().turn.as_mut().filter(|turn| turn.seq == seq)
        {
            turn.waiting_on_user = turn.waiting_on_user.saturating_sub(1);
            turn.last_activity = Instant::now();
        }
        let answers = get_record(Some(&result), "answers");
        let answer = get_array(get_record(answers, id), "answers").iter().find_map(Value::as_str).map(str::to_string);
        let mut response = command("extension_ui_response");
        response.insert("id".into(), json!(id));
        match answer {
            None => {
                response.insert("cancelled".into(), json!(true));
            }
            Some(answer) if method == "confirm" => {
                response.insert("confirmed".into(), json!(answer == texts::CONFIRM_CONTINUE));
            }
            Some(answer) => {
                response.insert("value".into(), json!(answer));
            }
        }
        thread.rpc.send(&response)
    }

    /// `#callTool(params, signal, detachAfterMs)`.
    async fn call_tool(&self, call: Value, signal: PiSignal, detach_after_ms: Option<u64>) -> Result<Value, PiFailure> {
        let result = self.call_server("item/tool/call", call, Some(signal), detach_after_ms).await?;
        if !is_tool_result(&result) {
            return Err(PiFailure::Other(texts::PI_TOOL_INVALID.into()));
        }
        Ok(result)
    }

    /// `readHistory(request, consume)` with a consumer that keeps every fragment: newest turn first.
    pub async fn read_history(&self, request: &Value) -> Result<Vec<Value>, PiFailure> {
        let provider_only = request.get("providerOnly").is_some_and(super::messages::js_truthy);
        if !provider_only
            && let Some(history) = &self.options().history
            && let Some(complete) = history.complete(request.clone())
            && complete.await.map_err(PiFailure::Other)?
        {
            return history.read(request.clone()).await.map_err(PiFailure::Other);
        }
        let thread_id = get_string(Some(request), "threadId").unwrap_or_default().to_string();
        let cwd = get_string(Some(request), "cwd").map_or_else(|| self.discovery_cwd(), str::to_string);
        let messages = self.read_messages(&thread_id, &cwd).await?;
        let no_items = get_string(Some(request), "items") == Some("none");
        let mut fragments = Vec::new();
        for (index, message) in messages.iter().enumerate().rev() {
            let mut fragment = Map::new();
            fragment.insert("turnId".into(), json!(format!("{thread_id}:history:{index}")));
            fragment.insert("recordsOnly".into(), json!(true));
            fragment.insert("status".into(), json!("completed"));
            if let Some(timestamp) = message.get("timestamp").and_then(Value::as_f64).filter(|_| message.is_object()) {
                fragment.insert("startedAt".into(), js_number(timestamp / 1_000.0));
            }
            let items = if no_items { Vec::new() } else { self.safe_items(&pi_message_items(message, &format!("pi-history:{index}"))) };
            fragment.insert("items".into(), Value::Array(items));
            fragment.insert("complete".into(), json!(true));
            fragments.push(Value::Object(fragment));
        }
        Ok(fragments)
    }

    /// `#readMessages(sessionFile, cwd)`.
    async fn read_messages(&self, session_file: &str, cwd: &str) -> Result<Vec<Value>, PiFailure> {
        let from_thread = |thread: Arc<PiThread>| async move {
            let response = Value::Object(thread.rpc.request(command("get_messages"), Wait::Default).await?);
            Ok::<_, PiFailure>(get_array(Some(&response), "messages").to_vec())
        };
        if let Some(live) = self.current(session_file) {
            return from_thread(live).await;
        }
        let _opening = self.shared.opening.lock().await;
        match self.current(session_file) {
            Some(opened) => from_thread(opened).await,
            None => self.read_on_short_process(session_file, cwd).await,
        }
    }

    /// `#readOnShortProcess(sessionFile, cwd)`.
    async fn read_on_short_process(&self, session_file: &str, cwd: &str) -> Result<Vec<Value>, PiFailure> {
        require_session_file(session_file).await?;
        if !self.running() {
            return Err(PiFailure::Other(texts::PI_STOPPED.into()));
        }
        match &self.options().key_provider {
            Some(key) => {
                if let Some(value) = (key.api_key)().filter(|value| !value.is_empty()) {
                    self.add_secrets([value]);
                }
            }
            None => {
                let endpoints = self.options().custom_endpoints.as_ref().map(|source| source()).unwrap_or_default();
                self.add_secrets(custom_endpoint_secrets(&endpoints));
            }
        }
        let (rpc, signals) = PiRpc::new(self.provider(), self.redactor());
        let stopping = Arc::new(AtomicBool::new(false));
        self.pump_short(&rpc, signals, Some(Arc::clone(&stopping)), false);
        let args = ["--no-tools", "--no-extensions", "--no-mcp"].map(str::to_string);
        self.spawn(&rpc, cwd, &args, &[])?;
        self.state().starting.push(rpc.clone());
        let read = async {
            let loaded = rpc.request(command_with("switch_session", json!({ "sessionPath": session_file })), Wait::Default).await?;
            if loaded.get("cancelled") == Some(&Value::Bool(true)) {
                return Err(PiFailure::Other(texts::PI_RESUME_CANCELLED.into()));
            }
            let response = Value::Object(rpc.request(command("get_messages"), Wait::Default).await?);
            Ok(get_array(Some(&response), "messages").to_vec())
        }
        .await;
        stopping.store(true, Ordering::SeqCst);
        rpc.stop().await;
        self.state().starting.retain(|known| !known.same(&rpc));
        read
    }

    /// `#safeItems(items)`.
    fn safe_items(&self, items: &[Value]) -> Vec<Value> {
        let values = self.secret_values();
        items
            .iter()
            .filter_map(|item| {
                let value = with_own_ids(redact_mcp_record(item, &values), item);
                value.get("type").is_some_and(Value::is_string).then_some(value)
            })
            .collect()
    }
}

/// The answer to a question of Pi that nobody can answer (`extension_ui_response` with `cancelled`).
fn cancel_question(rpc: &PiRpc, record: &Map<String, Value>) {
    if record.get("type").and_then(Value::as_str) != Some("extension_ui_request") {
        return;
    }
    let Some(id) = record.get("id").and_then(Value::as_str) else { return };
    let method = record.get("method").map(super::rpc::js_string).unwrap_or_else(|| "undefined".into());
    if !UI_METHODS.contains(&method.as_str()) {
        return;
    }
    let mut answer = command("extension_ui_response");
    answer.insert("id".into(), json!(id));
    answer.insert("cancelled".into(), json!(true));
    let _ = rpc.send(&answer);
}

/// `JSON.stringify` of an unused import guard: `node_fs_error` is the text of Node's file errors.
#[allow(dead_code)]
fn fs_error_text(error: &std::io::Error, path: &str) -> String {
    node_fs_error(error, "open", path)
}

#[allow(dead_code)]
fn number_text(value: f64) -> String {
    js_number_string(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ids_round_trip() {
        assert_eq!(encoded_model_id("anthropic/", "claude-sonnet-4"), "anthropic/claude-sonnet-4");
        let odd = encoded_model_id("p/", "model with space");
        assert!(odd.starts_with("p/b64:"));
        assert_eq!(provider_model_value(odd.trim_start_matches("p/")), "model with space");
        assert_eq!(pi_model_selection("pi", "openai/gpt-5"), Some(("openai".into(), "gpt-5".into())));
        assert_eq!(pi_model_selection("pi", "gpt-5"), None);
        assert_eq!(pi_model_selection("deepseek", "deepseek-chat"), Some(("deepseek".into(), "deepseek-chat".into())));
    }

    #[test]
    fn thinking_levels_follow_the_map() {
        assert!(pi_thinking_levels(&json!({ "reasoning": false })).is_empty());
        assert_eq!(pi_thinking_levels(&json!({ "reasoning": true })), vec!["off", "minimal", "low", "medium", "high"]);
        assert_eq!(
            pi_thinking_levels(&json!({ "reasoning": true, "thinkingLevelMap": { "off": null, "xhigh": "x" } })),
            vec!["minimal", "low", "medium", "high", "xhigh"]
        );
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn tool_paths_resolve_like_node() {
        let path = |tool: &str, file: &str| pi_tool_file_paths(Some(&json!(tool)), Some(&json!({ "path": file })), "/w/a", "/h", false);
        assert_eq!(path("read", "@src/../x.rs"), Some(vec!["/w/a/x.rs".to_string()]));
        assert_eq!(path("edit", "~/n.txt"), Some(vec!["/h/n.txt".to_string()]));
        assert_eq!(path("write", "~"), Some(vec!["/h".to_string()]));
        assert_eq!(path("bash", "x"), None);
        assert_eq!(path("read", ""), None);
    }

    #[test]
    fn namespaces_and_tool_results_are_checked() {
        assert!(is_namespace(&json!({ "type": "namespace", "name": "codebot", "tools": [{ "type": "function", "name": "a", "inputSchema": {} }] })));
        assert!(!is_namespace(&json!({ "type": "namespace", "name": "codebot", "tools": [{ "type": "function", "name": "a" }] })));
        assert!(is_tool_result(&json!({ "success": true, "contentItems": [{ "type": "inputText", "text": "x" }] })));
        assert!(!is_tool_result(&json!({ "success": true, "contentItems": [{ "type": "inputImage" }] })));
    }
}
