mod closing;
mod stopped_work;
mod codebot_tools;
mod host_wait;
mod idle_release;
pub use idle_release::IdleRelease;
mod lock_gate;
mod mcp_servers;
mod plan;
mod private_files;
mod probe;
mod processes;
mod rewind;
pub use rewind::BACKGROUND_RESULT_METHOD;
use rewind::Opening;
mod command_time;
mod stall;
pub use stall::StallLimits;
mod memory_hold;
pub use memory_hold::{MemoryHoldLimits, system_free_memory_percent};
mod stored_sign_in;
mod subagent_cards;
mod subagent_transcript;
pub mod options;
pub mod query;
pub mod texts;
mod turn;

use crate::cloud_config::{self, CloudFiles, StartFolders, SystemCloud};
use crate::history_scan::{HistoryRequest, ScanOptions, scan_claude_history};
use crate::launch::Launch;
use crate::slash::{ClaudeSessionCommands, HostPlugins};
use crate::spawn_plan::{self, J};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use codebot_runtime::prompts::turn_context::TurnContext;
use codebot_runtime::redaction::process_redactor;
use codebot_runtime::tool_catalog::claude_bridged_tool_name;
use options::{ThreadConfig, env_get, env_set};
use private_files::PrivateFile;
use query::Query;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use texts::source_text;
use tokio::sync::mpsc;

pub const PROVIDER: &str = "claude";
pub const CONTEXT_COMPACTION: &str = "native";
pub const COMPACTS_ON_DEMAND: bool = true;
pub const TURN_CONTEXT: bool = true;
pub const USER_INPUT_NOTE: bool = true;
pub const STRUCTURED_OUTPUT: bool = true;
pub const IMAGE_INPUT: bool = true;
const TAKEN_PROMPT_LIMIT: usize = 1_000;
const MAX_RUNS: u32 = 16;
const SKIPPED_PROMPT_RETRIES: u32 = MAX_RUNS + 1;
const CLAUDE_COMPACT_COMMAND: &str = "/compact";
const CLAUDE_FAST_SERVICE_TIER: &str = "fast";
const COMMAND_PROBE_TIMEOUT: Duration = Duration::from_secs(20);

