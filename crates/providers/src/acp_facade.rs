//! The core of the ACP facade in Rust: an [`AcpClient`] plus the turn mapper and the callbacks, giving
//! the Codex-style stream the app expects (`thread/start`, `turn/start`, `turn/interrupt`, events and
//! approval requests). It is the Rust counterpart of the turn path of `AcpAgentClient`
//! (`src/backend/acp-client.ts`).
//!
//! Done here: new thread, prompt turn with all mapped events, interrupt, permission requests and questions
//! (`asks.rs`; the app answers with [`AcpFacade::respond`]), ordering of updates and the prompt answer,
//! model discovery (probe session, effort sweep, `model/list`), resume/load of stored sessions and
//! their history (`thread/read`), MCP servers handed to sessions, steering (by prompt, or by the
//! agent's steering extension), and the stall clock of a turn.
//! Also here: sign-in state and `account/read` (`apply.rs` holds the config writes), config writes
//! (model/effort on open and on each turn, session settings), slash command announcements, images and
//! attached files in prompts, and the app's own MCP bridge (servers handed in, bridge tool calls
//! allowed without a card).
//! Conformance: `tests/acp_facade.rs` replays `tests/fixtures/acp-updates.cases.json` through a live
//! facade against a scripted in-process agent; `tests/acp_session.rs` replays the TS client's wire
//! traces (`tests/fixtures/ts-session-*.jsonl`) for discovery, resume, history, MCP, steering, stall.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::acp::{AcpClient, AcpEvent, Reply, await_reply};
use crate::acp_callbacks::{PermissionContext, approval_accepted, approval_request, permission_outcome};
use crate::acp_config::{
    AcpModel, EFFORT_CATEGORIES, Reasoning, model_with_efforts,
    models_from_session_setup, reasoning_from_config, sweep_plan,
};
use crate::acp_flavor::{
    Flavor, FlavorError, RequestError, flavor_flag, flavor_value, is_timeout_retry, mcp_server_failure, no_models_after_retry,
    prompt_run, reply_event, retry_notice, session_not_found, still_starting, text,
};
use crate::acp_history::{Fragment, HistoryReplay, assemble_turns};
use crate::acp_failure::is_authentication_error;
use crate::acp_flavor::sign_in_unusable;
use crate::acp_gemini::{self, GeminiOptions, TurnFacts};
use crate::acp_prompt::{MEDIA_BASE64_BYTES, PromptMedia, prompt_blocks};
use crate::acp_steering::{is_release_since, session_steers, steer_outcome, steer_request};
use crate::acp_turn::{Notification, TurnMapper, TurnOptions};
use crate::codex::ClientError;
use crate::grok_account;
use crate::rpc::RpcError;

mod apply;
mod asks;
mod background;
mod helper_sessions;
mod left_out;
mod lifecycle;
mod lost_prompt;
mod restore;
mod stale;
mod tool_lists;
mod wake;

pub use lifecycle::{RunCommand, SESSION_ID_ARGUMENT};
pub use tool_lists::ToolLists;

/// `steerByPromptSince` of the Antigravity CLI.
const ANTIGRAVITY_STEERS_SINCE: [u64; 3] = [1, 5, 0];
/// `ACP_STEER_ANSWER_MS`: how long the agent can refuse a message in a running turn.
const STEER_ANSWER_WAIT: Duration = Duration::from_secs(3);
/// Default time without any agent message before a turn is ended (`ACP_TURN_STALL_MS`).
const DEFAULT_TURN_STALL: Duration = Duration::from_secs(5 * 60);
/// `ACP_MODEL_RETRY_GRACE` for flavors that report model retries.
const MODEL_RETRY_GRACE: f64 = 1.2;
const DISCOVERY_RETURN: Duration = Duration::from_millis(250);
const SWEEP_BUDGET: Duration = Duration::from_millis(5_000);
const SWEEP_REQUEST: Duration = Duration::from_millis(1_000);
const SWEEP_CLEANUP: Duration = Duration::from_millis(1_000);
const PROBE_START_RETRY: Duration = Duration::from_millis(1_000);
const STEER_FIRST_UPDATE_WAIT: Duration = Duration::from_secs(10);
/// `ACP_SESSION_PROCESS_START_TIMEOUT_MS`.
const SESSION_PROCESS_START: Duration = Duration::from_secs(180);
/// `String(error)` of the error the ACP SDK fails open requests with when its connection closes.
/// `STOPPED_SESSION_PROMPTS_LIMIT`.
const STOPPED_SESSION_PROMPTS_LIMIT: usize = 200;

/// What a stopped provider process had sent of the instructions of a session (`instructionsSent`, `contextUsed` is
/// not kept, `promptsSinceInstructions`).
type StoppedPrompts = (Option<String>, u32);

/// `stoppedSessionPrompts`: one per process of the app, oldest first, keyed by provider, label and session.
static STOPPED_SESSION_PROMPTS: Mutex<Vec<(String, StoppedPrompts)>> = Mutex::new(Vec::new());

const ACP_CONNECTION_CLOSED: &str = "Error: ACP connection closed";

/// An MCP server of a session did not start in the agent: `{threadId, name, reason}`, for the app's adapter.
pub const MCP_SERVER_FAILED_METHOD: &str = "codebot/mcpServerFailed";

/// Settings of one facade.
#[derive(Debug, Clone)]
pub struct FacadeOptions {
    /// Folder of the model discovery probe session (`discoveryCwd`).
    pub discovery_cwd: String,
    /// Silence limit of a turn; `None` uses the flavor's limit, then five minutes.
    pub turn_stall: Option<Duration>,
    /// `mcpServers` for new, resumed and loaded sessions, already in ACP form
    /// (see [`crate::acp_mcp::acp_mcp_servers`], plus the app's own bridge servers).
    pub mcp_servers: Vec<Value>,
    /// The agent may offer the steering extension (`_session/steering`); custom agents do.
    pub steer_extension: bool,
    /// Time allowed for model discovery (`requestTimeoutMs`).
    pub discovery_timeout: Duration,
    /// `firstUpdateMs`: the longest wait for the first sign of work of a prompt.
    pub first_update: Duration,
    /// Name shown for the provider.
    pub label: String,
    /// The provider id in `account/read` (`account.type`).
    pub provider: String,
    /// An agent without models is still usable (`allowNoModels`). Default true here; the app host sends the real value.
    pub allow_no_models: bool,
    /// An agent that lists no models is signed out (`noModelsWhenSignedOut`).
    pub no_models_when_signed_out: bool,
    /// The text of the sign-in failure (`signInMessage`).
    pub sign_in_message: String,
    /// `account/read` answer details, `{email, planType}` (the TS `readAccount`).
    pub account: Option<Value>,
    /// `authenticate` with this method after `initialize` when the agent lists it (Gemini API key).
    pub authenticate: Option<String>,
    /// The person pays for each request (an API key), and not with a plan: `account/read` says so.
    pub pays_per_use: bool,
    /// Flavor values that differ from the flavor's own (tests with a changed TS flavor object).
    pub flavor_overrides: Vec<(String, Value)>,
    /// Emit `codebot/historyTurn` (the finished turn's items) before each `turn/completed`, so the app can
    /// persist the turn (`history.append` of the TS client).
    pub record_history: bool,
    /// `ACP_SESSION_IDLE_RELEASE_MS`: an idle thread is released (its session closed, reopened on the next use) after this.
    pub idle_release: Duration,
    /// `ACP_IDLE_SESSION_LIMIT`: idle threads kept open beyond the timer; the older ones are released when a thread turns idle.
    pub idle_limit: usize,
    /// `requestTimeoutMs`: the longest a usage read (`readUsageText`) may take.
    pub request_timeout: Duration,
    /// The flavor's `sessionMeta`, sent as `_meta` with the private usage session.
    pub session_meta: Option<Value>,
    pub background_poll: Duration,
    pub background_quiet: Duration,
    pub background_watch: Duration,
    pub stop_grace: Duration,
    pub lost_turns_command: Option<RunCommand>,
    /// `readAccount`, `readRateLimits` and `steer` of the built-in Grok provider ([`crate::grok_account`]).
    pub grok: bool,
    /// The options of the built-in Gemini provider.
    pub gemini: Option<GeminiOptions>,
    /// `readRateLimits` of the built-in Cursor provider, with the sign-in of the Cursor CLI.
    pub cursor: Option<crate::cursor_usage::CursorAccount>,
    /// `savedKeyRefusedMessage`: the text of a refused sign-in when a saved key is used.
    pub key_refused_message: Option<String>,
    /// `readRateLimits` and `savedSignInCheck` of the built-in Kimi provider.
    pub kimi: Option<crate::kimi::KimiAccount>,
    /// `readRateLimits` and the `turnFailure` key checks of the built-in OpenCode provider.
    pub opencode: Option<crate::opencode_usage::OpenCodeAccount>,
    /// `profileGeneration`: a client for tool-less profile turns; it cancels every permission request.
    pub profile_generation: bool,
    /// `mediaGeneration`: a profile client whose turns make a picture or a video; it allows only the tools for that.
    pub media_generation: bool,
    /// `confine`: the agent process runs in a sandbox, so its commands and the app's own tools need no card.
    pub confined: bool,
    /// `additionalModels` (Cline): models that the agent serves but does not list, added after the listed ones.
    pub additional_models: Option<crate::cline_models::ClineModels>,
    /// `encodesModelIds` (Cline): the model ids go to the app in the `encodedModelId` form.
    pub encodes_model_ids: bool,
    /// `requireHermesProvider`: an agent whose only sign-in methods have this id is signed out.
    pub signed_out_when_only_method: Option<String>,
    /// The models that another process of this agent listed: the start then opens no probe session (`#startSessionProcess`).
    pub known_models: Option<Vec<AcpModel>>,
    /// `sessionProcesses`: the process serves one chat, so it can start again for that chat.
    pub one_chat: bool,
    /// When the agent read the tools of the app's own MCP bridge.
    pub tool_lists: Option<ToolLists>,
    /// `OPENCODE_REMOTE_ACP_FLAVOR`: the agent is the in-process client of an OpenCode server
    /// ([`crate::opencode_remote`]); its own failures come first in `turnFailure`.
    pub opencode_remote: bool,
}

impl Default for FacadeOptions {
    fn default() -> Self {
        Self {
            discovery_cwd: ".".into(),
            turn_stall: None,
            mcp_servers: Vec::new(),
            steer_extension: true,
            discovery_timeout: Duration::from_secs(30),
            first_update: Duration::from_secs(3 * 60),
            label: String::new(),
            provider: "acp".into(),
            allow_no_models: true,
            no_models_when_signed_out: false,
            sign_in_message: String::new(),
            account: None,
            authenticate: None,
            pays_per_use: false,
            flavor_overrides: Vec::new(),
            record_history: false,
            idle_release: Duration::from_secs(5 * 60),
            idle_limit: 1,
            request_timeout: Duration::from_secs(30),
            session_meta: None,
            background_poll: Duration::from_secs(2),
            background_quiet: Duration::from_secs(15),
            background_watch: Duration::from_secs(30 * 60),
            stop_grace: Duration::from_secs(10),
            lost_turns_command: None,
            grok: false,
            gemini: None,
            cursor: None,
            key_refused_message: None,
            kimi: None,
            opencode: None,
            profile_generation: false,
            media_generation: false,
            confined: false,
            additional_models: None,
            encodes_model_ids: false,
            signed_out_when_only_method: None,
            known_models: None,
            one_chat: false,
            tool_lists: None,
            opencode_remote: false,
        }
    }
}

/// What a thread needs to be opened.
#[derive(Debug, Clone, Default)]
pub struct OpenParams {
    pub cwd: String,
    /// `runtimeWorkspaceRoots`.
    pub workspace_roots: Vec<String>,
    pub workspace_roots_given: bool,
    /// Model and effort of the thread (config writes after the session opened).
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `dynamicTools`: the app's own tool namespaces (names decide which permission cards are skipped).
    pub dynamic_tools: Vec<Value>,
    /// MCP servers in ACP form for this thread, instead of [`FacadeOptions::mcp_servers`].
    pub mcp_servers: Option<Vec<Value>>,
    /// `leftOutMcpServers`: the servers that stopped a turn, with that turn.
    pub left_out: Vec<(Value, String)>,
    /// The app's own MCP bridge servers (`{type:"http", name, url, headers}`), sent after the other servers.
    pub bridge_servers: Vec<Value>,
    /// `developerInstructions`: sent in front of a prompt (see `acp_context`).
    pub developer_instructions: Option<String>,
    /// `computerUse === false`: a held thread opened with the other value is closed and opened again.
    pub computer_use_off: bool,
    /// `ephemeral`: no chat uses the thread after this.
    pub throwaway: bool,
}

/// What a turn needs besides its prompt blocks.
#[derive(Debug, Clone, Default)]
pub struct TurnParams {
    pub blocks: Value,
    /// `input` items to turn into `blocks` after the settings were written (a file that cannot be read then
    /// fails the turn after the settings update, like the TS client).
    pub input: Option<Vec<Value>>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `sessionSettings`: config id to value.
    pub session_settings: Option<serde_json::Map<String, Value>>,
    pub answer_optional: bool,
    /// `clientTurnId` or `clientUserMessageId`.
    pub turn_id: Option<String>,
    /// `codebotOpenCode`: what the OpenCode `turnFailure` reads from the app (custom endpoint, saved keys).
    pub opencode: Option<crate::acp_opencode::OpenCodeTurnFacts>,
    /// `wakeAfterCommands`: the turn does not wait for its background commands; their end starts a new turn.
    pub wake_after_commands: bool,
}

/// What the app receives.
#[derive(Debug, Clone, PartialEq)]
pub enum FacadeEvent {
    Notification(Notification),
    /// A question for the user. Answer with [`AcpFacade::respond`] using `id`.
    Request { id: String, method: String, params: Value },
    /// The agent does not wait for the answer of a [`FacadeEvent::Request`] any more.
    RequestCancelled { id: String, provider_stopped_waiting: bool },
    Diagnostic(String),
    /// The agent ended. `by_client`: the client ended it itself or gave up on it (`#endAgentProcess`, a refused
    /// sign-in), where the TS client emits a plain `Error` and not an `AgentProcessExitError`.
    Exit { message: String, detail: Option<String>, by_client: bool },
}