pub fn enabled() -> bool {
    std::env::var("CODEBOT_RUST_CLAUDE").is_ok_and(|value| value == "1")
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    Notification { method: String, params: Value },
    Request { id: String, method: String, params: Value },
    RequestCancelled { id: String },
    Diagnostic { message: String },
    Exit { message: String },
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ClaudeFailure {
    #[error("Claude request {method} timed out.")]
    Timeout { method: String },
    #[error("Claude is busy with a turn of its own.")]
    TurnActive,
    #[error("{0}")]
    ModelLimited(String),
    #[error("Claude has no saved session {0}.")]
    MissingSession(String),
    #[error("{message}")]
    Rpc { code: i64, message: String },
    #[error("{0}")]
    Other(String),
}

fn other(text: impl Into<String>) -> ClaudeFailure {
    ClaudeFailure::Other(text.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CliSource {
    #[default]
    Unknown,
    System,
    Managed,
}

#[derive(Debug, Clone, Default)]
pub struct ClaudeCli {
    pub executable: String,
    pub version: String,
    pub source: CliSource,
    pub launch_path: Option<String>,
    pub launch_arguments: Vec<String>,
}

#[async_trait]
pub trait ClaudeHost: Send + Sync {
    fn request_timeout(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn state_directory(&self) -> Option<PathBuf> {
        None
    }
    /// The folder of the files with secrets that a process reads at its start.
    fn private_file_directory(&self) -> PathBuf {
        std::env::temp_dir().join("codebot-claude")
    }
    fn agent_environment(&self) -> Option<Vec<(String, String)>> {
        None
    }
    fn process_environment(&self) -> Vec<(String, String)> {
        codebot_bridge::process::environment().collect()
    }
    fn os_home(&self) -> PathBuf {
        std::env::home_dir().unwrap_or_default()
    }
    fn fallback_api_key(&self) -> Option<String> {
        None
    }
    fn user_setup(&self) -> bool {
        false
    }
    fn chrome(&self) -> bool {
        false
    }
    async fn agent_launch_path(&self) -> Option<String> {
        None
    }
    fn cloud_files(&self) -> Arc<dyn CloudFiles> {
        Arc::new(SystemCloud)
    }
    fn cloud_limits(&self) -> cloud_config::Limits {
        cloud_config::Limits::default()
    }
    /// The refusal text for a tool that the Claude process runs itself (an `mcp__` tool of the user's servers or of a
    /// browser plugin) in this turn, `None` when the call may run.
    fn external_tool_refusal(&self, _thread_id: &str, _turn_id: &str) -> Option<String> {
        None
    }
    async fn free_memory_percent(&self) -> Option<u64> {
        None
    }
    fn sdk_mcp_servers(&self, _thread_id: &str, _channel_tools: bool) -> Vec<(String, Value)> {
        Vec::new()
    }
    /// The user's MCP servers that the agent may use, in Claude's form (`claudeMcpServers(usableMcpServers(...))`), by
    /// name. The host reports the servers that it left out (`reportMcpDrops`).
    async fn user_mcp_servers(&self, _agent_id: Option<String>, _computer_use: bool) -> Vec<(String, Value)> {
        Vec::new()
    }
    async fn user_mcp(&self, _agent_id: Option<String>) -> Option<crate::user_mcp::UserMcpChoice> {
        None
    }
}

#[derive(Clone)]
pub(crate) struct Emitter(mpsc::UnboundedSender<AgentEvent>);

impl Emitter {
    pub(crate) fn notify(&self, method: &str, params: Value) {
        let _ = self.0.send(AgentEvent::Notification { method: method.to_string(), params });
    }
    pub(crate) fn exit(&self, message: String) {
        let _ = self.0.send(AgentEvent::Exit { message });
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub(crate) fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(crate) fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        let dash = matches!(index, 8 | 13 | 18 | 23);
        if dash != (*byte == b'-') || (!dash && !byte.is_ascii_hexdigit()) {
            return false;
        }
    }
    matches!(bytes[14], b'1'..=b'8') && matches!(bytes[19].to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b')
}

fn with_run(id: &str, run: u32) -> Option<String> {
    let split = id.len().checked_sub(8)?;
    let tail = u32::from_str_radix(id.get(split..)?, 16).ok()?;
    Some(format!("{}{:08x}", &id[..split], tail ^ run))
}

fn untaken_run_id(id: &str, taken: &PromptIds) -> Option<String> {
    for run in 0..=MAX_RUNS {
        let candidate = if run == 0 { Some(id.to_string()) } else { with_run(id, run) };
        if let Some(candidate) = candidate
            && !taken.contains(&candidate)
        {
            return Some(candidate);
        }
    }
    None
}

#[derive(Default, Debug)]
pub(crate) struct PromptIds {
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl PromptIds {
    fn contains(&self, id: &str) -> bool {
        self.set.contains(id)
    }
    fn add(&mut self, id: &str) {
        if self.set.insert(id.to_string()) {
            self.order.push_back(id.to_string());
        }
        while self.set.len() > TAKEN_PROMPT_LIMIT {
            match self.order.pop_front() {
                Some(old) => {
                    self.set.remove(&old);
                }
                None => break,
            }
        }
    }
}

pub(crate) type SharedPromptIds = Arc<Mutex<PromptIds>>;

pub(crate) fn prompt_uuid(ids: &SharedPromptIds, requested: Option<&str>) -> String {
    let run = requested.filter(|id| is_uuid(id)).and_then(|id| ids.lock().ok().and_then(|taken| untaken_run_id(id, &taken)));
    match run {
        Some(run) if is_uuid(&run) => run,
        _ => new_uuid(),
    }
}

pub(crate) fn take_prompt(ids: &SharedPromptIds, uuid: &str) {
    if let Ok(mut taken) = ids.lock() {
        taken.add(uuid);
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Prompt {
    pub requested_id: Option<String>,
    pub message: Value,
    pub retries: u32,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct UsageLimit {
    pub resets_at: Option<Value>,
    pub text: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct ActiveTurn {
    pub id: String,
    /// The turn of `thread/compact/start`, and the reason when Claude says that the compaction failed.
    pub compaction_request: bool,
    pub compaction_error: Option<String>,
    pub item_id: String,
    pub reasoning_item_id: String,
    pub text: String,
    pub seen_text: String,
    pub published_text: String,
    pub last_narration: Option<(String, String)>,
    pub narration_count: u64,
    pub stop_hook_blocked: bool,
    pub thinking: String,
    pub thinking_started: bool,
    pub thinking_blocks: Vec<(String, String)>,
    pub thinking_tail: Option<String>,
    pub thinking_snapshot_counts: HashMap<String, u64>,
    pub thinking_snapshots: HashSet<String>,
    pub assistant_messages: Vec<(String, String)>,
    pub tool_calls: Vec<(String, String, Value)>,
    pub usage_limit: Option<UsageLimit>,
    pub ran_tools: bool,
    pub authentication_failed: bool,
    pub balance_spent: bool,
    pub billing_failed: bool,
    pub model_not_found: bool,
    pub retrying: bool,
    pub sandbox_blocked_warned: bool,
    pub unprompted: bool,
    pub prompt: Option<Prompt>,
    pub message_ids: HashSet<String>,
    pub untaken_steer_ids: HashSet<String>,
    pub prompt_started: bool,
    pub last_activity_at: u64,
    pub stalled: bool,
    pub host_requests: u64,
    pub person_requests: u64,
    pub stop_requested: bool,
    pub stop_sent: bool,
}

impl ActiveTurn {
    pub(crate) fn assistant_text(&self) -> String {
        self.assistant_messages.iter().map(|(_, text)| text.as_str()).collect()
    }
    pub(crate) fn tool_call(&self, id: &str) -> Option<&(String, String, Value)> {
        self.tool_calls.iter().find(|(call, _, _)| call == id)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct BackgroundTask {
    pub id: String,
    pub kind: String,
    pub description: String,
}

pub(crate) struct Runtime {
    /// Settings that the chat gets when its background work ended.
    pub pending_config: Option<ThreadConfig>,
    pub id: String,
    pub serial: u64,
    pub first_party_api: bool,
    pub custom_api_host: Option<String>,
    pub usage_counter_id: String,
    pub usage_cost: f64,
    pub resumed_usage: bool,
    pub request_usage: Vec<(String, String, Value)>,
    pub context_request: u64,
    pub context_limit: Option<f64>,
    pub compacting: bool,
    pub config: ThreadConfig,
    pub applied_effort: Option<String>,
    pub applied_ultracode: bool,
    pub workflow_tools: bool,
    pub applied_fast_mode: Option<bool>,
    pub permission_mode: String,
    pub fast_mode_disabled_reason: Option<String>,
    pub query: Arc<Query>,
    pub active_turn: Option<ActiveTurn>,
    pub idle_since: u64,
    pub background_tasks: usize,
    pub background_roster: Vec<BackgroundTask>,
    pub unreported_tasks: Vec<BackgroundTask>,
    pub plan: plan::Plan,
    pub awaits_result_turn: bool,
    pub detached: Option<rewind::Detached>,
    pub unread_results: Vec<Value>,
    pub takes_own_turns: bool,
    pub task_turns: HashMap<String, Option<String>>,
    pub ended_task_turns: Vec<Option<String>>,
    pub subagent_limit: Option<UsageLimit>,
    pub last_output_at: u64,
    pub answered: bool,
    pub prompt_ids: SharedPromptIds,
    pub next_turn_id: Option<String>,
    pub unread_steers: Vec<(String, String, String)>,
    pub stream_message_id: Option<String>,
    pub stream_thinking_blocks: Vec<(i64, String)>,
    pub slash_commands: ClaudeSessionCommands,
    pub host_plugins: HostPlugins,
    /// The folder lock of the thread (`lockPlan.context`), `None` without a lock.
    pub lock_gate: Option<Arc<lock_gate::LockGate>>,
    pub command_time: command_time::Limits,
    pub cloud_files_note: Option<String>,
    pub cloud_files_arrived: bool,
    pub _settings_file: Option<PrivateFile>,
}

pub(crate) struct State {
    pub running: bool,
    pub threads: HashMap<String, Runtime>,
    pub released: HashMap<String, ThreadConfig>,
    pub lost_work: HashMap<String, closing::LostWork>,
    pub starting_turns: HashSet<String>,
    pub taken_prompts: HashMap<String, SharedPromptIds>,
    pub subagent_cards: HashMap<String, subagent_cards::SubagentCards>,
    pub processes: HashMap<String, processes::ProcessState>,
    pub cache_ttls: HashMap<String, u64>,
    pub turn_context: TurnContext,
    pub effort_capabilities: HashMap<String, Option<(Vec<String>, String)>>,
    pub model_sdk_values: Vec<(String, String)>,
    pub listed_models: HashSet<String>,
    pub weekly_limit_key: String,
    pub on_api_key: bool,
    /// The account was read, so `on_api_key` is known.
    pub account_read: bool,
    pub cli_api_key: bool,
}

pub(crate) struct Inner {
    pub host: Arc<dyn ClaudeHost>,
    pub cli: ClaudeCli,
    pub emitter: Emitter,
    pub state: Mutex<State>,
    pub serials: AtomicU64,
    /// One opening at a time per thread (TS `IdleThreadPool.opening` and `#threadResumes`): a resume or a wake waits
    /// for the one before it, so one session never gets two queries.
    pub openings: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub(crate) idle_release: Mutex<idle_release::IdleRelease>,
    pub(crate) stall_limits: Mutex<StallLimits>,
    pub(crate) memory_hold: Mutex<memory_hold::MemoryHold>,
    /// The app's answers that the CLI's tool calls wait for (`item/tool/call` server requests), by request id.
    pub(crate) server_requests: codebot_tools::Pending,
}

#[derive(Clone)]
pub struct ClaudeAgentClient {
    inner: Arc<Inner>,
}

/// While it lives, a turn of the thread starts, and the idle release leaves its process alone.
struct StartingTurn {
    inner: Arc<Inner>,
    thread_id: String,
}

impl StartingTurn {
    fn new(inner: &Arc<Inner>, thread_id: &str) -> Self {
        inner.lock().starting_turns.insert(thread_id.to_string());
        Self { inner: inner.clone(), thread_id: thread_id.to_string() }
    }
}

impl Drop for StartingTurn {
    fn drop(&mut self) {
        self.inner.lock().starting_turns.remove(&self.thread_id);
    }
}

impl Inner {
    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn environment(&self, with_api_key: bool) -> Vec<(String, String)> {
        let mut env = self.host.agent_environment().unwrap_or_default();
        if with_api_key && let Some(key) = self.host.fallback_api_key().filter(|key| !key.is_empty()) {
            env_set(&mut env, "ANTHROPIC_API_KEY", &key);
        }
        env
    }

    fn process_environment(&self) -> Vec<(String, String)> {
        let mut env = self.host.process_environment();
        if env_get(&env, "NoDefaultCurrentDirectoryInExePath").is_none() {
            env.push(("NoDefaultCurrentDirectoryInExePath".into(), "1".into()));
        }
        env
    }

    fn claude_environment(&self) -> Vec<(String, String)> {
        let mut env = self.process_environment();
        if let Some(path) = self.cli.launch_path.as_deref().filter(|path| !path.is_empty()) {
            env_set(&mut env, "PATH", path);
        }
        if self.cli.source == CliSource::Managed {
            env_set(&mut env, "DISABLE_AUTOUPDATER", "1");
        }
        env
    }

    fn config_directory_variable(&self) -> Option<String> {
        self.host
            .agent_environment()
            .and_then(|env| env_get(&env, "CLAUDE_CONFIG_DIR").map(str::to_string))
            .or_else(|| env_get(&self.host.process_environment(), "CLAUDE_CONFIG_DIR").map(str::to_string))
            .filter(|dir| !dir.is_empty())
    }

    /// The enabled MCP servers of the user's Claude Code setup for the thread's folder, except the names in `taken`.
    async fn claude_setup_mcp_servers(&self, config: &ThreadConfig, taken: &[String]) -> Vec<(String, Value)> {
        let Some(choice) = self.host.user_mcp(config.agent_id.clone()).await else { return Vec::new() };
        let own = || crate::user_mcp::Locations::new(&self.host.os_home(), self.config_directory_variable().as_deref());
        let locations = choice.locations.clone().unwrap_or_else(own);
        let found = crate::user_mcp::for_folder(&locations, &config.cwd);
        crate::user_mcp::launch_servers(&found, &choice, taken).into_iter().collect()
    }

    fn config_directory(&self) -> PathBuf {
        if let Some(dir) = self.host.agent_environment().and_then(|env| env_get(&env, "CLAUDE_CONFIG_DIR").map(PathBuf::from)) {
            return dir;
        }
        if let Some(dir) = env_get(&self.host.process_environment(), "CLAUDE_CONFIG_DIR") {
            return PathBuf::from(dir);
        }
        self.host.os_home().join(".claude")
    }

    /// A private file for a process, or `None` with the warning `without` when it cannot be written.
    fn private_file(&self, folder: &str, name: &str, body: &str, without: &str) -> Option<PrivateFile> {
        let written = PrivateFile::write(&self.host.private_file_directory().join(folder), name, body);
        written.map_err(|error| tracing::warn!(%error, "{without}")).ok()
    }

    pub(crate) fn uses_api_key(&self, state: &State) -> bool {
        if state.cli_api_key {
            return true;
        }
        let mut env = self.claude_environment();
        for (key, value) in self.environment(state.on_api_key) {
            env_set(&mut env, &key, &value);
        }
        env_get(&env, "ANTHROPIC_API_KEY").is_some_and(|key| !key.is_empty())
    }

    fn resolve_effort(state: &State, model: Option<&str>, effort: Option<&str>) -> Option<String> {
        let effort = effort.filter(|effort| !effort.is_empty())?;
        let normalized = options::normalize_effort(effort).to_string();
        let Some(model) = model.filter(|model| !model.is_empty()) else { return Some(normalized) };
        match state.effort_capabilities.get(model) {
            Some(None) => None,
            Some(Some((supported, default))) => Some(if supported.contains(&normalized) { normalized } else { default.clone() }),
            None => Some(normalized),
        }
    }

    fn uses_ultracode(state: &State, config: &ThreadConfig) -> bool {
        config.effort.as_deref() == Some("ultra")
            && !config.workspace_only
            && !config.profile_generation
            && Self::resolve_effort(state, config.model.as_deref(), config.effort.as_deref()).as_deref()
                == Some(options::CLAUDE_ULTRACODE_EFFORT)
    }

    fn sdk_model(state: &State, model: &str) -> String {
        if let Some((_, value)) = state.model_sdk_values.iter().find(|(id, _)| id == model) {
            return value.clone();
        }
        if state.listed_models.contains(model) || model.starts_with("claude-") {
            return model.to_string();
        }
        let ids: Vec<&str> = state.model_sdk_values.iter().map(|(id, _)| id.as_str()).collect();
        let chosen = options::newest_opus(&ids)
            .or_else(|| ids.iter().find(|id| **id == options::CLAUDE_NEW_AGENT_MODEL))
            .or_else(|| ids.iter().find(|id| id.starts_with(&format!("{}[", options::CLAUDE_NEW_AGENT_MODEL))))
            .or_else(|| ids.iter().find(|id| id.starts_with(options::CLAUDE_NEW_AGENT_MODEL_PREFIX)))
            .or_else(|| ids.iter().find(|id| **id == options::CLAUDE_DEFAULT_MODEL))
            .map_or(options::CLAUDE_DEFAULT_MODEL.to_string(), |id| id.to_string());
        state.model_sdk_values.iter().find(|(id, _)| *id == chosen).map_or(chosen.clone(), |(_, value)| value.clone())
    }
}

fn instructions_with_command_time(instructions: &str) -> String {
    if instructions.is_empty() {
        command_time::INSTRUCTIONS.to_string()
    } else {
        format!("{instructions}\n\n{}", command_time::INSTRUCTIONS)
    }
}

fn j(value: Value) -> J {
    J::parse(&value.to_string()).unwrap_or(J::Null)
}

fn obj(entries: Vec<(&str, J)>) -> J {
    J::Obj(entries.into_iter().map(|(key, value)| (key.to_string(), value)).collect())
}

fn context_limit(environment: &[(String, String)]) -> Option<f64> {
    env_get(environment, "CLAUDE_CODE_AUTO_COMPACT_WINDOW")
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|tokens| tokens.is_finite() && *tokens > 0.0)
}

const HOOK_TIMEOUT_SECONDS: u64 = 60;

pub(crate) static LONGEST_HOOK_MS: AtomicU64 = AtomicU64::new(0);

/// The longest hook answer since the last call, in milliseconds.
pub fn take_longest_hook_ms() -> u64 {
    LONGEST_HOOK_MS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct ThreadPlan {
    pub options: J,
    pub process_env: Vec<(String, String)>,
    pub first_party_api: bool,
    pub custom_api_host: Option<String>,
    pub applied_effort: Option<String>,
    pub ultracode: bool,
    pub host_plugins: HostPlugins,
    pub command_time: command_time::Limits,
    /// Stays until the process ends: the CLI can read its settings again.
    pub settings_file: Option<PrivateFile>,
    /// Goes when the CLI has read its servers.
    pub mcp_file: Option<PrivateFile>,
}

impl ClaudeAgentClient {
    pub fn new(host: Arc<dyn ClaudeHost>, cli: ClaudeCli) -> (Self, mpsc::UnboundedReceiver<AgentEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let state = State {
            running: false,
            threads: HashMap::new(),
            released: HashMap::new(),
            lost_work: HashMap::new(),
            starting_turns: HashSet::new(),
            taken_prompts: HashMap::new(),
            subagent_cards: HashMap::new(),
            processes: HashMap::new(),
            cache_ttls: HashMap::new(),
            turn_context: TurnContext::new(),
            effort_capabilities: HashMap::new(),
            model_sdk_values: Vec::new(),
            listed_models: HashSet::new(),
            weekly_limit_key: "seven_day".into(),
            on_api_key: false,
            account_read: false,
            cli_api_key: false,
        };
        let inner = Inner {
            host,
            cli,
            emitter: Emitter(tx),
            state: Mutex::new(state),
            serials: AtomicU64::new(1),
            openings: Mutex::new(HashMap::new()),
            idle_release: Mutex::default(),
            stall_limits: Mutex::default(),
            memory_hold: Mutex::default(),
            server_requests: codebot_tools::Pending::default(),
        };
        (Self { inner: Arc::new(inner) }, rx)
    }

    pub fn provider(&self) -> &'static str {
        PROVIDER
    }

    pub fn set_idle_release(&self, times: IdleRelease) {
        *self.inner.idle_release.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = times;
    }

    pub fn set_stall_limits(&self, limits: StallLimits) {
        *self.inner.stall_limits.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = limits;
    }

    pub fn set_memory_hold_limits(&self, limits: MemoryHoldLimits) {
        self.inner.memory_hold.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).limits = limits;
    }

    pub fn running(&self) -> bool {
        self.inner.lock().running
    }

    pub fn start(&self) {
        self.inner.lock().running = true;
    }

    pub async fn stop(&self) {
        let queries: Vec<Arc<Query>> = {
            let mut state = self.inner.lock();
            state.running = false;
            state.released.clear();
            state.lost_work.clear();
            let config_directory = self.inner.config_directory();
            let ids: Vec<String> = state.threads.keys().cloned().collect();
            for id in ids {
                if let Some(runtime) = state.threads.get(&id) {
                    closing::log_end(runtime, "provider client stopped");
                    stopped_work::record(&config_directory, runtime);
                }
                turn::stop_background_cards(&self.inner.emitter, &mut state, &id);
            }
            state.threads.drain().map(|(_, runtime)| runtime.query).collect()
        };
        for query in queries {
            query.close();
        }
        codebot_tools::drop_all(&self.inner);
    }

    /// `releaseThread(threadId, resumes)`: ends the process of a chat; see [`closing::release_thread`].
    pub fn release_thread(&self, thread_id: &str, resumes: bool) {
        closing::release_thread(&self.inner, &mut self.inner.lock(), thread_id, resumes);
    }

    /// `releaseIdleThreads()`: ends the process of each chat that has no work.
    pub fn release_idle_threads(&self) {
        idle_release::release_idle(&self.inner);
    }

    /// `wakeAfterLostWork(threadId)`: the chat goes on in a new process, with a note about the background work that ended with
    /// the old one.
    pub async fn wake_after_lost_work(&self, thread_id: &str) -> Result<(), ClaudeFailure> {
        let lost = {
            let mut state = self.inner.lock();
            let lost = state.lost_work.remove(thread_id);
            let released = state.running && state.released.contains_key(thread_id) && !state.threads.contains_key(thread_id);
            lost.filter(|_| released)
        };
        let Some(lost) = lost else { return Ok(()) };
        let _starting = StartingTurn::new(&self.inner, thread_id);
        self.wake(thread_id).await?;
        let mut state = self.inner.lock();
        let Some(runtime) = state.threads.get_mut(thread_id).filter(|runtime| runtime.active_turn.is_none()) else {
            return Ok(());
        };
        runtime.ended_task_turns.extend(lost.origins);
        let turn_id = new_uuid();
        turn::begin_turn(&self.inner.emitter, runtime, &turn_id, true);
        take_prompt(&runtime.prompt_ids, &turn_id);
        let mut tasks = stopped_work::take(&runtime.config, &self.inner.config_directory(), thread_id);
        if tasks.is_empty() {
            tasks = lost.tasks.into_iter().map(|task| stopped_work::LostTask { task, old_transcript: None }).collect();
        }
        closing::tell_user(&self.inner.emitter, thread_id, runtime.config.agent_id.as_deref(), &turn_id, &tasks);
        let message = json!({
            "type": "user",
            "message": {"role": "user", "content": closing::lost_work_note(&tasks)},
            "parent_tool_use_id": null,
            "uuid": turn_id,
            "session_id": thread_id,
        });
        if let Some(turn) = runtime.active_turn.as_mut() {
            turn.prompt = Some(Prompt { requested_id: None, message: message.clone(), retries: 0 });
            turn.message_ids.insert(turn_id);
        }
        runtime.query.push(message).map_err(other)
    }

    pub fn notify(&self) {}

    pub fn thread_processes(&self) -> Vec<(String, u32)> {
        let state = self.inner.lock();
        state.threads.values().filter_map(|thread| Some((thread.id.clone(), thread.query.process_id()?))).collect()
    }

    pub fn prompt_cache_ttl_ms(&self, thread_id: &str) -> Option<u64> {
        self.inner.lock().cache_ttls.get(thread_id).copied()
    }

    pub fn can_release_process(&self) -> bool {
        self.inner.lock().threads.values().all(|runtime| runtime.active_turn.is_none() && runtime.background_tasks == 0)
    }

    pub fn runs_background_work(&self) -> bool {
        self.inner.lock().threads.values().any(|runtime| runtime.background_tasks > 0)
    }

    /// `claudeHistoryReader(historyOptions)`: the saved turns of a chat, newest first, until `consume` answers false.
    pub async fn read_history(&self, request: &Value, consume: &mut (dyn FnMut(Value) -> bool + Send)) -> Result<(), ClaudeFailure> {
        let environment = self.inner.host.agent_environment().unwrap_or_default();
        let options = ScanOptions {
            config_directory: Some(self.inner.config_directory()),
            project_directory_name: env_get(&environment, "CLAUDE_CODE_PROJECT_DIR_NAME").map(str::to_string),
            index_directory: Some(self.inner.host.private_file_directory()),
            tool_name: claude_bridged_tool_name,
        };
        let request = HistoryRequest {
            thread_id: options::str_param(request, "threadId").unwrap_or_default().to_string(),
            cwd: options::str_param(request, "cwd").map(str::to_string),
            items_full: options::str_param(request, "items") == Some("full"),
            resume_key: options::str_param(request, "resumeKey").map(str::to_string),
        };
        let (sender, mut fragments) = mpsc::channel(1);
        let scan = tokio::task::spawn_blocking(move || {
            let mut send = |fragment| Ok(sender.blocking_send(fragment).is_ok());
            scan_claude_history(&request, &mut send, &options, &|| sender.is_closed())
        });
        while let Some(fragment) = fragments.recv().await {
            if !consume(fragment) {
                return Ok(());
            }
        }
        scan.await.map_err(|error| other(error.to_string()))?.map_err(other)
    }

    pub fn holds_background_work(&self, thread_id: &str) -> bool {
        let state = self.inner.lock();
        state.threads.get(thread_id).is_some_and(|runtime| runtime.background_tasks > 0 || runtime.awaits_result_turn)
    }

    pub fn wakes_after_background_work(&self, thread_id: &str) -> bool {
        self.holds_background_work(thread_id)
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClaudeFailure> {
        if !self.running() {
            return Err(other("Claude Agent SDK is not running."));
        }
        match method {
            "initialize" => Ok(json!({})),
            "account/read" => self.read_account(timeout).await,
            "model/list" => self.list_models(timeout).await,
            "account/rateLimits/read" => self.read_usage(options::str_param(&params, "model"), timeout).await,
            "plugin/list" => Ok(json!({"marketplaces": []})),
            "codebot/slashCommands/probe" => self.probe_commands(timeout).await,
            "codebot/slashCommands/custom" => {
                let cwd = options::str_param(&params, "cwd").ok_or_else(|| other("cwd is required."))?.to_string();
                let workspace_only = params.get("workspaceOnly") == Some(&Value::Bool(true));
                let config = self.inner.config_directory();
                let user_setup = self.inner.host.user_setup();
                let plugins = self.inner.host.state_directory().is_some();
                tokio::task::spawn_blocking(move || {
                    let order = crate::slash::NameOrder::new(None);
                    crate::slash::claude_custom_listing(Path::new(&cwd), &config, workspace_only, user_setup, plugins, &order)
                })
                .await
                .map_err(|error| other(error.to_string()))
            }
            "codebot/claudeSessions/list" => {
                let cwd = options::str_param(&params, "cwd").ok_or_else(|| other("cwd is required."))?.to_string();
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(100).clamp(1, 500) as usize;
                let config = self.inner.config_directory();
                let home = self.inner.host.os_home();
                tokio::task::spawn_blocking(move || crate::sessions::saved_chats(&config, &home, &cwd, limit))
                    .await
                    .map_err(|error| other(error.to_string()))
            }
            "codebot/claudeSessions/history" => {
                let cwd = options::str_param(&params, "cwd").ok_or_else(|| other("cwd is required."))?.to_string();
                let session = options::str_param(&params, "sessionId").ok_or_else(|| other("sessionId is required."))?.to_string();
                if !is_uuid(&session) {
                    return Err(ClaudeFailure::MissingSession(session));
                }
                let config = self.inner.config_directory();
                tokio::task::spawn_blocking(move || crate::sessions::saved_chat_history(&config, &cwd, &session))
                    .await
                    .map_err(|error| other(error.to_string()))
            }
            "codebot/subagents/stop" => self.stop_subagents(&params).await,
            "codebot/agent/close" => {
                self.close_agent(options::str_param(&params, "agentId").ok_or_else(|| other("agentId is required."))?);
                Ok(json!({}))
            }
            "codebot/session/background" => self.background_state(&params),
            "codebot/session/detach" => self.detach_session(&params),
            "codebot/subagents/transcript" => self.subagent_transcript(&params).await,
            "thread/start" => {
                let thread_id = new_uuid();
                let config = options::read_thread_config(&params, self.inner.host.chrome()).map_err(other)?;
                let forked = match self.fork_opening(&params, &config.cwd).await {
                    Some(opening) => match self.start_thread(&thread_id, config.clone(), opening).await {
                        Ok(()) => true,
                        Err(failure) => {
                            tracing::warn!(error = %codebot_runtime::redaction::redact_text(&failure.to_string()), "Claude could not go back in a chat.");
                            false
                        }
                    },
                    None => false,
                };
                if !forked {
                    self.start_thread(&thread_id, config, Opening::New).await?;
                }
                self.inner.lock().turn_context.set(&thread_id, &params, false);
                let mut answer = json!({"thread": {"id": thread_id}});
                if forked {
                    answer["forked"] = json!(true);
                }
                Ok(answer)
            }
            "turn/start" => {
                let thread_id = options::str_param(&params, "threadId").ok_or_else(|| other("threadId is required."))?.to_string();
                let _starting = StartingTurn::new(&self.inner, &thread_id);
                self.inner.lock().lost_work.remove(&thread_id);
                self.wake(&thread_id).await?;
                self.apply_pending_config(&thread_id).await?;
                self.open_turn(&thread_id, &params).await
            }
            "turn/steer" => {
                self.plan_running_turn(&params).await?;
                self.steer_turn(&params)
            }
            "turn/interrupt" => self.interrupt_turn(&params).await,
            "thread/resume" => {
                let thread_id = options::str_param(&params, "threadId").ok_or_else(|| other("threadId is required."))?.to_string();
                if !is_uuid(&thread_id) {
                    return Err(ClaudeFailure::MissingSession(thread_id));
                }
                let config = options::read_thread_config(&params, self.inner.host.chrome()).map_err(other)?;
                {
                    let mut state = self.inner.lock();
                    state.turn_context.set(&thread_id, &params, true);
                    state.subagent_cards.entry(thread_id.clone()).or_default().restore(params.get("subagentCards"));
                }
                self.resume_thread(&thread_id, config).await?;
                Ok(json!({"thread": {"id": thread_id}}))
            }
            "thread/compact/start" => {
                let thread_id = options::str_param(&params, "threadId").ok_or_else(|| other("threadId is required."))?.to_string();
                self.wake(&thread_id).await?;
                self.open_compaction(&thread_id)?;
                Ok(json!({}))
            }
            _ => Err(other(format!("Claude adapter does not implement {method}."))),
        }
    }

    pub fn respond(&self, id: &str, result: Value) {
        turn::resolve_server_request(&self.inner, id, Ok(result));
    }

    pub fn respond_error(&self, id: &str, code: i64, message: &str) {
        turn::resolve_server_request(&self.inner, id, Err((code, message.to_string())));
    }

    async fn thread_plan(&self, thread_id: &str, config: &ThreadConfig, opening: &Opening, lock: Option<&lock_gate::LockPlan>) -> ThreadPlan {
        let inner = &self.inner;
        let host = &inner.host;
        let (applied_effort, ultracode, on_api_key, sdk_model) = {
            let state = inner.lock();
            (
                Inner::resolve_effort(&state, config.model.as_deref(), config.effort.as_deref()),
                Inner::uses_ultracode(&state, config),
                state.on_api_key,
                config.model.as_deref().map(|model| Inner::sdk_model(&state, model)),
            )
        };
        let handoff = !config.profile_generation;
        let private_folder = config.private_temporary_folder();
        let user_setup = !config.profile_generation && private_folder.is_none() && host.user_setup();
        let config_directory = inner.config_directory();
        let user_settings_file = options::read_settings_file(&config_directory.join("settings.json"));
        let agent_environment = host.agent_environment();
        let sign_in = match (user_setup, &private_folder) {
            (true, _) => Map::new(),
            (false, None) => options::sign_in_settings(&user_settings_file),
            (false, Some(_)) => options::without_other_variables(options::sign_in_settings(&user_settings_file)),
        };
        let sign_in = options::without_replaced_gateway(sign_in, agent_environment.as_deref());
        // The private files are not in the container of a folder lock.
        let in_container = lock.is_some_and(|plan| plan.container.is_some());
        let launch_path = match host.agent_launch_path().await {
            Some(path) => {
                let mut folders: Vec<String> = path.split(':').map(str::to_string).collect();
                let own = Path::new(&inner.cli.executable).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                if inner.cli.source == CliSource::System && !folders.contains(&own) {
                    folders.push(own);
                }
                Some(folders.join(":"))
            }
            None => None,
        };
        let node_options = agent_environment.as_deref().and_then(|env| env_get(env, "NODE_OPTIONS").map(str::to_string));
        let sources = options::setting_sources(config, user_setup);
        let mut cli_environment = inner.claude_environment();
        if let Some(path) = &launch_path {
            env_set(&mut cli_environment, "PATH", path);
        }
        for (key, value) in inner.environment(on_api_key) {
            env_set(&mut cli_environment, &key, &value);
        }
        // The user's own command times count too (`command_time`).
        let command_time = {
            let mut settings = vec![user_settings_file.clone()];
            for (source, file) in [("project", "settings.json"), ("local", "settings.local.json")] {
                if sources.contains(&source) {
                    settings.push(options::read_settings_file(&Path::new(&config.cwd).join(".claude").join(file)));
                }
            }
            command_time::Limits::of(&cli_environment, &settings)
        };
        let flag = if config.profile_generation {
            let sign_in_env = sign_in.get("env").and_then(Value::as_object);
            let value = |name: &str| {
                sign_in_env
                    .and_then(|env| env.get(name))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| env_get(&cli_environment, name).map(str::to_string))
            };
            options::FlagSettings {
                settings: Map::new(),
                first_party_api: options::CLAUDE_OTHER_API_VARIABLES.iter().all(|name| value(name).is_none_or(|v| v.is_empty())),
                custom_api_host: options::custom_api_host(value("ANTHROPIC_BASE_URL").as_deref()),
            }
        } else {
            let mut user_settings = user_settings_file.clone();
            if !user_setup {
                user_settings.insert("env".into(), sign_in.get("env").cloned().unwrap_or_else(|| json!({})));
            }
            options::flag_settings(options::FlagInput {
                user_settings: &user_settings,
                config_directory: &config_directory,
                cwd: &config.cwd,
                sources: &sources,
                environment: &cli_environment,
                excluded_instruction_files: &config.excluded_instruction_files,
                workflow_tools: ultracode,
                os_home: &host.os_home(),
            })
        };
        let mut flag_settings = flag.settings.clone();
        if ultracode {
            flag_settings.insert("ultracode".into(), json!(true));
        }
        if !config.profile_generation {
            let mut env = flag.settings.get("env").and_then(Value::as_object).cloned().unwrap_or_default();
            if let Some(node_options) = &node_options {
                env.insert("NODE_OPTIONS".into(), json!(node_options));
            }
            for (key, value) in command_time.environment() {
                env.insert(key.into(), json!(value));
            }
            flag_settings.insert("env".into(), Value::Object(env));
        } else if let Some(node_options) = &node_options {
            let mut env = flag.settings.get("env").and_then(Value::as_object).cloned().unwrap_or_default();
            env.insert("NODE_OPTIONS".into(), json!(node_options));
            flag_settings.insert("env".into(), Value::Object(env));
        }
        let sdk_servers = if handoff {
            let mut servers = host.sdk_mcp_servers(thread_id, config.channel_tools);
            if servers.is_empty() {
                servers = codebot_tools::manifests(config);
            }
            servers
        } else {
            Vec::new()
        };
        let mut extra_args: Vec<(String, J)> = Vec::new();
        let mut set_arg = |name: &str, value: J| match extra_args.iter_mut().find(|(key, _)| key == name) {
            Some(slot) => slot.1 = value,
            None => extra_args.push((name.to_string(), value)),
        };
        for (name, value) in options::launch_flags(&inner.cli.launch_arguments).unwrap_or_default() {
            set_arg(&name, value.map_or(J::Null, J::Str));
        }
        if options::takes_prompt_snapshot_flag(&inner.cli.version) {
            set_arg("system-prompt-snapshot", J::Str("off".into()));
        }
        // `claudeMcpServers(usableMcpServers(...))`: the user's MCP servers, in a private file when it can be written,
        // else on the command line.
        // Then the enabled servers of the user's Claude Code setup whose names are not taken, in the same file.
        let mut user_servers = if handoff {
            host.user_mcp_servers(config.agent_id.clone(), config.computer_use).await
        } else {
            Vec::new()
        };
        mcp_servers::clear_needs_auth_marks(&config_directory, &user_servers);
        if handoff && private_folder.is_none() {
            let taken: Vec<String> = sdk_servers.iter().chain(user_servers.iter()).map(|(name, _)| name.clone()).collect();
            let setup_servers = inner.claude_setup_mcp_servers(config, &taken).await;
            user_servers.extend(setup_servers);
        }
        let mut mcp_file = None;
        if !user_servers.is_empty() && !in_container {
            let servers: Map<String, Value> = user_servers.iter().cloned().collect();
            let body = json!({ "mcpServers": servers }).to_string();
            mcp_file = inner.private_file("claude-mcp", thread_id, &body, "Claude gets its MCP servers on the command line.");
        }
        let mut inline_servers: Vec<(String, J)> = Vec::new();
        match &mcp_file {
            Some(file) => set_arg("mcp-config", J::Str(file.path())),
            None => inline_servers = user_servers.into_iter().map(|(name, server)| (name, j(server))).collect(),
        }
        if config.chrome {
            set_arg("chrome", J::Null);
        } else {
            set_arg("no-chrome", J::Null);
        }
        let mut entries: Vec<(&str, J)> = vec![("cwd", J::Str(config.cwd.clone()))];
        entries.push(("pathToClaudeCodeExecutable", J::Str(inner.cli.executable.clone())));
        if let Some(model) = sdk_model {
            entries.push(("model", J::Str(model)));
        }
        if let Some(effort) = &applied_effort {
            entries.push(("effort", J::Str(effort.clone())));
        }
        match opening {
            Opening::Resume => entries.push(("resume", J::Str(thread_id.to_string()))),
            Opening::New => {
                entries.push(("sessionId", J::Str(thread_id.to_string())));
                entries.push(("title", J::Str(options::CLAUDE_SESSION_TITLE.into())));
            }
            Opening::Fork { source, at } => {
                entries.push(("resume", J::Str(source.clone())));
                entries.push(("forkSession", J::Bool(true)));
                if let Some(at) = at {
                    entries.push(("resumeSessionAt", J::Str(at.clone())));
                }
                entries.push(("sessionId", J::Str(thread_id.to_string())));
            }
        }
        entries.push((
            "systemPrompt",
            if config.profile_generation {
                J::Str(config.developer_instructions.clone())
            } else {
                obj(vec![
                    ("type", J::Str("preset".into())),
                    ("preset", J::Str("claude_code".into())),
                    ("append", J::Str(instructions_with_command_time(&config.developer_instructions))),
                ])
            },
        ));
        if !extra_args.is_empty() {
            entries.push(("extraArgs", J::Obj(extra_args)));
        }
        if let Some(schema) = &config.output_schema {
            entries.push(("outputFormat", obj(vec![("type", J::Str("json_schema".into())), ("schema", j(schema.clone()))])));
        }
        if config.profile_generation {
            entries.push(("tools", J::Arr(Vec::new())));
        } else {
            let mut disallowed: Vec<&str> = Vec::new();
            disallowed.extend(options::CLAUDE_NATIVE_SCHEDULING);
            disallowed.extend(options::CLAUDE_DUPLICATE_TOOLS);
            if !ultracode {
                disallowed.extend(options::CLAUDE_WORKFLOW_TOOLS);
            }
            disallowed.extend(options::CLAUDE_HOST_TOOLS);
            entries.push(("disallowedTools", J::Arr(disallowed.into_iter().map(|t| J::Str(t.into())).collect())));
        }
        entries.push(("settingSources", J::Arr(sources.iter().map(|s| J::Str((*s).into())).collect())));
        entries.push(("strictMcpConfig", J::Bool(true)));
        entries.push(("permissionMode", J::Str("default".into())));
        entries.push(("includePartialMessages", J::Bool(true)));
        // The steps of a helper that a subagent started come to the cards too (checked with a real run, CLI 2.1.353).
        entries.push(("forwardNestedSubagentToolCalls", J::Bool(true)));
        entries.push(("persistSession", J::Bool(config.persist_session)));
        entries.push(("additionalDirectories", J::Arr(options::sdk_directories(config, &sources).iter().map(|d| J::Str(d.clone())).collect())));
        // Workspace only: Claude's OS sandbox for its commands, with writes only in the agent's folders and the
        // temporary folders (`claudeWorkspaceSandbox`), or the sandbox of the folder lock (`claudeLockSandbox`, none
        // when the commands ask the user), the PreToolUse hooks of the workspace or of the lock, and only managed hooks
        // (`CLAUDE_WORKSPACE_MANAGED_SETTINGS`).
        let sandbox = match lock {
            Some(plan) => plan.sandbox.clone(),
            None if config.workspace_only && !config.profile_generation => {
                Some(options::workspace_sandbox(&config.additional_directories, &config.excluded_folders))
            }
            None => None,
        };
        let mut settings_file = None;
        if !sign_in.is_empty() {
            let settings = options::with_sign_in(&sign_in, &flag_settings);
            if in_container {
                flag_settings = settings;
            } else {
                let mut body = Value::Object(settings).to_string();
                if let Some(sandbox) = &sandbox
                    && let Ok(merged) = spawn_plan::settings_with_sandbox(Some(&J::Str(body.clone())), &j(sandbox.clone()))
                {
                    body = merged;
                }
                let without = "Claude starts without the sign-in settings of its settings file.";
                settings_file = inner.private_file("claude-settings", thread_id, &body, without);
            }
        }
        match &settings_file {
            Some(file) => entries.push(("settings", J::Str(file.path()))),
            None if !flag_settings.is_empty() => entries.push(("settings", j(Value::Object(flag_settings)))),
            None => {}
        }
        if let Some(sandbox) = sandbox.filter(|_| settings_file.is_none()) {
            entries.push(("sandbox", j(sandbox)));
        }
        let mut pre_tool: Vec<Value> = Vec::new();
        if config.workspace_only && !config.profile_generation {
            pre_tool.push(match lock {
                Some(_) => json!({ "hookCallbackIds": [lock_gate::LOCK_HOOK], "timeout": HOOK_TIMEOUT_SECONDS }),
                None => json!({ "matcher": "Write|Edit|MultiEdit|NotebookEdit", "hookCallbackIds": [lock_gate::WORKSPACE_HOOK], "timeout": HOOK_TIMEOUT_SECONDS }),
            });
        }
        if !config.profile_generation {
            pre_tool.push(json!({ "matcher": command_time::HOOK_MATCHER, "hookCallbackIds": [command_time::HOOK], "timeout": HOOK_TIMEOUT_SECONDS }));
            // Runs before the allow rules of the user's own settings, so a pre-allowed tool of another server still comes
            // to the host (`external_tool_refusal`).
            pre_tool.push(json!({ "hookCallbackIds": [lock_gate::EXTERNAL_HOOK], "timeout": HOOK_TIMEOUT_SECONDS }));
        }
        if !pre_tool.is_empty() {
            entries.push(("hooks", j(json!({ "PreToolUse": pre_tool }))));
        }
        if config.workspace_only && !config.profile_generation {
            entries.push(("managedSettings", j(json!({ "allowManagedHooksOnly": true }))));
        }
        entries.push(("mcpServers", J::Obj(inline_servers)));
        let mut env = cli_environment.clone();
        for (key, value) in options::CODEBOT_CLAUDE_CLIENT {
            env_set(&mut env, key, value);
        }
        if env_get(&cli_environment, "ANTHROPIC_API_KEY").is_some_and(|key| !key.is_empty()) {
            env_set(&mut env, "CLAUDE_CODE_ENTRYPOINT", "sdk-ts");
        }
        if handoff && env_get(&cli_environment, "MCP_TIMEOUT").is_none_or(|value| value.trim().is_empty()) {
            env_set(&mut env, "MCP_TIMEOUT", &options::MCP_STDIO_PROBE_TIMEOUT_MS.to_string());
        }
        if opening.has_history() && env_get(&cli_environment, "MCP_CONNECTION_NONBLOCKING").is_none() {
            env_set(&mut env, "MCP_CONNECTION_NONBLOCKING", "0");
        }
        if config.short_prompt_cache {
            for (key, value) in options::short_prompt_cache_environment(&cli_environment) {
                env_set(&mut env, key, value);
            }
        }
        if let Some(folder) = &private_folder {
            env_set(&mut env, "CLAUDE_CODE_TMPDIR", folder);
            env_set(&mut env, "GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" });
            env_set(&mut env, "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB", "1");
        }
        env_set(&mut env, "CLAUDE_CODE_ENABLE_TODO_TOOLS", "1");
        env_set(&mut env, "CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1");
        if handoff {
            env_set(&mut env, "CLAUDE_CODE_TERMINAL_MCP_TOOLS", &options::terminal_tools(config.channel_tools).join(","));
        }
        if !config.profile_generation {
            for (key, value) in command_time.environment() {
                env_set(&mut env, key, &value);
            }
        }
        entries.push(("env", J::Obj(env.iter().map(|(k, v)| (k.clone(), J::Str(v.clone()))).collect())));
        if handoff {
            let servers = sdk_servers;
            if !servers.is_empty() {
                entries.push(("sdkMcpServers", J::Arr(servers.iter().map(|(name, _)| J::Str(name.clone())).collect())));
                entries.push(("sdkMcpServerManifests", J::Obj(servers.iter().map(|(name, m)| (name.clone(), j(m.clone()))).collect())));
            }
        }
        entries.push(("canUseTool", J::Bool(true)));
        ThreadPlan {
            options: obj(entries),
            process_env: cli_environment,
            first_party_api: flag.first_party_api,
            custom_api_host: flag.custom_api_host,
            applied_effort,
            ultracode,
            host_plugins: HostPlugins { project: false, user: false },
            command_time,
            settings_file,
            mcp_file,
        }
    }

    fn opening(&self, thread_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut openings = self.inner.openings.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        openings.retain(|_, gate| Arc::strong_count(gate) > 1);
        openings.entry(thread_id.to_string()).or_default().clone()
    }

    /// TS `#resumeThread`: loads the saved session (`--resume`) unless a query of the thread already runs with the
    /// same settings. A query with other settings is closed and opened again on the session; a running turn refuses.
    async fn resume_thread(&self, thread_id: &str, config: ThreadConfig) -> Result<(), ClaudeFailure> {
        let gate = self.opening(thread_id);
        let _opening = gate.lock().await;
        let mut closed = false;
        {
            let mut state = self.inner.lock();
            if let Some(current) = state.threads.get_mut(thread_id) {
                current.detached = None;
                current.pending_config = None;
                if current.config.same(&config, true) {
                    return Ok(());
                }
                // New instructions or tools wait for background work, which a new process would end.
                let works = current.background_tasks > 0 || current.awaits_result_turn;
                if works && !current.config.same(&config, false) && current.config.can_wait(&config) {
                    current.pending_config = Some(config);
                    return Ok(());
                }
                if current.active_turn.is_some() {
                    return Err(other(source_text("error.provider.claudeTurnActive", &[])));
                }
                if current.config.same(&config, false) {
                    return Ok(());
                }
                tracing::info!(thread_id, reason = "configuration-change", "Restarting a Claude query.");
                closing::close_runtime(&self.inner, &mut state, thread_id, closing::End::Closed, false, "settings changed");
                closed = true;
            }
        }
        if closed { self.reopen_thread(thread_id, config).await } else { self.start_thread(thread_id, config, Opening::Resume).await }
    }

    async fn reopen_thread(&self, thread_id: &str, config: ThreadConfig) -> Result<(), ClaudeFailure> {
        let opened = self.start_thread(thread_id, config.clone(), Opening::Resume).await;
        if opened.is_err() {
            let mut state = self.inner.lock();
            if state.running && !state.threads.contains_key(thread_id) {
                state.released.insert(thread_id.to_string(), config);
            }
        }
        opened
    }

    /// Settings that waited for background work: the chat opens with them before its next turn.
    async fn apply_pending_config(&self, thread_id: &str) -> Result<(), ClaudeFailure> {
        let gate = self.opening(thread_id);
        let _opening = gate.lock().await;
        let config = {
            let mut state = self.inner.lock();
            let Some(runtime) = state.threads.get_mut(thread_id) else { return Ok(()) };
            if runtime.active_turn.is_some() || runtime.background_tasks > 0 || runtime.awaits_result_turn {
                return Ok(());
            }
            let Some(mut config) = runtime.pending_config.take() else { return Ok(()) };
            config.model = runtime.config.model.clone();
            config.effort = runtime.config.effort.clone();
            tracing::info!(thread_id, reason = "configuration-change", "Restarting a Claude query.");
            closing::close_runtime(&self.inner, &mut state, thread_id, closing::End::Closed, false, "settings changed");
            config
        };
        self.reopen_thread(thread_id, config).await
    }

    /// TS `IdleThreadPool.wake`: a thread whose query was released (idle or ended) opens its session again.
    async fn wake(&self, thread_id: &str) -> Result<(), ClaudeFailure> {
        if !self.inner.lock().released.contains_key(thread_id) {
            return Ok(());
        }
        let gate = self.opening(thread_id);
        let _opening = gate.lock().await;
        let released = {
            let state = self.inner.lock();
            if state.threads.contains_key(thread_id) { None } else { state.released.get(thread_id).cloned() }
        };
        match released {
            Some(config) => self.start_thread(thread_id, config, Opening::Resume).await,
            None => Ok(()),
        }
    }

    async fn download_setup_files(&self, thread_id: &str, config: &ThreadConfig, container: bool) -> Result<Vec<PathBuf>, ClaudeFailure> {
        let host = &self.inner.host;
        let user_setup = !config.profile_generation && config.private_temporary_folder().is_none() && host.user_setup();
        let sources = options::setting_sources(config, user_setup);
        let cwd = PathBuf::from(&config.cwd);
        let mut excluded: Vec<PathBuf> = config.excluded_instruction_files.iter().map(|file| cwd.join(file)).collect();
        if !user_setup {
            let own = host.os_home().join(".claude");
            excluded.extend(["CLAUDE.md", "rules"].map(|name| own.join(name)));
        }
        let folders = StartFolders {
            added: options::sdk_directories(config, &sources).iter().map(PathBuf::from).collect(),
            cwd: Some(cwd),
            config_directory: Some(self.inner.config_directory()),
            excluded,
            project: sources.contains(&"project"),
            user: user_setup,
            all_required: container,
        };
        let tell = |message: String| {
            if let Some(agent) = config.agent_id.as_ref().filter(|_| !config.profile_generation) {
                self.inner.emitter.notify("warning", json!({"threadId": thread_id, "agentId": agent, "message": message}));
            }
        };
        cloud_config::prepare(&folders, host.cloud_files(), host.cloud_limits(), &tell).await.map_err(other)
    }

    async fn start_thread(&self, thread_id: &str, config: ThreadConfig, opening: Opening) -> Result<(), ClaudeFailure> {
        self.inner.decide_api_key();
        let lock = self.lock_plan(&config).await?;
        let container = lock.as_ref().is_some_and(|plan| plan.container.is_some());
        let skipped = self.download_setup_files(thread_id, &config, container).await?;
        let plan = self.thread_plan(thread_id, &config, &opening, lock.as_ref()).await;
        let spawn = spawn_plan::plan(&plan.options, &plan.process_env).map_err(other)?;
        if !self.running() {
            return Err(other("Claude Agent SDK is not running."));
        }
        let launch = match lock.as_ref().and_then(|plan| plan.container.clone()) {
            Some(container) => Launch::Container(container),
            None => Launch::Direct,
        };
        let (query, outputs) = Query::start_prepared(spawn, launch, !skipped.is_empty());
        if let Some(file) = plan.mcp_file {
            let query = query.clone();
            tokio::spawn(async move {
                let _ = query.initialization().await;
                drop(file);
            });
        }
        let resume = opening == Opening::Resume;
        if !resume {
            // A new session counts as started only when Claude answers `initialize`. A failed start must not
            // leave a session id that the app saves and resumes later ("No conversation found").
            if let Err(text) = query.initialization().await {
                query.close();
                return Err(other(text));
            }
        }
        let serial = self.inner.serials.fetch_add(1, Ordering::SeqCst);
        let profile_generation = config.profile_generation;
        {
            let mut state = self.inner.lock();
            let prompt_ids = if resume { state.taken_prompts.get(thread_id).cloned() } else { None }.unwrap_or_default();
            if config.persist_session {
                state.taken_prompts.insert(thread_id.to_string(), prompt_ids.clone());
            }
            let runtime = Runtime {
                id: thread_id.to_string(),
                serial,
                first_party_api: plan.first_party_api,
                custom_api_host: plan.custom_api_host,
                usage_counter_id: new_uuid(),
                usage_cost: 0.0,
                resumed_usage: opening.has_history(),
                request_usage: Vec::new(),
                context_request: 0,
                context_limit: context_limit(&plan.process_env),
                compacting: false,
                applied_effort: plan.applied_effort,
                applied_ultracode: plan.ultracode,
                workflow_tools: plan.ultracode,
                applied_fast_mode: None,
                permission_mode: "default".into(),
                fast_mode_disabled_reason: None,
                query: query.clone(),
                active_turn: None,
                idle_since: 0,
                background_tasks: 0,
                background_roster: Vec::new(),
                unreported_tasks: Vec::new(),
                plan: plan::Plan::default(),
                awaits_result_turn: false,
                detached: None,
                unread_results: Vec::new(),
                takes_own_turns: false,
                task_turns: HashMap::new(),
                ended_task_turns: Vec::new(),
                subagent_limit: None,
                pending_config: None,
                last_output_at: now_ms(),
                answered: false,
                prompt_ids,
                next_turn_id: None,
                unread_steers: Vec::new(),
                stream_message_id: None,
                stream_thinking_blocks: Vec::new(),
                slash_commands: ClaudeSessionCommands::default(),
                host_plugins: plan.host_plugins,
                lock_gate: lock.map(|plan| plan.gate),
                command_time: plan.command_time,
                cloud_files_note: (!skipped.is_empty()).then(|| cloud_config::skipped_text(&skipped, Some(Path::new(&config.cwd)))),
                cloud_files_arrived: false,
                _settings_file: plan.settings_file,
                config,
            };
            state.released.remove(thread_id);
            if let Some(earlier) = state.threads.insert(thread_id.to_string(), runtime) {
                closing::log_end(&earlier, "a new process of the chat took its place");
            }
        }
        let inner = self.inner.clone();
        let id = thread_id.to_string();
        tokio::spawn(turn::consume(inner, id.clone(), serial, outputs));
        tokio::spawn(idle_release::watch(self.inner.clone(), id.clone(), serial));
        tokio::spawn(stall::watch(self.inner.clone(), id.clone(), serial));
        if !skipped.is_empty() {
            tokio::spawn(idle_release::watch_cloud_files(self.inner.clone(), id.clone(), serial, skipped));
        }
        if !profile_generation {
            let inner = self.inner.clone();
            tokio::spawn(async move {
                let Ok(Ok(response)) = tokio::time::timeout(COMMAND_PROBE_TIMEOUT, query.initialization()).await else { return };
                let mut state = inner.lock();
                let Some(runtime) = state.threads.get_mut(&id).filter(|runtime| runtime.serial == serial) else { return };
                runtime.slash_commands.fold_initialization(&response);
                turn::publish_slash_commands(&inner.emitter, runtime);
            });
        }
        Ok(())
    }

    /// TS `#withWorkflowTools`: only the start of a process gives it the tools of Ultracode, so a chat that changes to this
    /// effort opens its session again.
    async fn open_for_ultracode(&self, thread_id: &str, effort: Option<&str>) -> Result<(), ClaudeFailure> {
        let restart = |state: &State| {
            let runtime = state.threads.get(thread_id)?;
            let mut config = runtime.config.clone();
            config.effort = effort.map(str::to_string).or(config.effort);
            let idle = runtime.active_turn.is_none() && runtime.background_tasks == 0 && !runtime.awaits_result_turn;
            let restarts = idle && !runtime.workflow_tools && config.persist_session && Inner::uses_ultracode(state, &config);
            let prompted = || runtime.prompt_ids.lock().is_ok_and(|ids| !ids.set.is_empty());
            restarts.then(|| (config, runtime.resumed_usage || runtime.answered || prompted()))
        };
        if restart(&self.inner.lock()).is_none() {
            return Ok(());
        }
        let gate = self.opening(thread_id);
        let _opening = gate.lock().await;
        let restart = {
            let mut state = self.inner.lock();
            let restart = restart(&state);
            if restart.is_some() {
                tracing::info!(thread_id, reason = "ultracode", "Restarting a Claude query.");
                closing::close_runtime(&self.inner, &mut state, thread_id, closing::End::Closed, true, "ultracode");
            }
            restart
        };
        match restart {
            Some((config, resume)) => self.start_thread(thread_id, config, if resume { Opening::Resume } else { Opening::New }).await,
            None => Ok(()),
        }
    }

    /// Gives the model of a new turn to the process of the chat; true when it was another one.
    async fn change_model(&self, thread_id: &str, requested: Option<&str>) -> Result<bool, ClaudeFailure> {
        let (query, change) = {
            let mut state = self.inner.lock();
            let change = requested.map(|model| (model, Inner::sdk_model(&state, model)));
            let runtime = state.threads.get_mut(thread_id).ok_or_else(|| unknown_thread(thread_id))?;
            if let Some(turn) = &runtime.active_turn {
                return Err(turn_active_error(turn));
            }
            runtime.context_request += 1;
            (runtime.query.clone(), change.filter(|(model, _)| Some(*model) != runtime.config.model.as_deref()))
        };
        let Some((model, sdk_model)) = change else { return Ok(false) };
        query.control(json!({"subtype": "set_model", "model": sdk_model}), Duration::from_secs(60)).await.map_err(|failure| {
            match turn::limit_refusal(&failure) {
                Some(refusal) => ClaudeFailure::ModelLimited(refusal),
                None => other(failure),
            }
        })?;
        if let Some(runtime) = self.inner.lock().threads.get_mut(thread_id) {
            runtime.config.model = Some(model.to_string());
        }
        Ok(true)
    }

    async fn open_turn(&self, thread_id: &str, params: &Value) -> Result<Value, ClaudeFailure> {
        let inner = &self.inner;
        let requested_model = options::str_param(params, "model").filter(|model| !model.is_empty());
        let requested_effort = options::str_param(params, "effort");
        let model_changed = self.change_model(thread_id, requested_model).await?;
        self.open_for_ultracode(thread_id, requested_effort).await?;
        let (query, effort_change, fast_change, permission_change, one_shot) = {
            let state = inner.lock();
            let runtime = state.threads.get(thread_id).ok_or_else(|| unknown_thread(thread_id))?;
            let mut config = runtime.config.clone();
            config.effort = requested_effort.map(str::to_string).or(config.effort);
            let applied = Inner::resolve_effort(&state, config.model.as_deref(), config.effort.as_deref());
            let ultracode = runtime.workflow_tools && Inner::uses_ultracode(&state, &config);
            let effort_changed = match &applied {
                Some(applied) => model_changed || Some(applied) != runtime.applied_effort.as_ref(),
                None => runtime.applied_effort.is_some(),
            };
            let effort_change = (effort_changed || ultracode != runtime.applied_ultracode).then(|| {
                let mut settings = Map::new();
                if effort_changed {
                    settings.insert("effortLevel".into(), applied.clone().map_or(Value::Null, Value::String));
                }
                if ultracode || runtime.applied_ultracode {
                    settings.insert("ultracode".into(), json!(ultracode));
                }
                (Value::Object(settings), applied.clone(), ultracode)
            });
            let fast_change = params
                .as_object()
                .filter(|p| p.contains_key("serviceTier"))
                .map(|p| p.get("serviceTier") == Some(&json!(CLAUDE_FAST_SERVICE_TIER)))
                .filter(|fast| Some(*fast) != runtime.applied_fast_mode);
            let permission_change = options::str_param(params, "permissionMode")
                .filter(|mode| matches!(*mode, "plan" | "default"))
                .filter(|mode| *mode != runtime.permission_mode)
                .map(str::to_string);
            (runtime.query.clone(), effort_change, fast_change, permission_change, config.profile_generation)
        };
        if let Some((settings, applied, ultracode)) = effort_change {
            query.control(json!({"subtype": "apply_flag_settings", "settings": settings}), Duration::from_secs(60)).await.map_err(other)?;
            if let Some(runtime) = inner.lock().threads.get_mut(thread_id) {
                runtime.applied_effort = applied;
                runtime.applied_ultracode = ultracode;
            }
        }
        if let Some(effort) = requested_effort.filter(|effort| !effort.is_empty())
            && let Some(runtime) = inner.lock().threads.get_mut(thread_id)
        {
            runtime.config.effort = Some(effort.to_string());
        }
        if let Some(fast) = fast_change {
            query.control(json!({"subtype": "apply_flag_settings", "settings": {"fastMode": fast}}), Duration::from_secs(60)).await.map_err(other)?;
            if let Some(runtime) = inner.lock().threads.get_mut(thread_id) {
                runtime.applied_fast_mode = Some(fast);
            }
        }
        if let Some(mode) = permission_change {
            query.control(json!({"subtype": "set_permission_mode", "mode": mode}), Duration::from_secs(60)).await.map_err(other)?;
            if let Some(runtime) = inner.lock().threads.get_mut(thread_id) {
                runtime.permission_mode = mode;
            }
        }
        let pictures = if one_shot { read_input_images(params).await? } else { Vec::new() };
        let mut state = inner.lock();
        let state = &mut *state;
        let runtime = state.threads.get_mut(thread_id).ok_or_else(|| unknown_thread(thread_id))?;
        let client_id = options::str_param(params, "clientUserMessageId");
        let requested_turn_id = options::str_param(params, "clientTurnId").or(client_id).map(str::to_string);
        let turn_id = prompt_uuid(&runtime.prompt_ids, requested_turn_id.as_deref());
        let text = read_input_text(params);
        if let Some(turn) = &runtime.active_turn {
            return Err(turn_active_error(turn));
        }
        turn::begin_turn(&inner.emitter, runtime, &turn_id, false);
        if let Some(note) = runtime.cloud_files_note.take() {
            inner.emitter.notify("warning", json!({"threadId": thread_id, "turnId": turn_id, "message": note}));
        }
        let mut context = state.turn_context.take(thread_id, text.starts_with('/'), &process_redactor());
        if !text.starts_with('/') {
            let lost = stopped_work::take(&runtime.config, &inner.config_directory(), thread_id);
            if !lost.is_empty() {
                closing::tell_user(&inner.emitter, thread_id, runtime.config.agent_id.as_deref(), &turn_id, &lost);
                context.push(closing::lost_work_note(&lost));
            }
        }
        take_prompt(&runtime.prompt_ids, &turn_id);
        let content = if context.is_empty() && pictures.is_empty() {
            json!(text)
        } else {
            let texts = context.iter().map(String::as_str).chain([text.as_str()]);
            texts.map(|text| json!({"type": "text", "text": text})).chain(pictures).collect()
        };
        let message = json!({
            "type": "user",
            "message": {"role": "user", "content": content},
            "parent_tool_use_id": null,
            "uuid": turn_id,
            "session_id": thread_id,
        });
        if let Some(turn) = runtime.active_turn.as_mut() {
            turn.prompt = Some(Prompt { requested_id: requested_turn_id, message: message.clone(), retries: 0 });
            turn.message_ids.insert(turn_id.clone());
        }
        runtime.query.push(message).map_err(other)?;
        Ok(json!({"turn": {"id": turn_id, "status": "inProgress"}}))
    }

    fn open_compaction(&self, thread_id: &str) -> Result<(), ClaudeFailure> {
        let mut state = self.inner.lock();
        let runtime = state.threads.get_mut(thread_id).ok_or_else(|| unknown_thread(thread_id))?;
        if let Some(turn) = &runtime.active_turn {
            return Err(turn_active_error(turn));
        }
        runtime.context_request += 1;
        let turn_id = new_uuid();
        turn::begin_turn(&self.inner.emitter, runtime, &turn_id, false);
        take_prompt(&runtime.prompt_ids, &turn_id);
        if let Some(turn) = runtime.active_turn.as_mut() {
            turn.message_ids.insert(turn_id.clone());
            turn.compaction_request = true;
        }
        runtime
            .query
            .push(json!({
                "type": "user",
                "message": {"role": "user", "content": CLAUDE_COMPACT_COMMAND},
                "parent_tool_use_id": null,
                "uuid": turn_id,
                "session_id": thread_id,
            }))
            .map_err(other)
    }

    /// A message in plan mode joins the running turn: Claude plans from here on, as after a change of the mode in its
    /// own terminal.
    async fn plan_running_turn(&self, params: &Value) -> Result<(), ClaudeFailure> {
        if options::str_param(params, "permissionMode") != Some("plan") {
            return Ok(());
        }
        let thread_id = options::str_param(params, "threadId").ok_or_else(|| other("threadId is required."))?;
        let query = {
            let state = self.inner.lock();
            state.threads.get(thread_id).filter(|r| r.active_turn.is_some() && r.permission_mode != "plan").map(|r| r.query.clone())
        };
        let Some(query) = query else { return Ok(()) };
        query.control(json!({"subtype": "set_permission_mode", "mode": "plan"}), Duration::from_secs(60)).await.map_err(other)?;
        if let Some(runtime) = self.inner.lock().threads.get_mut(thread_id) {
            runtime.permission_mode = "plan".into();
        }
        Ok(())
    }

    fn steer_turn(&self, params: &Value) -> Result<Value, ClaudeFailure> {
        let thread_id = options::str_param(params, "threadId").ok_or_else(|| other("threadId is required."))?;
        let expected = options::str_param(params, "expectedTurnId").ok_or_else(|| other("expectedTurnId is required."))?;
        let mut state = self.inner.lock();
        let Some(runtime) = state.threads.get_mut(thread_id).filter(|r| r.active_turn.as_ref().is_some_and(|t| t.id == expected)) else {
            return Err(other(source_text("error.backend.steerTurnChanged", &[])));
        };
        let client_id = options::str_param(params, "clientUserMessageId");
        let message_id = prompt_uuid(&runtime.prompt_ids, client_id);
        take_prompt(&runtime.prompt_ids, &message_id);
        runtime.takes_own_turns = true;
        let Some(turn) = runtime.active_turn.as_mut() else { return Err(other(source_text("error.backend.steerTurnChanged", &[]))) };
        turn.message_ids.insert(message_id.clone());
        let turn_id = turn.id.clone();
        let waits = params.get("waitsForRunningTools") == Some(&Value::Bool(true));
        let stops = !waits && !turn.tool_calls.is_empty() && turn.person_requests == 0;
        if stops {
            turn.untaken_steer_ids.insert(message_id.clone());
        }
        if let Some(client_id) = client_id {
            runtime.unread_steers.retain(|(id, _, _)| *id != message_id);
            runtime.unread_steers.push((message_id.clone(), client_id.to_string(), turn_id.clone()));
        }
        let mut message = json!({
            "type": "user",
            "message": {"role": "user", "content": read_input_text(params)},
            "parent_tool_use_id": null,
            "uuid": message_id,
            "session_id": thread_id,
        });
        if stops {
            message["priority"] = json!("now");
        }
        runtime.query.push(message).map_err(other)?;
        Ok(json!({"turnId": turn_id}))
    }

    /// The thread whose cards hold this task, its query (`None` after an idle release) and folder.
    fn thread_of_task(&self, task_id: &str) -> Option<(String, Option<Arc<query::Query>>, Option<String>)> {
        let state = self.inner.lock();
        let subagent = state.subagent_cards.iter().find(|(_, cards)| cards.has_task(task_id)).map(|(id, _)| id);
        // A background command has no card: it is in the list of processes of its chat.
        let command = || state.processes.iter().find(|(_, processes)| processes.has_task(task_id)).map(|(id, _)| id);
        let thread_id = subagent.or_else(command)?.clone();
        let runtime = state.threads.get(&thread_id);
        let config = runtime.map(|runtime| &runtime.config).or_else(|| state.released.get(&thread_id))?;
        let cwd = config.cwd.clone();
        Some((thread_id, runtime.map(|runtime| runtime.query.clone()), Some(cwd)))
    }

    /// Ends every chat of a deleted agent. Their background commands end with the CLI process, which otherwise
    /// runs on until the app quits.
    fn close_agent(&self, agent_id: &str) {
        let of_agent = |config: &ThreadConfig| config.agent_id.as_deref() == Some(agent_id);
        let mut state = self.inner.lock();
        let open = state.threads.iter().map(|(id, runtime)| (id, &runtime.config));
        let ids: Vec<String> = open.chain(&state.released).filter(|(_, config)| of_agent(config)).map(|(id, _)| id.clone()).collect();
        for id in ids {
            closing::release_thread(&self.inner, &mut state, &id, false);
        }
        stopped_work::forget_agent(agent_id);
    }

    /// `stop_task` of the CLI for each task: only that subagent (and what it runs) stops. The turn and the other
    /// subagents go on. The card ends when the CLI reports the end of the task.
    async fn stop_subagents(&self, params: &Value) -> Result<Value, ClaudeFailure> {
        let ids: Vec<String> = params
            .get("taskIds")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).filter(|id| subagent_transcript::is_task_id(id)).map(str::to_string).collect())
            .unwrap_or_default();
        let mut stopped = Vec::new();
        let mut first_failure = None;
        for id in &ids {
            let Some((_, Some(query), _)) = self.thread_of_task(id) else { continue };
            match query.control(json!({"subtype": "stop_task", "task_id": id}), Duration::from_secs(15)).await {
                Ok(_) => stopped.push(id.clone()),
                Err(failure) => first_failure = first_failure.or(Some(failure)),
            }
        }
        match first_failure {
            Some(failure) if stopped.is_empty() => Err(other(failure)),
            _ => Ok(json!({ "stopped": stopped })),
        }
    }

    async fn subagent_transcript(&self, params: &Value) -> Result<Value, ClaudeFailure> {
        let task_id = options::str_param(params, "taskId").ok_or_else(|| other("taskId is required."))?.to_string();
        let known = self.thread_of_task(&task_id);
        let config = self.inner.config_directory();
        tokio::task::spawn_blocking(move || {
            let session = known.and_then(|(thread_id, _, cwd)| {
                crate::history_scan::find_transcript(&thread_id, cwd.as_deref(), Some(&config), None)
            });
            let file = session
                .and_then(|session| subagent_transcript::path_of(&session, &task_id))
                .or_else(|| subagent_transcript::find(&config, &task_id))
                .ok_or_else(|| "The saved chat of this subagent was not found.".to_string())?;
            subagent_transcript::read(&file).map_err(|error| format!("The transcript of this subagent is not saved ({error})."))
        })
        .await
        .map_err(|error| other(error.to_string()))?
        .map_err(other)
    }

    async fn interrupt_turn(&self, params: &Value) -> Result<Value, ClaudeFailure> {
        let thread_id = options::str_param(params, "threadId").ok_or_else(|| other("threadId is required."))?.to_string();
        let turn_id = options::str_param(params, "turnId").map(str::to_string);
        let not_running = if turn_id.is_none() { json!({}) } else { json!({"turnActive": false}) };
        let (query, stopped, serial) = {
            let mut state = self.inner.lock();
            if state.released.contains_key(&thread_id) && !state.threads.contains_key(&thread_id) {
                return Ok(not_running);
            }
            let runtime = state.threads.get_mut(&thread_id).ok_or_else(|| unknown_thread(&thread_id))?;
            let stopped = match runtime.active_turn.as_mut() {
                Some(turn) if Some(&turn.id) == turn_id.as_ref() => {
                    turn.stop_requested = true;
                    Some(turn.id.clone())
                }
                Some(turn) => {
                    turn.stop_sent = true;
                    None
                }
                None => None,
            };
            (runtime.query.clone(), stopped, runtime.serial)
        };
        if let Some(stopped) = &stopped {
            turn::close_if_stop_ignored(self.inner.clone(), thread_id.clone(), serial, stopped.clone());
        }
        if let Err(failure) = query.interrupt(params.get("keepsBackgroundWork") == Some(&json!(true))).await {
            let state = self.inner.lock();
            let gone = match &stopped {
                Some(stopped) => state
                    .threads
                    .get(&thread_id)
                    .is_none_or(|runtime| runtime.serial != serial || runtime.active_turn.as_ref().is_none_or(|turn| &turn.id != stopped)),
                None => turn_id.is_some(),
            };
            if !gone {
                return Err(other(failure));
            }
        }
        Ok(if stopped.is_some() { json!({}) } else { not_running })
    }
}

pub(crate) fn turn_active_error(turn: &ActiveTurn) -> ClaudeFailure {
    if turn.unprompted { ClaudeFailure::TurnActive } else { other("The Claude thread already has an active turn.") }
}

fn unknown_thread(thread_id: &str) -> ClaudeFailure {
    other(format!("Unknown Claude thread: {thread_id}"))
}

const PICTURE_TYPES: [(&str, &str); 5] =
    [("png", "image/png"), ("jpg", "image/jpeg"), ("jpeg", "image/jpeg"), ("gif", "image/gif"), ("webp", "image/webp")];

/// `readInputImages(params)`: a one-shot turn has no tool that reads a picture, so its message has them.
async fn read_input_images(params: &Value) -> Result<Vec<Value>, ClaudeFailure> {
    let items = params.get("input").and_then(Value::as_array).into_iter().flatten();
    let paths = items.filter(|item| item["type"] == "localImage").filter_map(|item| item["path"].as_str());
    let mut pictures = Vec::new();
    for path in paths {
        let extension = Path::new(path).extension().unwrap_or_default().to_string_lossy().to_lowercase();
        let Some((_, media_type)) = PICTURE_TYPES.iter().find(|(known, _)| *known == extension) else {
            return Err(other(source_text("error.workflow.modelImageType", &[])));
        };
        let data = STANDARD.encode(tokio::fs::read(path).await.map_err(|error| other(error.to_string()))?);
        pictures.push(json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}}));
    }
    Ok(pictures)
}

pub(crate) fn read_input_text(params: &Value) -> String {
    let Some(items) = params.get("input").and_then(Value::as_array) else { return String::new() };
    items
        .iter()
        .filter(|item| item.get("type") == Some(&json!("text")))
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}