struct Thread {
    cwd: String,
    config_options: Vec<Value>,
    context_used: Option<f64>,
    mapper: Option<TurnMapper>,
    /// When the agent last sent anything for this thread (`lastActivityAt`).
    last_activity: Instant,
    /// Notes in a row about a model request that timed out (`modelRetries`): only the first is a sign of life.
    model_retries: u32,
    /// Open questions for the user (`waitingOnUser`).
    waiting: usize,
    /// Answers of steering prompts still to come.
    steer_replies: VecDeque<(u64, Reply)>,
    /// The model the session runs now (`currentModelId`).
    current_model: Option<String>,
    /// Config ids whose last write failed (`setsConfigOnlyOnChange` flavors write them again).
    unconfirmed: HashSet<String>,
    /// `dynamicTools` of the thread.
    dynamic_tools: Vec<Value>,
    workspace_roots: Vec<String>,
    /// A turn is being prepared (config writes), no other turn may start.
    opening: bool,
    /// Tool calls of the app's own MCP bridge that run now (`codebotToolCalls`).
    bridge_calls: usize,
    /// Developer instructions and how far they were sent (`developerInstructions`, `instructionsSent`).
    instructions: crate::acp_context::Instructions,
    computer_use_off: bool,
    /// `startedAt` (seconds) of the running turn.
    started_at: f64,
    /// How the thread was opened (without model and effort): what a release keeps to open it again.
    open: OpenParams,
    /// `idleSince`: order in which threads turned idle (0 = never used since it was opened).
    idle_since: u64,
    /// `idleRelease`: the timer that releases the thread when it stays idle.
    idle_timer: Option<tokio::task::AbortHandle>,
    shown_ids: HashSet<String>,
    shown_tail: crate::acp_background::ShownTail,
    background_until: Option<Instant>,
    background_updated_at: Option<Value>,
    background_skip_until: Option<Instant>,
    background_replay: Option<tokio::sync::watch::Receiver<bool>>,
    needs_resume: bool,
    abandoned_turn: bool,
    open_prompts: usize,
    turn_serial: u64,
    /// `unlistedOverrides`: the config values that an unlisted model changed, to set back for a listed model.
    unlisted_overrides: Vec<(String, Value)>,
    /// `customEndpoint(currentModelId)?.stallMs`: the silence limit of the running turn's custom endpoint model.
    endpoint_stall: Option<Duration>,
    /// The model ids of the custom endpoints (`endpointModels`): the limit follows the session's current model.
    endpoint_models: Vec<String>,
    after_prompt: wake::AfterPrompt,
    sent: tool_lists::Sent,
}

/// A thread released while idle (`IdleThreadPool` snapshot): enough to open the session again.
struct Released {
    open: OpenParams,
    sent: Option<String>,
    context_used: Option<f64>,
    prompts_since: u32,
}

struct Replay {
    state: HistoryReplay,
    fragments: Vec<Fragment>,
}

struct Inner {
    client: AcpClient,
    flavor: Flavor,
    label: String,
    options: FacadeOptions,
    initialization: Mutex<Option<Value>>,
    models: Mutex<Vec<AcpModel>>,
    /// Efforts the agent reported per model id (`answeredEfforts`).
    answered_efforts: Mutex<HashMap<String, Reasoning>>,
    threads: Mutex<HashMap<String, Arc<Mutex<Thread>>>>,
    /// Threads the app closed during a turn (`#threads.close` keeps the thread object): the turn still ends when its
    /// prompt ends, or when the client stops.
    detached: Mutex<Vec<(String, Arc<Mutex<Thread>>)>>,
    replays: Mutex<HashMap<String, Replay>>,
    contexts: Mutex<crate::acp_context::TurnContext>,
    redactor: crate::acp_context::Redactor,
    pending: Mutex<HashMap<String, asks::Pending>>,
    signed_in: Mutex<bool>,
    account: Mutex<Option<Value>>,
    /// State shared by the config writes of all threads (`AcpConfiguration` fields).
    config: Mutex<apply::SharedConfig>,
    out: Mutex<Option<mpsc::UnboundedSender<FacadeEvent>>>,
    closed: tokio_util::sync::CancellationToken,
    barrier: mpsc::UnboundedSender<oneshot::Sender<()>>,
    next_request: AtomicU64,
    /// `#lastTurnStartedAt`: turn start times rise by at least a millisecond.
    last_turn_started: Mutex<f64>,
    /// `#promptAnswered`: this process answered a prompt, so a new process can help when it refuses the next one.
    prompt_answered: std::sync::atomic::AtomicBool,
    sign_in_lost: std::sync::atomic::AtomicBool,
    /// Session of `readUsageText` (`#privateSession`) and the answer text it collects (`#privateAnswer`).
    private_session: Mutex<Option<String>>,
    private_answer: Mutex<Option<Vec<String>>>,
    private_lock: tokio::sync::Mutex<()>,
    /// Threads released while idle, and the lock that lets one wake reopen a thread.
    released: Mutex<HashMap<String, Released>>,
    wake_lock: tokio::sync::Mutex<()>,
    idle_order: AtomicU64,
    /// `idleStoppedSessions`: sessions stopped while idle; their next prompt starts with the reload note.
    idle_stopped: Mutex<HashSet<String>>,
    background_replays: Mutex<HashMap<String, (u64, Vec<Value>)>>,
    background_token: AtomicU64,
    opening_turns: Mutex<HashMap<String, usize>>,
    starting: Mutex<HashMap<String, lifecycle::Started>>,
    /// `#subagents`, `#subagentThreads` and `#openCodeLaunches`.
    subagents: Arc<Mutex<crate::acp_subagents::Subagents>>,
    steer_number: AtomicU64,
    /// `#probing`: one check at a time whether the agent still answers.
    probing: std::sync::atomic::AtomicBool,
    /// `#discardedSessions`: the sessions that no chat uses, whose files go when the process ends.
    helper_sessions: Mutex<HashSet<String>>,
}

#[derive(Clone)]
pub struct AcpFacade {
    inner: Arc<Inner>,
}

/// `isDynamicToolNamespace`.
fn is_dynamic_namespace(value: &Value) -> bool {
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

fn message_error(text: impl Into<String>) -> ClientError {
    ClientError::History(text.into())
}

fn request_error(error: &ClientError) -> Option<RequestError> {
    match error {
        ClientError::Rpc(RpcError::Remote { code, message, data }) => Some(RequestError::new(*code, message.clone(), data.clone())),
        _ => None,
    }
}

impl AcpFacade {
    pub fn pid(&self) -> Option<u32> {
        self.inner.client.pid()
    }

    /// Wrap a client whose event stream is `events` (from [`AcpClient::new`]).
    pub fn new(
        client: AcpClient,
        events: mpsc::UnboundedReceiver<AcpEvent>,
        flavor: Flavor,
        label: &str,
    ) -> (AcpFacade, mpsc::UnboundedReceiver<FacadeEvent>) {
        Self::with_options(client, events, flavor, FacadeOptions { label: label.to_string(), ..FacadeOptions::default() })
    }

    pub fn with_options(
        client: AcpClient,
        events: mpsc::UnboundedReceiver<AcpEvent>,
        flavor: Flavor,
        options: FacadeOptions,
    ) -> (AcpFacade, mpsc::UnboundedReceiver<FacadeEvent>) {
        crate::acp_failure::warm_failure_patterns();
        let (out, out_rx) = mpsc::unbounded_channel();
        let (barrier, barrier_rx) = mpsc::unbounded_channel();
        let account = options.account.clone();
        let inner = Arc::new(Inner {
            client,
            flavor,
            label: options.label.clone(),
            options,
            signed_in: Mutex::new(false),
            account: Mutex::new(account),
            config: Mutex::new(apply::SharedConfig::default()),
            initialization: Mutex::new(None),
            models: Mutex::new(Vec::new()),
            answered_efforts: Mutex::new(HashMap::new()),
            threads: Mutex::new(HashMap::new()),
            detached: Mutex::new(Vec::new()),
            replays: Mutex::new(HashMap::new()),
            contexts: Mutex::new(crate::acp_context::TurnContext::new()),
            redactor: crate::acp_context::Redactor::new(),
            pending: Mutex::new(HashMap::new()),
            out: Mutex::new(Some(out)),
            closed: tokio_util::sync::CancellationToken::new(),
            barrier,
            next_request: AtomicU64::new(1),
            last_turn_started: Mutex::new(0.0),
            prompt_answered: std::sync::atomic::AtomicBool::new(false),
            sign_in_lost: std::sync::atomic::AtomicBool::new(false),
            private_session: Mutex::new(None),
            private_answer: Mutex::new(None),
            private_lock: tokio::sync::Mutex::new(()),
            released: Mutex::new(HashMap::new()),
            wake_lock: tokio::sync::Mutex::new(()),
            idle_order: AtomicU64::new(1),
            idle_stopped: Mutex::new(HashSet::new()),
            background_replays: Mutex::new(HashMap::new()),
            background_token: AtomicU64::new(1),
            opening_turns: Mutex::new(HashMap::new()),
            starting: Mutex::new(HashMap::new()),
            subagents: Arc::new(Mutex::new(crate::acp_subagents::Subagents::default())),
            steer_number: AtomicU64::new(1),
            probing: std::sync::atomic::AtomicBool::new(false),
            helper_sessions: Mutex::new(HashSet::new()),
        });
        let facade = AcpFacade { inner };
        facade.pump(events, barrier_rx);
        (facade, out_rx)
    }

    fn pump(&self, mut events: mpsc::UnboundedReceiver<AcpEvent>, mut barrier: mpsc::UnboundedReceiver<oneshot::Sender<()>>) {
        let facade = self.clone();
        let closed = self.inner.closed.clone();
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    biased;
                    _ = closed.cancelled() => break,
                    Some(ack) = barrier.recv() => {
                        while let Ok(event) = events.try_recv() {
                            facade.handle(event);
                        }
                        let _ = ack.send(());
                        continue;
                    }
                    event = events.recv() => event,
                };
                let Some(event) = event else { break };
                facade.handle(event);
            }
        });
    }

    fn emit(&self, event: FacadeEvent) {
        if let Some(out) = self.inner.out.lock().unwrap().as_ref() {
            let _ = out.send(event);
        }
    }

    /// Events of one thread's turn: a failed turn or a compaction makes the instructions and the turn context
    /// go out again with the next prompt (`#compacted`, `#completeTurn`).
    fn emit_thread(&self, session: &str, notes: Vec<Notification>) {
        let thread = self.thread(session);
        self.emit_turn_end(session, thread.as_ref(), notes);
    }

    /// [`Self::emit_thread`] for the thread object of the turn, also one that the app closed during the turn.
    fn emit_turn_end(&self, session: &str, held: Option<&Arc<Mutex<Thread>>>, notes: Vec<Notification>) {
        let again = notes.iter().any(|n| {
            n.method == "codebot/context-compaction"
                || (n.method == "turn/completed" && n.params.pointer("/turn/status").and_then(Value::as_str) == Some("failed"))
        });
        if again {
            if let Some(thread) = held {
                thread.lock().unwrap().instructions.forget_sent();
            }
            self.inner.contexts.lock().unwrap().resend(session);
        }
        self.emit_all(notes);
    }

    /// With `record_history`, the finished turn goes out as `codebot/historyTurn` just before `turn/completed`.
    fn with_history(&self, started_at: f64, mapper: &TurnMapper, mut notes: Vec<Notification>) -> Vec<Notification> {
        if !self.inner.options.record_history {
            return notes;
        }
        let Some(at) = notes.iter().position(|n| n.method == "turn/completed") else { return notes };
        let status = notes[at].params.pointer("/turn/status").cloned().unwrap_or(Value::Null);
        let record = Notification {
            method: "codebot/historyTurn".into(),
            params: json!({
                "threadId": notes[at].params.get("threadId"),
                "turnId": mapper.turn_id(),
                "status": status,
                "startedAt": started_at,
                "items": mapper.items(),
            }),
        };
        notes.insert(at, record);
        notes
    }

    fn emit_all(&self, notes: Vec<Notification>) {
        for note in notes {
            self.emit(FacadeEvent::Notification(note));
        }
    }

    fn thread(&self, id: &str) -> Option<Arc<Mutex<Thread>>> {
        self.inner.threads.lock().unwrap().get(id).cloned()
    }

    fn handle(&self, event: AcpEvent) {
        match event {
            AcpEvent::Update { session_id, update } => {
                if self.inner.private_session.lock().unwrap().as_deref() == Some(session_id.as_str()) {
                    // The usage read's own session: only its answer text counts (`#sessionUpdate`).
                    if update.get("sessionUpdate").and_then(Value::as_str) == Some("agent_message_chunk")
                        && update.pointer("/content/type").and_then(Value::as_str) == Some("text")
                        && let (Some(answer), Some(text)) =
                            (self.inner.private_answer.lock().unwrap().as_mut(), update.pointer("/content/text").and_then(Value::as_str))
                    {
                        answer.push(text.to_string());
                    }
                    return;
                }
                if let Some(replay) = self.inner.replays.lock().unwrap().get_mut(&session_id) {
                    let fragments = replay.state.update(&session_id, &update);
                    replay.fragments.extend(fragments);
                    return;
                }
                if let Some((_, captured)) = self.inner.background_replays.lock().unwrap().get_mut(&session_id) {
                    captured.push(update);
                    return;
                }
                let Some(held) = self.thread(&session_id) else {
                    self.announce_commands(&session_id, &update);
                    return;
                };
                let mut thread = held.lock().unwrap();
                Self::note_activity(&mut thread, is_timeout_retry(self.inner.flavor, &update));
                let mut notes = self.catch_own_reply(&session_id, &held, &mut thread, &update);
                if thread.mapper.is_some() {
                    notes.extend(self.apply_update(&session_id, &held, &mut thread, &update));
                    let tool_loop = thread.mapper.as_mut().is_some_and(TurnMapper::take_tool_loop);
                    let serial = thread.turn_serial;
                    let stopped = thread.mapper.as_ref().is_some_and(TurnMapper::is_stopped);
                    drop(thread);
                    if !stopped {
                        self.question_call_ended(&session_id, &update);
                    }
                    self.emit_thread(&session_id, notes);
                    if tool_loop {
                        self.stop_tool_loop(&session_id, &held, serial);
                    }
                } else {
                    let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
                    if matches!(kind, "usage_update" | "compaction_update" | "config_option_update") {
                        // Between turns the same updates count (context size, compaction, settings).
                        let mut idle = TurnMapper::new(TurnOptions {
                            thread_id: session_id.clone(),
                            turn_id: String::new(),
                            flavor: self.inner.flavor,
                            label: self.inner.label.clone(),
                            config_options: thread.config_options.clone(),
                            context_used: thread.context_used,
                            answer_optional: false,
                        });
                        let notes = idle.update(&update);
                        thread.config_options = idle.config_options().to_vec();
                        thread.context_used = idle.context_used();
                        drop(thread);
                        self.emit_thread(&session_id, notes);
                    } else {
                        drop(thread);
                        self.announce_commands(&session_id, &update);
                    }
                }
            }
            AcpEvent::Request { id, method, params } => self.handle_request(id, &method, params),
            AcpEvent::Notification { method, params } => self.ext_notification(&method, &params),
            AcpEvent::Diagnostic(text) => {
                if self.inner.flavor == Flavor::Antigravity
                    && let Some(held) = acp_gemini::failed_session(&text).and_then(|session| self.thread(session))
                    && let Some(mapper) = held.lock().unwrap().mapper.as_mut()
                {
                    mapper.prompt_failed();
                }
                self.emit(FacadeEvent::Diagnostic(text));
            }
            AcpEvent::Exit { message, detail } => {
                self.stop_subagents();
                self.forget_all_work();
                self.cancel_all_requests();
                self.emit(FacadeEvent::Exit { message, detail, by_client: false });
            }
        }
    }

    /// `#extNotification`: a retry of the agent (Grok), an answer that is only a note of the agent (Copilot), and OpenCode
    /// `opencode/session/child_update` (flavor `childSessionUpdates`), which folds into the subagent cards of the root
    /// session's running turn.
    fn ext_notification(&self, method: &str, params: &Value) {
        if let Some(notice) = retry_notice(self.inner.flavor, method, params) {
            self.retry_noticed(&notice);
            return;
        }
        if let Some(event) = reply_event(self.inner.flavor, method, params) {
            if let Some(held) = self.thread(&event.session_id)
                && let Some(mapper) = held.lock().unwrap().mapper.as_mut()
            {
                mapper.expect_event_reply(event);
            }
            return;
        }
        let method = method.strip_prefix('_').unwrap_or(method);
        if let Some(failure) = mcp_server_failure(self.inner.flavor, method, params) {
            self.emit(FacadeEvent::Notification(Notification {
                method: MCP_SERVER_FAILED_METHOD.into(),
                params: json!({"threadId": failure.session_id, "name": failure.name, "reason": failure.reason}),
            }));
            return;
        }
        if method != crate::acp_subagents::OPENCODE_CHILD_UPDATE_METHOD || self.flag("childSessionUpdates") != json!(true) {
            return;
        }
        let root = params.get("rootSessionId").and_then(Value::as_str);
        let held = root.and_then(|root| self.thread(root));
        let mut turn: Option<String> = None;
        if let Some(held) = &held {
            let mut thread = held.lock().unwrap();
            turn = thread.mapper.as_ref().map(|mapper| mapper.turn_id().to_string());
            if turn.is_some() {
                thread.last_activity = Instant::now();
            }
            if let Some(until) = thread.background_until {
                thread.background_until = Some(until.max(Instant::now() + self.inner.options.background_watch));
            }
        }
        let thread_id = held.as_ref().and(root);
        let notes = self.inner.subagents.lock().unwrap().child_update(thread_id, turn.as_deref(), params, &crate::acp_subagents::now_iso());
        self.emit_all(notes);
    }

    /// `available_commands_update` outside a turn (a turn's mapper announces its own): the slash command list.
    fn announce_commands(&self, session_id: &str, update: &Value) {
        if update.get("sessionUpdate").and_then(Value::as_str) != Some("available_commands_update") {
            return;
        }
        let commands = crate::acp_slash::decode_acp_available_commands(&crate::acp_slash::sdk_available_commands(update.get("availableCommands").unwrap_or(&Value::Null)));
        self.emit(FacadeEvent::Notification(Notification {
            method: "codebot/slashCommands/updated".into(),
            params: json!({
                "threadId": session_id,
                "engineVersion": null,
                "commands": commands,
                "flags": false,
                "plugins": [],
                "hostPlugins": {"project": false, "user": false},
            }),
        }));
    }

    /// The subagent cards of a turn, for flavors with `subagentTools` or `childSessionUpdates`.
    fn subagent_hook(&self) -> Option<crate::acp_subagents::SubagentHook> {
        let tools: Option<Vec<String>> = flavor_value(self.inner.flavor, "subagentTools")
            .as_array()
            .map(|names| names.iter().filter_map(Value::as_str).map(str::to_string).collect());
        let child_sessions = self.flag("childSessionUpdates") == json!(true);
        (tools.is_some() || child_sessions).then(|| crate::acp_subagents::SubagentHook { book: self.inner.subagents.clone(), tools, child_sessions })
    }

    /// `#stopSubagents`: the client stopped or its agent ended; every running subagent stops.
    fn stop_subagents(&self) {
        let notes = self.inner.subagents.lock().unwrap().stop_all(&crate::acp_subagents::now_iso());
        self.emit_all(notes);
    }

    /// `#stopThreadSubagents`: the thread's session closes; its running subagents stop.
    fn stop_thread_subagents(&self, thread_id: &str) {
        let notes = self.inner.subagents.lock().unwrap().stop_thread(thread_id, &crate::acp_subagents::now_iso());
        self.emit_all(notes);
    }

    /// A flavor flag, unless the options override it.
    fn flag(&self, name: &str) -> Value {
        match self.inner.options.flavor_overrides.iter().find(|(key, _)| key == name) {
            Some((_, value)) => value.clone(),
            None => flavor_flag(self.inner.flavor, name),
        }
    }

    /// `callsBridgeTool`: the permission request is for one of the app's own tools.
    fn calls_bridge_tool(thread: &Thread, tool_call: &Value, kind: &str, facts: &crate::acp_turn::ToolFacts, names_server: bool) -> bool {
        let raw = tool_call.get("rawInput").filter(|v| !v.is_null()).or(facts.raw_input.as_ref());
        let input = raw.and_then(Value::as_object);
        if kind == "file-change" || input.is_some_and(|i| i.contains_key("CommandLine")) {
            return false;
        }
        let tools_of = |namespace: &Value| -> Vec<String> {
            namespace
                .get("tools")
                .and_then(Value::as_array)
                .map(|tools| tools.iter().filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string)).collect())
                .unwrap_or_default()
        };
        if names_server && let Some(input) = input.filter(|i| i.contains_key("ServerName")) {
            return thread.dynamic_tools.iter().any(|namespace| {
                namespace.get("name") == input.get("ServerName") && tools_of(namespace).iter().any(|tool| Some(tool.as_str()) == input.get("ToolName").and_then(Value::as_str))
            });
        }
        if kind != "permissions" {
            return false;
        }
        let title = tool_call.get("title").filter(|v| !v.is_null()).and_then(Value::as_str).or(facts.title.as_deref());
        let Some(title) = title else { return false };
        let title = crate::acp_config::js_trim(title);
        let title = title.strip_suffix('?').unwrap_or(title);
        thread.dynamic_tools.iter().any(|namespace| {
            let name = namespace.get("name").and_then(Value::as_str).unwrap_or("");
            tools_of(namespace).iter().any(|tool| {
                [format!("{name}__{tool}"), format!("Run mcp_{name}_{tool}"), format!("mcp__{name}__{tool}"), format!("mcp_{name}.{tool}")]
                    .iter()
                    .any(|candidate| candidate == title)
            })
        })
    }

    /// A tool call of the app's own MCP bridge started or ended for the open turn `turn`: it keeps the stall
    /// clock quiet while it runs and counts as activity when it ends.
    fn bridge_call(&self, thread_id: &str, turn: &str, start: bool) {
        let Some(thread) = self.thread(thread_id) else { return };
        let mut guard = thread.lock().unwrap();
        if !guard.mapper.as_ref().is_some_and(|m| m.turn_id() == turn) {
            return;
        }
        if start {
            guard.bridge_calls += 1;
        } else {
            guard.bridge_calls = guard.bridge_calls.saturating_sub(1);
            guard.last_activity = Instant::now();
        }
    }

    async fn local_barrier(&self) {
        let (ack, done) = oneshot::channel();
        if self.inner.barrier.send(ack).is_ok() {
            let _ = done.await;
        }
    }

    /// Everything the agent sent so far has been handled.
    async fn settle(&self) {
        self.inner.client.barrier().await;
        self.local_barrier().await;
    }

    // ----- capabilities -----

    fn initialization(&self) -> Option<Value> {
        self.inner.initialization.lock().unwrap().clone()
    }

    fn capability(&self, path: &[&str]) -> Option<Value> {
        let mut value = self.initialization()?;
        for key in path {
            value = value.get(*key)?.clone();
        }
        (!value.is_null()).then_some(value)
    }

    /// `loadInsteadOfResume` (Hermes): it resumes a session that it does not have as a new, empty one.
    fn loads_instead_of_resume(&self) -> bool {
        self.inner.flavor == Flavor::Hermes
    }

    fn supports_session_resume(&self) -> bool {
        !self.loads_instead_of_resume() && self.capability(&["agentCapabilities", "sessionCapabilities", "resume"]).is_some()
    }

    fn loads_sessions(&self) -> bool {
        self.capability(&["agentCapabilities", "loadSession"]) == Some(json!(true))
    }

    fn accepts_additional_directories(&self) -> bool {
        flavor_flag(self.inner.flavor, "workspaceAsAdditionalDirectory") == json!(true)
            || self.capability(&["agentCapabilities", "sessionCapabilities", "additionalDirectories"]).is_some()
    }

    /// `#steersByPrompt`: the agent says in `initialize` that it takes a prompt in a running turn, or its release is
    /// known for it.
    pub fn steers_by_prompt(&self) -> bool {
        let capability = flavor_value(self.inner.flavor, "steerByPromptCapability").as_str().map(str::to_string);
        capability.is_some_and(|capability| self.capability(&["agentCapabilities", "_meta", &capability]) == Some(json!(true)))
            || self.steers_by_release()
    }

    /// `steerByPromptSince`.
    fn steers_by_release(&self) -> bool {
        self.inner.flavor == Flavor::Antigravity
            && self.agent_version().is_some_and(|version| is_release_since(&version, ANTIGRAVITY_STEERS_SINCE))
    }

    fn steer_extension(&self) -> bool {
        self.inner.options.grok || (self.inner.options.steer_extension && self.initialization().is_some_and(|init| session_steers(&init)))
    }

    fn categories(&self) -> Vec<String> {
        match flavor_value(self.inner.flavor, "effortCategories").as_array() {
            Some(list) => list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            None => EFFORT_CATEGORIES.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    // ----- start and model discovery -----

    /// `initialize`, the sign-in step, and the first model discovery. Safe to call again; does nothing once
    /// initialized. An agent that says the user is signed out does not fail here: the facade is then
    /// signed out (`account/read` answers no account, threads cannot start).
    pub async fn initialize(&self) -> Result<(), ClientError> {
        self.initialize_within(None).await
    }

    /// [`Self::initialize`] with the time limit of the app for the agent's answer, its sign-in and its list of models.
    pub async fn initialize_within(&self, limit: Option<Duration>) -> Result<(), ClientError> {
        if self.initialization().is_some() {
            return Ok(());
        }
        self.start_protocol(limit).await
    }

    /// `#startSessionProcess` for the chat that this process serves: the agent starts again.
    async fn restart_agent(&self) -> Result<(), ClientError> {
        self.forget_all_work();
        self.inner.client.restart().await?;
        self.start_protocol(Some(SESSION_PROCESS_START)).await
    }

    async fn start_protocol(&self, limit: Option<Duration>) -> Result<(), ClientError> {
        let meta = if self.flag("childSessionUpdates") == json!(true) {
            Some(json!({ crate::acp_subagents::OPENCODE_CHILD_SESSION_UPDATES: true }))
        } else {
            Some(flavor_value(self.inner.flavor, "clientMeta")).filter(|meta| !meta.is_null())
        };
        let answer_limit = limit.unwrap_or(self.inner.options.request_timeout);
        let init = self.inner.client.initialize_with_meta("codebot", "CodeBot", "0.1.0", meta, answer_limit).await?;
        *self.inner.initialization.lock().unwrap() = Some(init.clone());
        match self.sign_in_and_discover(&init, limit).await {
            Ok(()) => Ok(()),
            Err(error) => {
                let flavor_error = request_error(&error);
                let text = error.to_string();
                let view = match &flavor_error {
                    Some(request) => FlavorError::Request(request),
                    None => FlavorError::Other(&text),
                };
                if is_authentication_error(&view) {
                    if let Some(refused) = &self.inner.options.key_refused_message {
                        return Err(ClientError::SignIn(refused.clone()));
                    }
                    if let Some(blocked) = self.sign_in_blocked() {
                        return Err(message_error(blocked));
                    }
                    *self.inner.signed_in.lock().unwrap() = false;
                    return Ok(());
                }
                if let Some(unusable) = flavor_error.as_ref().and_then(|request| sign_in_unusable(self.inner.flavor, request)) {
                    return Err(ClientError::SignIn(unusable.into()));
                }
                Err(error)
            }
        }
    }

    fn sign_in_blocked(&self) -> Option<String> {
        self.inner.options.gemini.as_ref().and_then(GeminiOptions::sign_in_blocked)
    }

    async fn sign_in_and_discover(&self, init: &Value, limit: Option<Duration>) -> Result<(), ClientError> {
        if let Some(only) = &self.inner.options.signed_out_when_only_method
            && init.get("authMethods").and_then(Value::as_array).is_some_and(|methods| {
                !methods.is_empty() && methods.iter().all(|m| m.get("id").and_then(Value::as_str) == Some(only.as_str()))
            })
        {
            *self.inner.signed_in.lock().unwrap() = false;
            return Ok(());
        }
        if let Some(method) = &self.inner.options.authenticate
            && init
                .get("authMethods")
                .and_then(Value::as_array)
                .is_some_and(|methods| methods.iter().any(|m| m.get("id").and_then(Value::as_str) == Some(method)))
        {
            let limit = limit.unwrap_or(self.inner.options.request_timeout);
            self.inner.client.request_with_timeout("authenticate", json!({"methodId": method}), limit).await?;
        }
        if let Some(models) = &self.inner.options.known_models {
            *self.inner.models.lock().unwrap() = models.clone();
            *self.inner.signed_in.lock().unwrap() = true;
            return Ok(());
        }
        let mut discovered = self.discover_models_within(limit).await;
        if let Err(error) = &discovered
            && request_error(error).is_some_and(|request| sign_in_unusable(self.inner.flavor, &request).is_some())
        {
            discovered = self.discover_models_within(limit).await;
        }
        let after_retry = no_models_after_retry(self.inner.flavor);
        if matches!(&discovered, Ok(models) if models.is_empty()) && after_retry.is_some() {
            discovered = self.discover_models_within(limit).await;
        }
        let models = discovered?;
        let empty = models.is_empty();
        *self.inner.models.lock().unwrap() = models;
        if empty && self.inner.options.no_models_when_signed_out {
            *self.inner.signed_in.lock().unwrap() = false;
            return Ok(());
        }
        if empty && !self.inner.options.allow_no_models {
            return Err(message_error(after_retry.unwrap_or(text::NO_MODELS)));
        }
        if let Some(kimi) = self.inner.options.kimi.clone().filter(|kimi| kimi.sign_in_check) {
            let refused = tokio::task::spawn_blocking(move || crate::kimi::refused_at_start(&kimi.env(), &crate::kimi::home_directory())).await;
            if refused.unwrap_or(false) {
                self.inner.models.lock().unwrap().clear();
                *self.inner.signed_in.lock().unwrap() = false;
                return Ok(());
            }
        }
        *self.inner.signed_in.lock().unwrap() = true;
        Ok(())
    }

    /// `readRateLimits` of the Kimi provider (`readKimiUsage`), within `timeout`.
    async fn kimi_rate_limits(&self, kimi: crate::kimi::KimiAccount, timeout: Duration) -> Result<Value, ClientError> {
        let read = tokio::task::spawn_blocking(move || {
            crate::kimi::read_kimi_usage(kimi.python, &kimi.env(), &crate::kimi::home_directory(), kimi.http.as_ref())
        });
        match tokio::time::timeout(timeout, read).await {
            Err(_) => Err(ClientError::Rpc(crate::rpc::RpcError::Timeout { provider: self.inner.label.clone(), method: "account/rateLimits/read".into() })),
            Ok(Err(stopped)) => Err(message_error(stopped.to_string())),
            Ok(Ok(read)) => read.map_err(message_error),
        }
    }

    /// A blocking `readRateLimits` of the provider's own account, within `timeout`.
    async fn own_rate_limits(
        &self,
        read: impl FnOnce() -> Result<Value, String> + Send + 'static,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        let read = tokio::task::spawn_blocking(read);
        match tokio::time::timeout(timeout, read).await {
            Err(_) => Err(ClientError::Rpc(crate::rpc::RpcError::Timeout { provider: self.inner.label.clone(), method: "account/rateLimits/read".into() })),
            Ok(Err(stopped)) => Err(message_error(stopped.to_string())),
            Ok(Ok(read)) => read.map_err(message_error),
        }
    }

    /// `savedSignInCheck.refusedAfterEmptyAnswer`: when the turn ends with no answer, ask the agent's server whether it
    /// still takes the saved sign-in. The usage goes out first. `None`: no check (not an empty answer, or no checker).
    async fn check_saved_sign_in(&self, thread: &Arc<Mutex<Thread>>, serial: u64, response: &Value) -> Option<(String, Option<crate::kimi::Refusal>)> {
        let kimi = self.inner.options.kimi.clone().filter(|kimi| kimi.sign_in_check)?;
        let (failure, model, usage) = {
            let mut guard = thread.lock().unwrap();
            if guard.turn_serial != serial {
                return None;
            }
            let model = guard.current_model.clone();
            let mapper = guard.mapper.as_mut().filter(|mapper| !mapper.is_completing())?;
            let failure = mapper.empty_answer_failure(response)?;
            (failure, model, mapper.take_prompt_usage(response))
        };
        self.emit_all(usage);
        let refusal = tokio::task::spawn_blocking(move || {
            crate::kimi::refused_after_empty_answer(model.as_deref(), &kimi.env(), &crate::kimi::home_directory(), kimi.http.as_ref())
        })
        .await
        .unwrap_or(None);
        Some((failure, refusal))
    }

    /// `#endAgentProcess`: tell the app the agent ended with `message`, then stop the client.
    fn end_agent_process(&self, message: String) {
        self.forget_all_work();
        self.emit(FacadeEvent::Exit { message, detail: None, by_client: true });
        let facade = self.clone();
        tokio::spawn(async move { facade.stop().await });
    }

    pub fn is_signed_in(&self) -> bool {
        *self.inner.signed_in.lock().unwrap()
    }

    /// The agent process ended because the agent lost its sign-in.
    pub fn sign_in_lost(&self) -> bool {
        self.inner.sign_in_lost.load(Ordering::SeqCst)
    }

    /// `agentInfo.version` of the agent's `initialize` answer.
    pub fn agent_version(&self) -> Option<String> {
        self.capability(&["agentInfo", "version"]).and_then(|version| version.as_str().map(str::to_string))
    }

    fn require_signed_in(&self) -> Result<(), ClientError> {
        if self.is_signed_in() { Ok(()) } else { Err(message_error(self.inner.options.sign_in_message.clone())) }
    }

    /// Replace the account details of `account/read` (`email`, `planType`).
    pub fn set_account(&self, account: Option<Value>) {
        *self.inner.account.lock().unwrap() = account;
    }

    /// `account/read`: no account while signed out.
    pub fn account_read(&self) -> Value {
        if !self.is_signed_in() {
            return json!({"account": null, "requiresOpenaiAuth": false});
        }
        let account = self.inner.account.lock().unwrap().clone().unwrap_or(Value::Null);
        let field = |key: &str| account.get(key).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
        let mut account = json!({"type": self.inner.options.provider, "email": field("email"), "planType": field("planType")});
        if self.inner.options.pays_per_use {
            account["paysPerUse"] = json!(true);
        }
        json!({"account": account, "requiresOpenaiAuth": false})
    }

    /// The models of the last discovery.
    pub fn models(&self) -> Vec<AcpModel> {
        self.inner.models.lock().unwrap().clone()
    }

    /// `AcpConfiguration.discoverModels`: a probe session, the effort sweep when the agent needs it, then
    /// the probe is closed (or deleted).
    pub async fn discover_models(&self) -> Result<Vec<AcpModel>, ClientError> {
        self.discover_models_within(None).await
    }

    async fn discover_models_within(&self, limit: Option<Duration>) -> Result<Vec<AcpModel>, ClientError> {
        let timeout = limit.unwrap_or(self.inner.options.discovery_timeout);
        let work = self.discover_inner(timeout);
        let additional = async {
            match &self.inner.options.additional_models {
                Some(models) => models.read().await,
                None => Vec::new(),
            }
        };
        match tokio::time::timeout(timeout, async { tokio::join!(work, additional) }).await {
            Ok((Ok(listed), additional)) if !listed.is_empty() => {
                let mut models = listed;
                let known: HashSet<String> = models.iter().map(|model| model.id.clone()).collect();
                models.extend(additional.into_iter().map(|entry| entry.model).filter(|model| !known.contains(&model.id)));
                Ok(models)
            }
            Ok((result, _)) => result,
            Err(_) => Err(ClientError::Rpc(RpcError::TimedOut(format!(
                "{} did not list its models within {} s. The computer may be busy.",
                self.inner.label,
                (timeout.as_secs_f64()).round() as u64
            )))),
        }
    }

    async fn open_probe(&self, deadline: Instant, limit: Duration) -> Result<Value, ClientError> {
        let params = json!({"cwd": self.inner.options.discovery_cwd, "mcpServers": []});
        let mut longest = Duration::ZERO;
        loop {
            let started = Instant::now();
            match self.inner.client.request_with_timeout("session/new", params.clone(), limit).await {
                Ok(response) => return Ok(response),
                Err(error) => {
                    longest = longest.max(started.elapsed());
                    let flavor_error = request_error(&error);
                    let starting = flavor_error.as_ref().is_some_and(|e| still_starting(self.inner.flavor, &FlavorError::Request(e)));
                    if starting && Instant::now() + longest + PROBE_START_RETRY < deadline {
                        tokio::time::sleep(PROBE_START_RETRY).await;
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    async fn discover_inner(&self, timeout: Duration) -> Result<Vec<AcpModel>, ClientError> {
        let deadline = Instant::now() + timeout.saturating_sub(DISCOVERY_RETURN);
        let probe = self.open_probe(deadline, timeout).await?;
        let session = probe.get("sessionId").and_then(Value::as_str).unwrap_or("").to_string();
        let result = self.sweep(&probe, &session, deadline).await;
        self.release_probe(&session);
        Ok(result)
    }

    async fn sweep(&self, probe: &Value, session: &str, deadline: Instant) -> Vec<AcpModel> {
        let categories = self.categories();
        let refs: Vec<&str> = categories.iter().map(String::as_str).collect();
        let models = models_from_session_setup(probe, &refs);
        let process_wide = flavor_flag(self.inner.flavor, "processWideModel") == json!(true);
        let Some(plan) = sweep_plan(probe, process_wide) else { return models };
        let sweep_end = (Instant::now() + SWEEP_BUDGET).min(deadline.checked_sub(SWEEP_CLEANUP).unwrap_or_else(Instant::now));
        let mut selected = plan.opening.clone();
        let mut probed = Vec::new();
        for model in &models {
            let until = (Instant::now() + SWEEP_REQUEST).min(sweep_end);
            let response = self.request_before(session, &plan.option_id, &model.id, until).await;
            let efforts = match &response {
                Some(answer) => {
                    selected = model.id.clone();
                    let options = answer.get("configOptions").and_then(Value::as_array).cloned().unwrap_or_default();
                    let efforts = reasoning_from_config(&options, &refs);
                    self.inner.answered_efforts.lock().unwrap().insert(model.id.clone(), efforts.clone());
                    Some(efforts)
                }
                None => self.inner.answered_efforts.lock().unwrap().get(&model.id).cloned(),
            };
            probed.push(model_with_efforts(model, efforts.as_ref(), plan.without_efforts));
        }
        if selected != plan.opening {
            let until = (Instant::now() + SWEEP_CLEANUP).min(deadline);
            let _ = self.request_before(session, &plan.option_id, &plan.opening, until).await;
        }
        probed
    }

    /// `requestBefore`: a config write that gives up at `until`; `None` when it failed or ran out of time.
    async fn request_before(&self, session: &str, option: &str, value: &str, until: Instant) -> Option<Value> {
        let remaining = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
        let params = json!({"sessionId": session, "configId": option, "value": value});
        self.inner.client.request_with_timeout("session/set_config_option", params, remaining).await.ok()
    }

    /// Close the probe session without waiting (`#releaseProbe`).
    fn release_probe(&self, session: &str) {
        self.note_helper_session(session);
        let client = self.inner.client.clone();
        let params = json!({"sessionId": session});
        if self.deletes_sessions() {
            if let Ok(reply) = client.send_request("session/delete", params.clone()) {
                tokio::spawn(async move {
                    if await_reply(reply, "", "session/delete", Duration::from_secs(30)).await.is_err() {
                        let _ = client.send_request("session/close", params);
                    }
                });
            }
        } else {
            let _ = client.send_request("session/close", params);
        }
    }

    /// End the agent process and forget the threads (`AcpConnection.stop`: the threads are cleared, then the process
    /// ends). The running turns then end as the prompts of the TS client fail when its connection closes.
    pub async fn stop(&self) {
        let usage = self.inner.private_session.lock().unwrap().take();
        if let Some(session) = usage {
            self.note_helper_session(&session);
        }
        let open = self.open_turns();
        self.forget_threads();
        self.inner.client.stop().await;
        self.forget_threads();
        self.fail_turns(open);
        self.remove_helper_sessions().await;
    }

    /// The threads with a running turn, also those the app closed during the turn.
    fn open_turns(&self) -> Vec<(String, Arc<Mutex<Thread>>)> {
        let mut threads: Vec<(String, Arc<Mutex<Thread>>)> = self.inner.threads.lock().unwrap().iter().map(|(id, thread)| (id.clone(), thread.clone())).collect();
        threads.extend(self.inner.detached.lock().unwrap().iter().cloned());
        threads.retain(|(_, thread)| thread.lock().unwrap().mapper.is_some());
        threads
    }

    /// Each turn ends with the SDK's error for a closed connection (`Error: ACP connection closed`), or as
    /// interrupted when the app stopped it.
    fn fail_turns(&self, threads: Vec<(String, Arc<Mutex<Thread>>)>) {
        for (session, thread) in threads {
            let notes = {
                let mut guard = thread.lock().unwrap();
                if guard.mapper.as_ref().is_none_or(|mapper| mapper.is_completing()) {
                    continue;
                }
                let Some(mut mapper) = guard.mapper.take() else { continue };
                let notes = mapper.finish_failure(ACP_CONNECTION_CLOSED);
                guard.config_options = mapper.config_options().to_vec();
                guard.context_used = mapper.context_used();
                guard.steer_replies.clear();
                Self::note_turn_end(&mut guard, &notes);
                self.with_history(guard.started_at, &mapper, notes)
            };
            self.emit_turn_end(&session, Some(&thread), notes);
        }
    }

    fn stopped_prompts_key(&self, session_id: &str) -> String {
        format!("{}\u{0}{}\u{0}{session_id}", self.inner.options.provider, self.inner.options.label)
    }

    /// `#keepPrompts(sessionId, state)`: only for a flavor whose reopened sessions keep their prompts, and not for a
    /// throwaway session (profile generation) or one that sent no instructions.
    fn keep_prompts(&self, session_id: &str, sent: Option<&String>, prompts_since: u32) {
        let Some(sent) = sent else { return };
        if self.flag("reopenKeepsPrompts") != json!(true) || self.inner.options.profile_generation {
            return;
        }
        let key = self.stopped_prompts_key(session_id);
        let mut kept = STOPPED_SESSION_PROMPTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        kept.retain(|(known, _)| *known != key);
        kept.push((key, (Some(sent.clone()), prompts_since)));
        let excess = kept.len().saturating_sub(STOPPED_SESSION_PROMPTS_LIMIT);
        kept.drain(..excess);
    }

    fn take_stopped_prompts(&self, session_id: &str) -> Option<StoppedPrompts> {
        let key = self.stopped_prompts_key(session_id);
        let mut kept = STOPPED_SESSION_PROMPTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let at = kept.iter().position(|(known, _)| *known == key)?;
        Some(kept.remove(at).1)
    }

    fn forget_stopped_prompts(&self, session_id: &str) {
        let _ = self.take_stopped_prompts(session_id);
    }

    fn forget_threads(&self) {
        // The process stopped: what the idle and released sessions had sent is kept for the next process.
        let released: Vec<(String, Option<String>, u32)> =
            self.inner.released.lock().unwrap().iter().map(|(id, held)| (id.clone(), held.sent.clone(), held.prompts_since)).collect();
        for (id, sent, prompts_since) in released {
            self.keep_prompts(&id, sent.as_ref(), prompts_since);
        }
        let idle: Vec<(String, Option<String>, u32)> = self
            .inner
            .threads
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, thread)| {
                let guard = thread.lock().unwrap();
                guard.mapper.is_none().then(|| (id.clone(), guard.instructions.sent.clone(), guard.instructions.prompts_since))
            })
            .collect();
        for (id, sent, prompts_since) in idle {
            self.keep_prompts(&id, sent.as_ref(), prompts_since);
        }
        self.forget_all_work();
        let threads: Vec<_> = self.inner.threads.lock().unwrap().drain().map(|(_, thread)| thread).collect();
        for thread in threads {
            if let Some(timer) = thread.lock().unwrap().idle_timer.take() {
                timer.abort();
            }
        }
        self.inner.detached.lock().unwrap().clear();
        self.inner.released.lock().unwrap().clear();
        self.inner.pending.lock().unwrap().clear();
        *self.inner.initialization.lock().unwrap() = None;
        self.stop_subagents();
    }

    pub async fn close(&self) {
        self.stop().await;
        self.inner.closed.cancel();
        self.inner.out.lock().unwrap().take();
    }

    /// `readUsageText`: ask the agent `prompt` in a private session (not a thread of the app) and return its
    /// answer text, trimmed; `None` while signed out or when the agent said nothing. The app redacts the text.
    pub async fn read_usage_text(&self, prompt: &str) -> Result<Option<String>, ClientError> {
        if !self.inner.client.is_running() {
            return Err(ClientError::NotRunning("ACP client is not running.".into()));
        }
        self.initialize().await?;
        if !self.is_signed_in() {
            return Ok(None);
        }
        let _permit = self.inner.private_lock.lock().await;
        let timeout = self.inner.options.request_timeout;
        let timeout_error = || RpcError::Timeout { provider: self.inner.label.clone(), method: "usage prompt".into() };
        let answer = match tokio::time::timeout(timeout, self.private_prompt_once(prompt)).await {
            Ok(result) => result?,
            Err(_) => {
                // The interrupted read drops its session and cancels it (`privatePrompt` onExit).
                let session = self.inner.private_session.lock().unwrap().take();
                *self.inner.private_answer.lock().unwrap() = None;
                if let Some(session) = session {
                    self.note_helper_session(&session);
                    let _ = self.inner.client.cancel(&session);
                }
                return Err(timeout_error().into());
            }
        };
        let text = answer.trim();
        Ok((!text.is_empty()).then(|| text.to_string()))
    }

    async fn private_prompt_once(&self, text: &str) -> Result<String, ClientError> {
        if self.inner.private_session.lock().unwrap().is_none() {
            let mut params = json!({"cwd": self.inner.options.discovery_cwd, "mcpServers": []});
            if let Some(meta) = &self.inner.options.session_meta {
                params["_meta"] = meta.clone();
            }
            let created = self.inner.client.request("session/new", params).await?;
            let id = created.get("sessionId").and_then(Value::as_str).unwrap_or("").to_string();
            *self.inner.private_session.lock().unwrap() = Some(id);
        }
        let session = self.inner.private_session.lock().unwrap().clone().unwrap_or_default();
        *self.inner.private_answer.lock().unwrap() = Some(Vec::new());
        let result = self
            .inner
            .client
            .send_request("session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}));
        let result = match result {
            Ok(reply) => self.prompt_answer(reply).await,
            Err(error) => Err(error),
        };
        // Updates sent before the answer are collected first.
        self.settle().await;
        let answer = self.inner.private_answer.lock().unwrap().take().unwrap_or_default();
        result?;
        Ok(answer.concat())
    }

    /// `model/list`: a fresh discovery while signed in, then the app's model list. An agent whose flavor
    /// keeps its models on refresh failures keeps the last list when the refresh fails (not for sign-in errors).
    pub async fn model_list(&self) -> Result<Value, ClientError> {
        self.model_list_within(None).await
    }

    async fn model_list_within(&self, limit: Option<Duration>) -> Result<Value, ClientError> {
        self.initialize_within(limit).await?;
        if self.is_signed_in() {
            self.refresh_models(limit).await?;
        }
        Ok(self.model_list_value())
    }

    async fn refresh_models(&self, limit: Option<Duration>) -> Result<(), ClientError> {
        let keeps = flavor_flag(self.inner.flavor, "keepModelsOnRefreshFailure") == json!(true);
        let outcome = match self.discover_models_within(limit).await {
            Ok(models) if models.is_empty() && keeps && !self.inner.options.allow_no_models => Err(message_error(text::NO_MODELS)),
            other => other,
        };
        match outcome {
            Ok(models) => {
                *self.inner.models.lock().unwrap() = models;
                Ok(())
            }
            Err(error) => {
                let flavor_error = request_error(&error);
                let message = error.to_string();
                let view = match &flavor_error {
                    Some(request) => FlavorError::Request(request),
                    None => FlavorError::Other(&message),
                };
                if !keeps || self.inner.models.lock().unwrap().is_empty() || is_authentication_error(&view) {
                    return Err(error);
                }
                Ok(())
            }
        }
    }

    /// The `model/list` answer for the models known now.
    pub fn model_list_value(&self) -> Value {
        let data: Vec<Value> = self
            .models()
            .iter()
            .map(|model| {
                let id = if self.inner.options.encodes_model_ids {
                    crate::cline_models::encoded_model_id(&model.id)
                } else {
                    model.id.clone()
                };
                let mut entry = json!({
                    "model": id,
                    "displayName": model.name,
                    "description": model.description,
                    "defaultReasoningEffort": model.default_reasoning_effort,
                    "supportedReasoningEfforts": model.supported_reasoning_efforts.iter().map(|e| json!({"reasoningEffort": e})).collect::<Vec<_>>(),
                });
                if !model.reasoning_effort_configurable {
                    entry["reasoningEffortConfigurable"] = json!(false);
                }
                entry
            })
            .collect();
        let mut out = json!({});
        if self.steer_extension() || self.steers_by_prompt() {
            out["steersTurns"] = json!(true);
        }
        out["data"] = Value::Array(data);
        out
    }

    // ----- threads -----

    fn session_params(&self, session: Option<&str>, open: &OpenParams) -> Value {
        let mut params = serde_json::Map::new();
        if let Some(id) = session {
            params.insert("sessionId".into(), json!(id));
        }
        params.insert("cwd".into(), json!(open.cwd));
        if self.accepts_additional_directories() {
            let roots: Vec<&String> = if flavor_flag(self.inner.flavor, "workspaceAsAdditionalDirectory") == json!(true) {
                std::iter::once(&open.cwd).chain(open.workspace_roots.iter().filter(|r| **r != open.cwd)).collect()
            } else {
                open.workspace_roots.iter().collect()
            };
            params.insert("additionalDirectories".into(), json!(roots));
        }
        let mut servers = open.mcp_servers.clone().unwrap_or_else(|| self.inner.options.mcp_servers.clone());
        servers.extend(open.bridge_servers.iter().cloned());
        params.insert("mcpServers".into(), Value::Array(servers));
        if let Some(meta) = &self.inner.options.session_meta {
            params.insert("_meta".into(), meta.clone());
        }
        Value::Object(params)
    }

    fn not_found(&self, error: &ClientError, session: &str) -> bool {
        let Some(error) = request_error(error) else { return false };
        if let Some(known) = session_not_found(self.inner.flavor, &error, session) {
            return known;
        }
        if error.code != -32002 {
            return false;
        }
        let data = error.data.as_ref().filter(|d| d.is_object());
        let field = |key: &str| data.and_then(|d| d.get(key)).and_then(Value::as_str);
        field("sessionId") == Some(session) || field("uri") == Some(session) || error.message.contains(session)
    }

    fn build_thread(&self, cwd: &str, response: &Value, open: &OpenParams) -> Arc<Mutex<Thread>> {
        Arc::new(Mutex::new(Thread {
            cwd: cwd.to_string(),
            config_options: response.get("configOptions").and_then(Value::as_array).cloned().unwrap_or_default(),
            context_used: None,
            mapper: None,
            last_activity: Instant::now(),
            model_retries: 0,
            waiting: 0,
            steer_replies: VecDeque::new(),
            current_model: crate::acp_config::current_model_from_session_setup(response),
            unconfirmed: HashSet::new(),
            dynamic_tools: open.dynamic_tools.clone(),
            workspace_roots: open.workspace_roots.clone(),
            opening: false,
            bridge_calls: 0,
            instructions: crate::acp_context::Instructions { text: open.developer_instructions.clone().unwrap_or_default(), ..Default::default() },
            computer_use_off: open.computer_use_off,
            started_at: 0.0,
            open: OpenParams { model: None, effort: None, ..open.clone() },
            idle_since: 0,
            idle_timer: None,
            shown_ids: HashSet::new(),
            shown_tail: crate::acp_background::ShownTail::default(),
            background_until: None,
            background_updated_at: None,
            background_skip_until: None,
            background_replay: None,
            needs_resume: false,
            abandoned_turn: false,
            open_prompts: 0,
            turn_serial: 0,
            unlisted_overrides: Vec::new(),
            endpoint_stall: None,
            endpoint_models: Vec::new(),
            after_prompt: wake::AfterPrompt::default(),
            sent: tool_lists::Sent::default(),
        }))
    }

    /// A failed open: the sign-in problems of the flavor sign the facade out (`authRequiredSignsOut`), and a
    /// signed out facade answers with the sign-in text.
    fn open_failed(&self, error: ClientError) -> ClientError {
        if flavor_flag(self.inner.flavor, "authRequiredSignsOut") == json!(true)
            && request_error(&error).is_some_and(|e| e.code == -32000)
        {
            if let Some(refused) = &self.inner.options.key_refused_message {
                return ClientError::SignIn(refused.clone());
            }
            if let Some(blocked) = self.sign_in_blocked() {
                self.emit(FacadeEvent::Exit { message: blocked.clone(), detail: None, by_client: true });
                return message_error(blocked);
            }
            *self.inner.signed_in.lock().unwrap() = false;
            self.inner.sign_in_lost.store(true, Ordering::SeqCst);
            self.emit(FacadeEvent::Exit { message: self.inner.options.sign_in_message.clone(), detail: None, by_client: true });
        }
        if self.initialization().is_some() && !self.is_signed_in() {
            return message_error(self.inner.options.sign_in_message.clone());
        }
        error
    }

    fn require_started_signed_in(&self) -> Result<(), ClientError> {
        if self.initialization().is_some() { self.require_signed_in() } else { Ok(()) }
    }

    /// `thread/start`: a new ACP session in `cwd`. Returns the thread (session) id.
    pub async fn thread_start(&self, cwd: &str) -> Result<String, ClientError> {
        self.thread_start_with(&OpenParams { cwd: cwd.to_string(), ..OpenParams::default() }).await
    }

    pub async fn thread_start_with(&self, open: &OpenParams) -> Result<String, ClientError> {
        self.require_started_signed_in()?;
        self.open_session(None, open).await.map_err(|error| self.open_failed(error))
    }

    /// `#openThreadWithModels`: a Gemini process that cannot load its models opens a session without them, and no model
    /// works in it. A new process tries one more time.
    async fn open_session(&self, resume: Option<&str>, open: &OpenParams) -> Result<String, ClientError> {
        if let Some(id) = self.open_session_with_models(resume, open).await? {
            return Ok(id);
        }
        self.emit(FacadeEvent::Diagnostic(format!("{} opened a session without its models. The session opens again.", self.inner.label)));
        self.restart_agent().await?;
        let opened = self.open_session_with_models(resume, open).await?;
        opened.ok_or_else(|| message_error(text::with_provider(text::ACP_MODELS_NOT_LOADED, &self.inner.label)))
    }

    /// `modelsLoadWithSession`: the agent has models, but this session of its process lists none.
    fn lost_models(&self, response: &Value) -> bool {
        let categories = self.categories();
        let refs: Vec<&str> = categories.iter().map(String::as_str).collect();
        self.inner.options.one_chat
            && self.inner.flavor == Flavor::Antigravity
            && !self.inner.models.lock().unwrap().is_empty()
            && models_from_session_setup(response, &refs).is_empty()
    }

    /// New or restored session, thread record, first config writes. `None`: the session lists no models.
    async fn open_session_with_models(&self, resume: Option<&str>, open: &OpenParams) -> Result<Option<String>, ClientError> {
        let sent_at = tool_lists::now_ms();
        let (id, response) = match resume {
            None => {
                let result = self.while_agent_writes("session/new", self.session_params(None, open)).await?;
                let id = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| ClientError::History("ACP session/new returned no sessionId.".into()))?;
                (id, result)
            }
            Some(id) => (id.to_string(), self.restore(id, open).await?),
        };
        let lost_models = self.lost_models(&response);
        if resume.is_none() && (open.throwaway || lost_models) {
            self.note_helper_session(&id);
        }
        if lost_models {
            return Ok(None);
        }
        let thread = self.build_thread(&open.cwd, &response, open);
        thread.lock().unwrap().sent = tool_lists::Sent::opened(sent_at);
        // A session opened again after a process stop keeps what it had sent (a released one gets its own in `wake`).
        let stopped = self.take_stopped_prompts(&id);
        if resume.is_some()
            && self.flag("reopenKeepsPrompts") == json!(true)
            && !self.inner.released.lock().unwrap().contains_key(&id)
            && let Some((sent, prompts_since)) = stopped
        {
            let mut guard = thread.lock().unwrap();
            guard.instructions.sent = sent;
            guard.instructions.prompts_since = prompts_since;
        }
        self.apply_config(&thread, &id, open.model.as_deref(), open.effort.as_deref(), false).await?;
        self.add_thread(&id, thread);
        Ok(Some(id))
    }

    /// `thread/resume`: open a stored session again (`session/resume`, or `session/load` when the agent
    /// only loads). A session the agent does not know is reported as `ACP session not found: <id>`.
    /// A thread that is open and idle only gets its model and effort written again.
    pub async fn thread_resume(&self, thread_id: &str, open: &OpenParams) -> Result<String, ClientError> {
        self.initialize().await?;
        self.require_signed_in()?;
        let held = self.thread(thread_id);
        let recovering = held.as_ref().is_some_and(Self::recovering);
        if let Some(held) = held.as_ref().filter(|_| !recovering) {
            let (reopen, keep) = {
                let guard = held.lock().unwrap();
                let roots_changed = self.accepts_additional_directories()
                    && open.workspace_roots_given
                    && guard.workspace_roots.join("\n") != open.workspace_roots.join("\n");
                let idle = guard.mapper.is_none() && !guard.opening;
                let changed = idle && (guard.computer_use_off != open.computer_use_off || roots_changed);
                (changed, !changed)
            };
            if reopen {
                self.close_thread(thread_id).await;
            }
            if keep {
                if let Some(text) = &open.developer_instructions {
                    held.lock().unwrap().instructions.text = text.clone();
                }
                return match self.apply_config(held, thread_id, open.model.as_deref(), open.effort.as_deref(), false).await {
                    Ok(()) => Ok(thread_id.to_string()),
                    Err(error) => Err(self.open_failed(error)),
                };
            }
        }
        self.start_resumed(thread_id, held, recovering, open).await.map_err(|error| self.open_failed(error))
    }

    /// `forcedClose`: Devin closes a session only when told to.
    fn forced_close(&self) -> Value {
        let meta = self.capability(&["agentCapabilities", "sessionCapabilities", "close", "_meta", "cognition.ai/force"]);
        if meta == Some(json!(true)) { json!({"_meta": {"cognition.ai/force": true}}) } else { json!({}) }
    }

    /// `#closeSession` through the thread pool: forget the thread and ask the agent to close the session.
    /// The answer (also an error) is not waited for longer than a normal request.
    async fn close_thread(&self, thread_id: &str) {
        let removed = self.inner.threads.lock().unwrap().remove(thread_id);
        if let Some(thread) = &removed {
            self.note_idle_stop(thread_id, thread);
            self.forget_work(thread_id, thread);
            self.stop_thread_subagents(thread_id);
            self.detach_running_turn(thread_id, thread);
        }
        if removed.is_none() || !self.inner.client.is_running() {
            return;
        }
        let mut params = json!({"sessionId": thread_id});
        if let Some(extra) = self.forced_close().as_object() {
            params.as_object_mut().unwrap().extend(extra.clone());
        }
        let _ = self.inner.client.request("session/close", params).await;
    }

    /// Keep the thread object of a running turn after the app closed the thread: the turn ends when its prompt ends.
    /// Threads whose turns ended are dropped from the list here.
    fn detach_running_turn(&self, thread_id: &str, thread: &Arc<Mutex<Thread>>) {
        let mut detached = self.inner.detached.lock().unwrap();
        detached.retain(|(_, held)| held.lock().unwrap().mapper.is_some());
        if thread.lock().unwrap().mapper.is_some() {
            detached.push((thread_id.to_string(), thread.clone()));
        }
    }

    /// `releaseThread`: the app is done with the thread; its turn context and session go.
    pub async fn release_thread(&self, thread_id: &str) {
        self.inner.released.lock().unwrap().remove(thread_id);
        self.inner.contexts.lock().unwrap().forget(thread_id);
        self.forget_stopped_prompts(thread_id);
        self.close_thread(thread_id).await;
        self.inner.idle_stopped.lock().unwrap().remove(thread_id);
    }

    // ----- idle release (`IdleThreadPool`) -----

    /// `#closesSessions`.
    fn closes_sessions(&self) -> bool {
        self.capability(&["agentCapabilities", "sessionCapabilities", "close"]).is_some_and(|close| close != json!(false))
    }

    /// `IdleThreadPool.add`: the thread is held now; an idle one that is never used is released after the timeout.
    fn add_thread(&self, id: &str, thread: Arc<Mutex<Thread>>) {
        let replaced = self.inner.threads.lock().unwrap().insert(id.to_string(), thread.clone());
        if let Some(replaced) = replaced.filter(|replaced| !Arc::ptr_eq(replaced, &thread))
            && let Some(timer) = replaced.lock().unwrap().idle_timer.take()
        {
            timer.abort();
        }
        self.inner.released.lock().unwrap().remove(id);
        self.arm(id);
    }

    /// `#arm`: start the release timer of an idle thread (only when the agent can load and close sessions).
    fn arm(&self, id: &str) {
        let Some(thread) = self.thread(id) else { return };
        let mut guard = thread.lock().unwrap();
        if let Some(timer) = guard.idle_timer.take() {
            timer.abort();
        }
        if !(self.loads_sessions() && self.closes_sessions()) || guard.background_until.is_some() || guard.after_prompt.holds() {
            return;
        }
        let facade = self.clone();
        let (key, held) = (id.to_string(), thread.clone());
        let after = self.inner.options.idle_release;
        guard.idle_timer = Some(
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                {
                    let mut guard = held.lock().unwrap();
                    guard.idle_timer = None;
                    if guard.mapper.is_some() || guard.opening {
                        return;
                    }
                }
                if facade.thread(&key).is_some_and(|current| Arc::ptr_eq(&current, &held)) {
                    facade.release_idle_thread(&key);
                }
            })
            .abort_handle(),
        );
    }

    /// `holdForTurn`: a running turn keeps the thread.
    fn hold_for_turn(guard: &mut Thread) {
        if let Some(timer) = guard.idle_timer.take() {
            timer.abort();
        }
    }

    /// `markIdle`: the thread finished its work; the oldest idle threads beyond the limit are released.
    fn mark_idle(&self, id: &str) {
        let Some(thread) = self.thread(id) else { return };
        thread.lock().unwrap().idle_since = self.inner.idle_order.fetch_add(1, Ordering::SeqCst);
        self.arm(id);
        self.release_idle_over(self.inner.options.idle_limit);
    }

    fn release_idle_over(&self, limit: usize) {
        let mut idle: Vec<(u64, String)> = self
            .inner
            .threads
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, thread)| {
                let guard = thread.lock().unwrap();
                (guard.idle_timer.is_some() && guard.idle_since > 0 && guard.mapper.is_none() && !guard.opening).then(|| (guard.idle_since, id.clone()))
            })
            .collect();
        idle.sort();
        let count = idle.len().saturating_sub(limit);
        for (_, id) in idle.into_iter().take(count) {
            self.release_idle_thread(&id);
        }
    }

    /// `releaseIdleThreads`: every idle thread whose timer runs is released now.
    pub fn release_idle_threads(&self) {
        self.release_idle_over(0);
    }

    /// `#release`: keep what a reopen needs, forget the thread and close its session without waiting for the answer.
    fn release_idle_thread(&self, id: &str) {
        let Some(thread) = self.inner.threads.lock().unwrap().remove(id) else { return };
        let (open, sent, context_used, prompts_since) = {
            let mut guard = thread.lock().unwrap();
            Self::hold_for_turn(&mut guard);
            (guard.open.clone(), guard.instructions.sent.clone(), guard.context_used, guard.instructions.prompts_since)
        };
        self.note_idle_stop(id, &thread);
        self.forget_work(id, &thread);
        self.stop_thread_subagents(id);
        self.inner.released.lock().unwrap().insert(id.to_string(), Released { open, sent, context_used, prompts_since });
        if self.inner.client.is_running() {
            let mut params = json!({"sessionId": id});
            if let Some(extra) = self.forced_close().as_object() {
                params.as_object_mut().unwrap().extend(extra.clone());
            }
            if let Ok(reply) = self.inner.client.send_request("session/close", params) {
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(30), reply).await;
                });
            }
        }
    }

    /// `#noteIdleStop`: a flavor that restarts its server on reload tells the model about it with the next prompt.
    fn note_idle_stop(&self, id: &str, thread: &Arc<Mutex<Thread>>) {
        if self.flag("restartNoticeOnReload") != json!(true) {
            return;
        }
        let guard = thread.lock().unwrap();
        if guard.mapper.is_some() || guard.background_until.is_some() || guard.after_prompt.holds() {
            return;
        }
        drop(guard);
        if self.held_by_background_subagent(id) {
            return;
        }
        self.inner.idle_stopped.lock().unwrap().insert(id.to_string());
    }

    /// `IdleThreadPool.wake`: a released thread is opened again before it is used.
    async fn wake(&self, thread_id: &str) -> Result<(), ClientError> {
        let known = |facade: &Self| facade.inner.released.lock().unwrap().contains_key(thread_id) && facade.thread(thread_id).is_none();
        if !known(self) {
            return Ok(());
        }
        let _one_at_a_time = self.inner.wake_lock.lock().await;
        if !known(self) {
            return Ok(());
        }
        let (open, kept) = {
            let released = self.inner.released.lock().unwrap();
            let Some(held) = released.get(thread_id) else { return Ok(()) };
            (held.open.clone(), (held.sent.clone(), held.context_used, held.prompts_since))
        };
        self.thread_resume(thread_id, &open).await?;
        if self.flag("reopenKeepsPrompts") == json!(true)
            && let Some(thread) = self.thread(thread_id)
        {
            let mut guard = thread.lock().unwrap();
            guard.instructions.sent = kept.0;
            guard.context_used = kept.1;
            guard.instructions.prompts_since = kept.2;
        }
        Ok(())
    }

    /// `thread/read` with `includeTurns`: the stored conversation, newest turn first. Agents that resume
    /// sessions (instead of loading them) replay nothing, so the list is empty for them.
    pub async fn thread_read(&self, thread_id: &str, open: Option<&OpenParams>) -> Result<Value, ClientError> {
        let empty = || json!({"thread": {"id": thread_id, "turns": []}});
        let Some(open) = open.filter(|o| !o.cwd.is_empty()) else { return Ok(empty()) };
        match self.history_replay(thread_id, open, true).await? {
            Some((fragments, _)) => Ok(assemble_turns(thread_id, &fragments)),
            None => Ok(empty()),
        }
    }

    /// The stored conversation of a session as history fragments (`readHistory`'s replay): the session is
    /// loaded and its updates are folded. `None` when there is nothing to replay (agent resumes instead of
    /// loading, a turn runs, the session is missing). The flag is `hasUpdates`.
    pub async fn history_replay(&self, thread_id: &str, open: &OpenParams, full: bool) -> Result<Option<(Vec<Fragment>, bool)>, ClientError> {
        self.initialize().await?;
        if self.supports_session_resume() || !self.loads_sessions() {
            return Ok(None);
        }
        let busy = |facade: &AcpFacade| facade.thread(thread_id).is_some_and(|t| t.lock().unwrap().mapper.is_some());
        if self.inner.opening_turns.lock().unwrap().contains_key(thread_id) || busy(self) {
            return Ok(None);
        }
        self.inner.replays.lock().unwrap().insert(thread_id.to_string(), Replay { state: HistoryReplay::new(full), fragments: Vec::new() });
        let opened = self.thread_resume(thread_id, open).await;
        self.settle().await;
        let replay = self.inner.replays.lock().unwrap().remove(thread_id);
        if !busy(self) {
            self.mark_idle(thread_id);
        }
        match opened {
            Ok(_) => {}
            Err(error) if error.to_string().starts_with("ACP session not found") => return Ok(None),
            Err(error) => return Err(error),
        }
        let Some(mut replay) = replay else { return Ok(None) };
        let last = replay.state.finish_turn();
        replay.fragments.extend(last);
        let updates = replay.state.has_updates();
        Ok(Some((replay.fragments, updates)))
    }

    // ----- turns -----

    /// `turn/start`: send `text` as a prompt. Returns the turn id; the events follow on the stream.
    pub async fn turn_start(&self, thread_id: &str, text: &str) -> Result<String, ClientError> {
        self.turn_start_blocks(thread_id, json!([{"type": "text", "text": text}])).await
    }

    /// `turn/start` with ACP content blocks.
    pub async fn turn_start_blocks(&self, thread_id: &str, blocks: Value) -> Result<String, ClientError> {
        self.turn_start_with(thread_id, TurnParams { blocks, ..TurnParams::default() }).await
    }

    /// `turn/start`: settings first (model, effort, session settings), then the prompt.
    pub async fn turn_start_with(&self, thread_id: &str, params: TurnParams) -> Result<String, ClientError> {
        let _opening = self.open_turn(thread_id);
        self.wake(thread_id).await?;
        let thread = self.thread(thread_id).ok_or_else(|| ClientError::NotRunning(format!("Unknown ACP session: {thread_id}")))?;
        let replay = thread.lock().unwrap().background_replay.clone();
        if let Some(mut replay) = replay {
            let _ = replay.wait_for(|done| *done).await;
        }
        let thread = if Self::recovering(&thread) {
            self.reopen_thread(thread_id, &thread).await?;
            self.thread(thread_id).ok_or_else(|| ClientError::NotRunning(format!("Unknown ACP session: {thread_id}")))?
        } else {
            thread
        };
        {
            let mut guard = thread.lock().unwrap();
            if let Some(mapper) = guard.mapper.as_ref() {
                let own = mapper.is_unprompted() || mapper.is_wake();
                return Err(if own { ClientError::TurnActive(self.inner.label.clone()) } else { message_error(text::TURN_ACTIVE) });
            }
            if guard.opening {
                return Err(message_error(text::TURN_ACTIVE));
            }
            guard.opening = true;
        }
        let prepared = self.apply_turn_settings(&thread, thread_id, &params, true).await;
        if let Err(error) = prepared {
            thread.lock().unwrap().opening = false;
            self.arm(thread_id);
            return Err(error);
        }
        let mut params = params;
        if let Some(items) = params.input.take() {
            match self.blocks_for(&items) {
                Ok(blocks) => params.blocks = blocks,
                Err(error) => {
                    // The TS client already announced the settings when it reads the attachments.
                    let announced = {
                        let mut guard = thread.lock().unwrap();
                        guard.opening = false;
                        TurnMapper::new(TurnOptions {
                            thread_id: thread_id.to_string(),
                            turn_id: String::new(),
                            flavor: self.inner.flavor,
                            label: self.inner.label.clone(),
                            config_options: guard.config_options.clone(),
                            context_used: guard.context_used,
                            answer_optional: false,
                        })
                        .start()
                        .into_iter()
                        .take(1)
                        .collect::<Vec<_>>()
                    };
                    self.emit_all(announced);
                    self.arm(thread_id);
                    return Err(error);
                }
            }
        }
        let turn_id = params.turn_id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let (start, reply, prompt, serial) = {
            let mut guard = thread.lock().unwrap();
            guard.opening = false;
            let mapper = TurnMapper::new(TurnOptions {
                thread_id: thread_id.to_string(),
                turn_id: turn_id.clone(),
                flavor: self.inner.flavor,
                label: self.inner.label.clone(),
                config_options: guard.config_options.clone(),
                context_used: guard.context_used,
                answer_optional: params.answer_optional,
            })
            .with_subagents(self.subagent_hook());
            let mut mapper = mapper;
            // Only a model of a custom endpoint gets the endpoint's silence limit (`customEndpoint(model)?.stallMs`).
            guard.endpoint_stall = params
                .opencode
                .as_ref()
                .and_then(|facts| facts.endpoint.as_ref())
                .map(|_| Duration::from_millis(crate::opencode_config::CUSTOM_ENDPOINT_SILENCE_MS));
            guard.endpoint_models = params.opencode.as_ref().map(|facts| facts.endpoint_models.clone()).unwrap_or_default();
            if self.inner.flavor == Flavor::OpenCode {
                let mut facts = params.opencode.clone().unwrap_or_default();
                facts.model = facts.model.or_else(|| guard.current_model.clone());
                facts.remote = self.inner.options.opencode_remote;
                mapper.set_opencode_facts(facts, self.inner.options.opencode.clone());
            }
            if let Some(facts) = self.gemini_facts(&guard.open) {
                mapper.set_gemini_facts(facts);
            }
            mapper.know_commands(guard.after_prompt.commands());
            let mut start = mapper.start();
            guard.started_at = self.next_started_at();
            let blocks = self.with_turn_context(thread_id, &mut guard, &params.blocks);
            let prompt = json!({"sessionId": thread_id, "prompt": blocks});
            guard.sent.prompt();
            let reply = self.inner.client.send_request("session/prompt", prompt.clone())?;
            let reply = Self::tracked(&thread, &mut guard, reply);
            guard.after_prompt.ends_with_commands = params.wake_after_commands;
            let waited = Self::show_wait(thread_id, &mut guard, false);
            let turn_started = start.len() - 1;
            start.splice(turn_started..turn_started, waited);
            let serial = Self::begin_turn(&mut guard, mapper);
            Self::hold_for_turn(&mut guard);
            guard.last_activity = Instant::now();
            guard.steer_replies.clear();
            (start, reply, prompt, serial)
        };
        self.emit_all(start);
        self.watch_stall(thread_id, &thread, serial, &turn_id);
        let facade = self.clone();
        let session = thread_id.to_string();
        let turn = turn_id.clone();
        let resend = stale::Resend {
            prompt,
            params: TurnParams { model: params.model, effort: params.effort, session_settings: params.session_settings, ..TurnParams::default() },
        };
        let held = thread.clone();
        tokio::spawn(async move { facade.finish_turn(session, turn, held, serial, reply, resend).await });
        Ok(turn_id)
    }

    /// The text blocks in front of the prompt: developer instructions, then the turn context (`#prepareTurn`).
    fn with_turn_context(&self, thread_id: &str, thread: &mut Thread, blocks: &Value) -> Value {
        let command = blocks
            .get(0)
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .and_then(|b| b.get("text").and_then(Value::as_str))
            .is_some_and(crate::acp_context::is_slash_command);
        let mut contexts = self.inner.contexts.lock().unwrap();
        let reload = !command && self.inner.idle_stopped.lock().unwrap().remove(thread_id);
        let context = crate::acp_context::ThreadContext { context: &mut contexts, thread_id, redactor: &self.inner.redactor };
        let prefix = crate::acp_context::prompt_prefix(&mut thread.instructions, context, command, thread.context_used, reload);
        let mut all: Vec<Value> = prefix.into_iter().map(|text| json!({"type": "text", "text": text})).collect();
        all.extend(blocks.as_array().cloned().unwrap_or_default());
        Value::Array(all)
    }

    /// The prompt blocks for the `input` of a request (`promptBlocks`).
    pub fn blocks_for(&self, input: &[Value]) -> Result<Value, ClientError> {
        let override_bytes = self.flag("promptMediaBase64Bytes").as_u64().map(|n| n as usize);
        let media = PromptMedia {
            accepts_audio: self.capability(&["agentCapabilities", "promptCapabilities", "audio"]) == Some(json!(true)),
            base64_bytes: override_bytes.unwrap_or(MEDIA_BASE64_BYTES),
        };
        prompt_blocks(input, &media).map(Value::Array).map_err(message_error)
    }

    async fn finish_turn(&self, session: String, turn: String, thread: Arc<Mutex<Thread>>, serial: u64, reply: Reply, resend: stale::Resend) {
        let mut result = self.prompt_answer_or_lost(&session, &thread, serial, reply, &resend).await;
        if self.discards_lost_turn(&result, &session, &thread, serial).await {
            result = self.prompt_again(&session, &thread, serial, &resend).await;
        }
        if self.reopens_stale_session(&result, &session, &turn) {
            result = self.send_after_stale_session(&session, &turn, &thread, serial, &resend).await;
        }
        if self.server_ended(&result).await {
            result = Err(RpcError::Closed("closed".into()).into());
        }
        // Updates sent before the answer must be mapped first.
        self.settle().await;
        if !self.is_live(&session, &thread) {
            return;
        }
        while let Some(again) = self.answer_without_failed_server(&session, &thread, serial, &result, &resend).await {
            result = again;
            self.settle().await;
        }
        let Some(retried) = self.retry_unstarted(&session, &thread, serial, result, &resend).await else { return };
        let Some(result) = self.last_answer(&session, &thread, serial, retried, &resend).await else { return };
        self.end_turn(session, thread, serial, result).await;
    }

    /// `#completeTurn` with the last answer of the turn.
    async fn end_turn(&self, session: String, thread: Arc<Mutex<Thread>>, serial: u64, result: Result<Value, ClientError>) {
        let checked = match &result {
            Ok(response) => self.check_saved_sign_in(&thread, serial, response).await,
            Err(_) => None,
        };
        let page = self.account_page(&thread, serial, &result).await;
        let mut refused = None;
        let mut failing = result.as_ref().err().and_then(|error| self.failing_process(error));
        let mut lost = result.as_ref().err().is_some_and(|error| self.not_found(error, &session));
        let current = self.is_current(&session, &thread);
        let notes = {
            let mut guard = thread.lock().unwrap();
            if guard.turn_serial != serial {
                return;
            }
            let Some(mut mapper) = guard.mapper.take() else { return };
            if checked.is_some() && mapper.is_completing() {
                guard.mapper = Some(mapper);
                return;
            }
            failing = failing.filter(|_| !mapper.is_stopped());
            lost &= !mapper.is_stopped();
            mapper.set_account_page(page);
            if self.ran_without_tools(&session, &mut guard) {
                mapper.miss_tools();
            }
            let left = Self::work_left(&guard, &mapper);
            let notes = match (checked, result) {
                (Some((failure, refusal)), _) if !mapper.is_stopped() => match refusal {
                    Some(refusal) => {
                        refused = Some(refusal);
                        mapper.finish_signed_out(self.inner.options.sign_in_message.clone())
                    }
                    None => mapper.finish_empty_answer(failure),
                },
                (_, Ok(response)) => mapper.finish_response(&response),
                (_, Err(error)) => match request_error(&error) {
                    Some(error) => mapper.finish_error(error),
                    None => mapper.finish_failure(&error.to_string()),
                },
            };
            guard.config_options = mapper.config_options().to_vec();
            guard.context_used = mapper.context_used();
            guard.needs_resume |= mapper.failed_without_tools();
            lost |= mapper.session_lost();
            Self::note_turn_end(&mut guard, &notes);
            let mut notes = self.with_history(guard.started_at, &mapper, notes);
            if current {
                self.keep_work(&session, &thread, &mut guard, &mapper, left, &mut notes);
            }
            (notes, mapper.sign_in_lost(), mapper.take_diagnostics(), mapper.take_failed_server())
        };
        for text in notes.2 {
            self.emit(FacadeEvent::Diagnostic(text));
        }
        self.emit_turn_end(&session, Some(&thread), notes.0);
        if let Some((name, reason)) = notes.3 {
            self.emit(FacadeEvent::Notification(Notification {
                method: MCP_SERVER_FAILED_METHOD.into(),
                params: json!({"threadId": session, "name": name, "reason": reason}),
            }));
        }
        if refused == Some(crate::kimi::Refusal::Lasting) {
            *self.inner.signed_in.lock().unwrap() = false;
            self.inner.sign_in_lost.store(true, Ordering::SeqCst);
            self.end_agent_process(self.inner.options.sign_in_message.clone());
        } else if notes.1 {
            self.inner.sign_in_lost.store(true, Ordering::SeqCst);
            self.end_agent_process(text::with_provider(text::ACP_SIGN_IN_LOST, &self.inner.label));
        } else {
            if self.is_current(&session, &thread) {
                if lost {
                    self.forget_missing_session(&session);
                } else {
                    self.mark_idle(&session);
                }
            }
            if let Some((message, answered_first)) = failing {
                self.end_failing_process(&session, message, answered_first);
            }
        }
    }

    /// `readVerificationLink`: the page on which Google verifies the account, when that can be why the turn failed.
    async fn account_page(&self, thread: &Arc<Mutex<Thread>>, serial: u64, result: &Result<Value, ClientError>) -> Option<String> {
        let account = self.inner.options.gemini.as_ref()?.account.clone()?;
        let error = result.as_ref().err().map(request_error);
        let answer = match (result, &error) {
            (Ok(response), _) => Ok(response),
            (Err(_), Some(Some(error))) => Err(error),
            _ => return None,
        };
        let asks = {
            let guard = thread.lock().unwrap();
            guard.turn_serial == serial && guard.mapper.as_ref().is_some_and(|mapper| mapper.may_need_account_page(answer))
        };
        if !asks {
            return None;
        }
        tokio::task::spawn_blocking(move || account.read_validation_link()).await.ok().flatten()
    }

    fn report_usage(&self, thread: &Arc<Mutex<Thread>>, response: &Value) {
        let notes = thread.lock().unwrap().mapper.as_ref().map(|m| m.prompt_usage_notes(response)).unwrap_or_default();
        self.emit_all(notes);
    }

    /// `turn/steer`: add a message to the running turn `expected_turn`. Agents that steer through the
    /// extension use it; agents that take a prompt in a running turn get one. Refused with the
    /// "active turn changed" text when the turn ended, was stopped, waits for the user, or is another. A message
    /// (`message_id`) that the agent took and did not read before the turn ends comes back in `turn.unreadSteers`.
    pub async fn turn_steer(
        &self,
        thread_id: &str,
        expected_turn: &str,
        message_id: Option<&str>,
        blocks: Value,
    ) -> Result<String, ClientError> {
        let extension = self.steer_extension();
        if !extension && !self.steers_by_prompt() {
            return Err(message_error(text::STEER_UNSUPPORTED));
        }
        let changed = || message_error(text::STEER_TURN_CHANGED);
        let thread = self.thread(thread_id).ok_or_else(changed)?;
        let check = |thread: &Arc<Mutex<Thread>>| -> Result<Option<bool>, ClientError> {
            let guard = thread.lock().unwrap();
            let mapper = guard.mapper.as_ref().ok_or_else(changed)?;
            if mapper.turn_id() != expected_turn
                || mapper.is_stopped()
                || mapper.is_completing()
                || (!extension && (mapper.is_unprompted() || guard.waiting > 0))
            {
                return Err(changed());
            }
            Ok(Some(mapper.answered()))
        };
        let answered = check(&thread)?.unwrap_or(false);
        if !extension && !answered {
            let limit = self.inner.options.first_update.min(STEER_FIRST_UPDATE_WAIT);
            let started = Instant::now();
            while started.elapsed() < limit && !thread.lock().unwrap().mapper.as_ref().is_some_and(|m| m.answered()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        let answered = check(&thread)?.unwrap_or(false);
        if !extension && !answered {
            return Err(changed());
        }
        if extension {
            let track = |step: fn(&mut TurnMapper, &str)| {
                let mut guard = thread.lock().unwrap();
                if let (Some(id), Some(mapper)) = (message_id, guard.mapper.as_mut().filter(|mapper| mapper.turn_id() == expected_turn)) {
                    step(mapper, id);
                }
            };
            track(TurnMapper::steer_sent);
            if let Err(error) = self.send_steer(thread_id, message_id, &blocks).await {
                track(TurnMapper::steer_refused);
                return Err(error);
            }
            check(&thread)?;
            track(TurnMapper::steer_taken);
        } else {
            self.steer_with_prompt(thread_id, &thread, &blocks).await?;
        }
        let mut guard = thread.lock().unwrap();
        guard.last_activity = Instant::now();
        guard.model_retries = 0;
        Ok(expected_turn.to_string())
    }

    /// `#steerByPrompt`: the turn ends with the answer of the last prompt. An agent that does not say that it takes such
    /// a prompt (`steerByPromptSince`) can refuse it at once; the message then waits in the queue.
    async fn steer_with_prompt(&self, thread_id: &str, thread: &Arc<Mutex<Thread>>, blocks: &Value) -> Result<(), ClientError> {
        let number = self.inner.steer_number.fetch_add(1, Ordering::SeqCst);
        let working = thread.lock().unwrap().open_prompts > 0;
        let prompt = json!({"sessionId": thread_id, "prompt": blocks});
        let reply = Self::track(thread, self.inner.client.send_request("session/prompt", prompt)?);
        if !self.steers_by_release() || !working {
            thread.lock().unwrap().steer_replies.push_back((number, reply));
            return Ok(());
        }
        let (forward, queued) = oneshot::channel();
        let (first, refused) = oneshot::channel();
        thread.lock().unwrap().steer_replies.push_back((number, queued));
        tokio::spawn(async move {
            let answer = reply.await;
            let _ = first.send(!matches!(answer, Ok(Ok(_))));
            if let Ok(answer) = answer {
                let _ = forward.send(answer);
            }
        });
        if !matches!(tokio::time::timeout(STEER_ANSWER_WAIT, refused).await, Ok(Ok(true))) {
            return Ok(());
        }
        let mut guard = thread.lock().unwrap();
        let waiting = guard.steer_replies.len();
        guard.steer_replies.retain(|(queued, _)| *queued != number);
        if guard.steer_replies.len() == waiting { Ok(()) } else { Err(message_error(text::STEER_TURN_CHANGED)) }
    }

    async fn send_steer(&self, thread_id: &str, message_id: Option<&str>, blocks: &Value) -> Result<(), ClientError> {
        if self.inner.options.grok {
            let (method, params) = grok_account::steer_request(thread_id, message_id, blocks);
            return self.inner.client.request(method, params).await.map(|_| ());
        }
        let (method, params) = steer_request(thread_id, blocks);
        let answer = self.inner.client.request(method, params).await?;
        steer_outcome(&answer).map_err(message_error)
    }

    // ----- app-server style requests -----

    /// One request in the app's Codex-shaped protocol (what `AcpAgentClient.request` serves): `initialize`,
    /// `model/list`, `thread/start`, `thread/resume`, `thread/read`, `turn/start`, `turn/steer`,
    /// `turn/interrupt`. Other methods are refused with an error so the caller can use its own client.
    pub async fn request(&self, method: &str, params: &Value) -> Result<Value, ClientError> {
        self.request_with_timeout(method, params, None).await
    }

    /// [`Self::request`] with the app's time limit for the request (`timeoutMs`). `codebotAgentEnvironment` in the
    /// params replaces the agent environment of the Kimi readers.
    pub async fn request_with_timeout(&self, method: &str, params: &Value, timeout: Option<Duration>) -> Result<Value, ClientError> {
        if !self.inner.client.is_running() {
            return Err(ClientError::NotRunning("ACP client is not running.".into()));
        }
        if let (Some(kimi), Some(env)) = (&self.inner.options.kimi, params.get("codebotAgentEnvironment").and_then(Value::as_object)) {
            kimi.set_agent_env(env.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect());
        }
        if let Some(opencode) = &self.inner.options.opencode {
            if let Some(env) = params.get("codebotAgentEnvironment").and_then(Value::as_object) {
                opencode.set_agent_env(env.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect());
            }
            if let Some(key) = params.get("codebotOpenCodeKey") {
                opencode.set_api_key(key.as_str().map(str::to_string));
            }
        }
        let encodes = self.inner.options.encodes_model_ids;
        let text_of = |key: &str| {
            let value = params.get(key).and_then(Value::as_str).map(str::to_string);
            if encodes && key == "model" { value.map(|model| crate::cline_models::provider_model_value(&model)) } else { value }
        };
        let required = |key: &str| text_of(key).ok_or_else(|| message_error(format!("{method} needs {key}.")));
        let open = || -> Result<OpenParams, ClientError> {
            let strings = |key: &str| -> Vec<String> {
                params.get(key).and_then(Value::as_array).map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
            };
            let list = |key: &str| params.get(key).and_then(Value::as_array).cloned();
            Ok(OpenParams {
                cwd: required("cwd")?,
                workspace_roots: strings("runtimeWorkspaceRoots"),
                workspace_roots_given: params.get("runtimeWorkspaceRoots").is_some_and(Value::is_array),
                model: text_of("model").filter(|m| !m.is_empty()),
                effort: text_of("effort").filter(|m| !m.is_empty()),
                dynamic_tools: list("dynamicTools").unwrap_or_default().into_iter().filter(is_dynamic_namespace).collect(),
                mcp_servers: list("codebotMcpServers"),
                bridge_servers: list("codebotBridgeServers").unwrap_or_default(),
                developer_instructions: text_of("developerInstructions"),
                computer_use_off: params.get("computerUse").and_then(Value::as_bool) == Some(false),
                throwaway: params.get("ephemeral").and_then(Value::as_bool) == Some(true),
                left_out: Vec::new(),
            })
        };
        let input = || params.get("input").and_then(Value::as_array).cloned().unwrap_or_default();
        match method {
            "initialize" => {
                self.initialize_within(timeout).await?;
                Ok(json!({}))
            }
            "account/read" => {
                if self.inner.options.grok && self.is_signed_in() {
                    let limit = timeout.unwrap_or(self.inner.options.request_timeout);
                    let read = self.inner.client.request_with_timeout(grok_account::ACCOUNT_METHOD, json!({}), limit).await;
                    self.set_account(read.ok().map(|answer| grok_account::account(&answer)));
                }
                Ok(self.account_read())
            }
            "account/rateLimits/read" => {
                self.initialize().await?;
                let timeout = timeout.unwrap_or(self.inner.options.request_timeout);
                if let Some(kimi) = self.inner.options.kimi.clone().filter(|_| self.is_signed_in()) {
                    self.kimi_rate_limits(kimi, timeout).await
                } else if let Some(opencode) = self.inner.options.opencode.clone().filter(|_| self.is_signed_in()) {
                    self.own_rate_limits(move || opencode.read_rate_limits(), timeout).await
                } else if let Some(account) =
                    self.inner.options.gemini.as_ref().and_then(|gemini| gemini.account.clone()).filter(|_| self.is_signed_in())
                {
                    let model = text_of("model");
                    self.own_rate_limits(move || Ok(account.read_rate_limits(model.as_deref())), timeout).await
                } else if let Some(cursor) = self.inner.options.cursor.clone().filter(|_| self.is_signed_in()) {
                    self.own_rate_limits(move || cursor.read_rate_limits(), timeout).await
                } else if self.inner.options.grok && self.is_signed_in() {
                    let answer = self.inner.client.request_with_timeout(grok_account::LIMITS_METHOD, json!({}), timeout).await?;
                    Ok(grok_account::rate_limits(&answer))
                } else {
                    Ok(json!({"rateLimits": null, "rateLimitsByLimitId": null}))
                }
            }
            "plugin/list" => Ok(json!({"marketplaces": []})),
            "codebot/capabilities" => Ok(json!({
                "imageInput": self.capability(&["agentCapabilities", "promptCapabilities", "image"]) == Some(json!(true)),
                "reopensSessions": self.supports_session_resume() || self.loads_sessions(),
            })),
            "codebot/toolCall" => {
                let start = params.get("phase").and_then(Value::as_str) == Some("start");
                self.bridge_call(&required("threadId")?, &required("turnId")?, start);
                Ok(json!({}))
            }
            "thread/compact/start" => Ok(json!({})),
            "model/list" => {
                if params.get("codebotStartModels").and_then(Value::as_bool) == Some(true) {
                    self.initialize_within(timeout).await?;
                    return Ok(self.model_list_value());
                }
                self.model_list_within(timeout).await
            }
            "thread/start" => {
                self.initialize().await?;
                let id = self.thread_start_with(&open()?).await?;
                self.set_turn_context(&id, params, false);
                Ok(json!({"thread": {"id": id}}))
            }
            "thread/resume" => {
                let asked = required("threadId")?;
                let id = self.thread_resume(&asked, &open()?).await.map_err(|error| self.lost_server(&asked, error))?;
                self.set_turn_context(&id, params, id == asked);
                Ok(json!({"thread": {"id": id}}))
            }
            "thread/read" => {
                let id = required("threadId")?;
                if params.get("includeTurns").and_then(Value::as_bool) == Some(true) {
                    let open = text_of("cwd").map(|_| open()).transpose()?;
                    self.thread_read(&id, open.as_ref()).await
                } else {
                    Ok(json!({"thread": {"id": id, "turns": []}}))
                }
            }
            "turn/start" => {
                let thread = required("threadId")?;
                let id = self
                    .turn_start_with(
                        &thread,
                        TurnParams {
                            blocks: Value::Null,
                            input: Some(input()),
                            model: text_of("model").filter(|m| !m.is_empty()),
                            effort: text_of("effort").filter(|m| !m.is_empty()),
                            session_settings: params.get("sessionSettings").and_then(Value::as_object).cloned(),
                            answer_optional: params.get("answerOptional").and_then(Value::as_bool) == Some(true),
                            turn_id: text_of("clientTurnId").or_else(|| text_of("clientUserMessageId")),
                            opencode: params.get("codebotOpenCode").map(crate::acp_opencode::OpenCodeTurnFacts::from_json),
                            wake_after_commands: params.get("wakeAfterCommands").and_then(Value::as_bool) == Some(true),
                        },
                    )
                    .await
                    .map_err(|error| self.lost_session(&thread, self.lost_server(&thread, error)))?;
                Ok(json!({"turn": {"id": id, "status": "inProgress"}}))
            }
            "turn/steer" => {
                let message = text_of("clientUserMessageId").filter(|id| !id.is_empty());
                let (thread, turn) = (required("threadId")?, required("expectedTurnId")?);
                let id = self.turn_steer(&thread, &turn, message.as_deref(), self.blocks_for(&input())?).await?;
                Ok(json!({"turnId": id}))
            }
            "turn/interrupt" => self.turn_interrupt(&required("threadId")?, text_of("turnId").as_deref()),
            "codebot/sessionSettings/read" => {
                self.wake(&required("threadId")?).await?;
                self.session_settings_read(&required("threadId")?)
            }
            "codebot/sessionSettings/set" => {
                self.wake(&required("threadId")?).await?;
                let value = params.get("value").cloned().unwrap_or(Value::Null);
                self.session_setting_set(&required("threadId")?, &required("configId")?, &value).await
            }
            "codebot/currentModel" => {
                let model = self.thread(&required("threadId")?).and_then(|t| t.lock().unwrap().current_model.clone());
                Ok(json!({"model": model}))
            }
            "codebot/markStopped" => {
                // `markTurnsStoppedForShutdown`: running turns end as stopped, not failed.
                for thread in self.inner.threads.lock().unwrap().values() {
                    if let Some(mapper) = thread.lock().unwrap().mapper.as_mut() {
                        mapper.mark_stopped();
                    }
                }
                Ok(json!({}))
            }
            "codebot/historyFragments" => {
                let id = required("threadId")?;
                let full = params.get("items").and_then(Value::as_str) == Some("full");
                let before = self.thread(&id);
                let replay = self.history_replay(&id, &open()?, full).await?;
                let opened = match (before, self.thread(&id)) {
                    (None, Some(_)) => true,
                    (Some(before), Some(after)) => !Arc::ptr_eq(&before, &after),
                    _ => false,
                };
                Ok(match replay {
                    None => json!({"fragments": null, "opened": opened}),
                    Some((fragments, updates)) => json!({
                        "opened": opened,
                        "hasUpdates": updates,
                        "fragments": fragments.iter().map(|f| {
                            let mut value = json!({"turnId": f.turn_id, "items": f.items, "complete": f.complete});
                            if let Some(at) = f.started_at { value["startedAt"] = json!(at); }
                            value
                        }).collect::<Vec<_>>(),
                    }),
                })
            }
            "codebot/releaseIdle" => {
                self.release_idle_threads();
                Ok(json!({}))
            }
            "codebot/usageText" => {
                let text = self.read_usage_text(&required("prompt")?).await?;
                Ok(json!({"text": text}))
            }
            "codebot/releaseThread" => {
                self.release_thread(&required("threadId")?).await;
                Ok(json!({}))
            }
            other => Err(message_error(format!("The Rust ACP facade does not serve {other}."))),
        }
    }

    /// `TurnContext.set` after a thread opened.
    fn set_turn_context(&self, thread_id: &str, params: &Value, resumed: bool) {
        self.inner.contexts.lock().unwrap().set(thread_id, params, resumed);
    }

    // ----- stall clock -----

    fn stall_limit(&self, endpoint: Option<Duration>) -> Duration {
        let flavor = self.inner.flavor;
        let own = self.inner.options.turn_stall;
        let base = endpoint
            .or(own)
            .or_else(|| flavor_value(flavor, "turnStallMs").as_u64().map(Duration::from_millis))
            .unwrap_or(DEFAULT_TURN_STALL);
        if flavor == Flavor::OpenCode { base.mul_f64(MODEL_RETRY_GRACE) } else { base }
    }

    /// `#silenceLimit`: how long the turn may stay silent; `None` means never (it waits for the user, or
    /// runs a tool and the flavor sets no limit for that).
    fn silence_limit(&self, waiting: usize, open_tools: usize, bridge_calls: usize, limit: Duration) -> Option<Duration> {
        if waiting > 0 {
            return None;
        }
        if open_tools == 0 {
            return Some(limit);
        }
        if bridge_calls > 0 {
            return None;
        }
        flavor_value(self.inner.flavor, "openToolStallMs").as_u64().map(|ms| limit.max(Duration::from_millis(ms)))
    }

    /// `customEndpoint(thread.currentModelId)?.stallMs`, read again on each check: the session's current model (a
    /// model switch, or OpenCode's default model) decides whether the custom endpoint limit applies.
    fn live_endpoint_stall(guard: &Thread) -> Option<Duration> {
        if guard.endpoint_models.is_empty() {
            return guard.endpoint_stall;
        }
        let options = guard.mapper.as_ref().map_or(guard.config_options.as_slice(), |mapper| mapper.config_options());
        let model = options
            .iter()
            .find(|option| option.get("category").and_then(Value::as_str) == Some("model"))
            .and_then(|option| option.get("currentValue"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| guard.current_model.clone());
        model
            .filter(|model| guard.endpoint_models.iter().any(|id| id == model))
            .map(|_| Duration::from_millis(crate::opencode_config::CUSTOM_ENDPOINT_SILENCE_MS))
    }

    fn watch_stall(&self, thread_id: &str, held: &Arc<Mutex<Thread>>, serial: u64, turn_id: &str) {
        let facade = self.clone();
        let session = thread_id.to_string();
        let thread = held.clone();
        let turn = turn_id.to_string();
        let started = std::time::SystemTime::now();
        tokio::spawn(async move {
            let mut answered: Option<Instant> = None;
            loop {
                if !facade.is_live(&session, &thread) {
                    return;
                }
                let limit = facade.stall_limit(Self::live_endpoint_stall(&thread.lock().unwrap()));
                if facade.flag("promptOpenForBackgroundTasks") == json!(true) {
                    let silent = {
                        let guard = thread.lock().unwrap();
                        if !guard.mapper.as_ref().is_some_and(|m| guard.turn_serial == serial && !m.is_completing() && !m.is_stopped()) {
                            return;
                        }
                        let silent = guard.last_activity.elapsed();
                        answered.map_or(silent, |answered| silent.min(answered.elapsed()))
                    };
                    if silent < limit {
                        tokio::time::sleep(limit - silent).await;
                        continue;
                    }
                    if facade.end_if_unresponsive().await {
                        return;
                    }
                    answered = Some(Instant::now());
                    if facade.end_silent_turn(&session, &thread, serial, &turn, started) {
                        return;
                    }
                    continue;
                }
                let (silent, silence) = {
                    let guard = thread.lock().unwrap();
                    let Some(mapper) = guard.mapper.as_ref().filter(|m| guard.turn_serial == serial && !m.is_completing() && !m.is_stopped()) else {
                        return;
                    };
                    (guard.last_activity.elapsed(), facade.silence_limit(guard.waiting, mapper.open_tool_count(), guard.bridge_calls, limit))
                };
                match silence {
                    Some(silence) if silent >= silence => {
                        facade.end_stalled_turn(&session, &thread, serial, &turn, silent);
                        return;
                    }
                    Some(silence) => tokio::time::sleep((silence - silent).min(limit)).await,
                    None => tokio::time::sleep(limit).await,
                }
            }
        });
    }
}
