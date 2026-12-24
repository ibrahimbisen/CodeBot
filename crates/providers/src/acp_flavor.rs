//! ACP CLI "flavors": the per-agent quirks of `src/backend/acp-flavor*.ts`, as data and pure
//! predicates. The TS flavor is an object of closures; here a [`Flavor`] value answers the same
//! questions. Conformance: `tests/acp_helpers.rs` against `tests/fixtures/acp-helpers.cases.json`.
//!
//! Not here: the Antigravity `sdkHarness` (answer-text failures, log reading; only the request-error path of
//! `turnFailure` is here) and the Grok media tools.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Value};

use crate::acp_config::js_trim;

/// A JSON-RPC error as the ACP SDK's `RequestError`.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RequestError {
    pub fn new(code: i64, message: impl Into<String>, data: Option<Value>) -> Self {
        Self { code, message: message.into(), data }
    }

    fn data_str(&self, key: &str) -> Option<&str> {
        self.data.as_ref()?.get(key)?.as_str()
    }
}

/// What a flavor predicate may be asked about: a request error, the string `"refusal"`
/// the client throws when the agent stops without a reason, or any other error text.
#[derive(Debug, Clone, PartialEq)]
pub enum FlavorError<'a> {
    Request(&'a RequestError),
    Refusal,
    Other(&'a str),
}

impl FlavorError<'_> {
    fn request(&self) -> Option<&RequestError> {
        match self {
            FlavorError::Request(e) => Some(e),
            _ => None,
        }
    }

    /// `errorText`: message plus JSON of `data`.
    pub fn text(&self) -> String {
        match self {
            FlavorError::Request(e) => match &e.data {
                Some(data) => format!("{} {}", e.message, data),
                None => e.message.clone(),
            },
            FlavorError::Refusal => "refusal".into(),
            FlavorError::Other(text) => (*text).into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Default,
    Cline,
    Copilot,
    Grok,
    Hermes,
    Cursor,
    Antigravity,
    Kimi,
    Devin,
    Mistral,
    OpenCode,
    CustomOmp,
    CustomHermes,
    CustomKimi,
    CustomKiro,
    Custom,
}

/// `customAgentFlavor`: the flavor of a user supplied ACP command (base name, no `.exe|.cmd|.bat`).
pub fn custom_agent_flavor(command: &str) -> Flavor {
    let base = command.rsplit(['\\', '/']).next().unwrap_or(command).to_lowercase();
    let name = ["exe", "cmd", "bat"]
        .iter()
        .find_map(|ext| base.strip_suffix(&format!(".{ext}")))
        .unwrap_or(&base);
    match name {
        "omp" => Flavor::CustomOmp,
        "hermes" => Flavor::CustomHermes,
        "kimi" => Flavor::CustomKimi,
        "kiro-cli" => Flavor::CustomKiro,
        _ => Flavor::Custom,
    }
}

/// A flavor by the key the app sends: a built-in agent name, or the command of a custom agent.
pub fn flavor_from_key(key: &str) -> Flavor {
    if let Some(command) = key.strip_prefix("custom:") {
        return custom_agent_flavor(command);
    }
    match key {
        "default" => Flavor::Default,
        "cline" => Flavor::Cline,
        "copilot" => Flavor::Copilot,
        "grok" => Flavor::Grok,
        "hermes" => Flavor::Hermes,
        "cursor" => Flavor::Cursor,
        "antigravity" => Flavor::Antigravity,
        "kimi" => Flavor::Kimi,
        "devin" => Flavor::Devin,
        "mistral" => Flavor::Mistral,
        "opencode" => Flavor::OpenCode,
        command => custom_agent_flavor(command),
    }
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("flavor regex"))
}

macro_rules! regex_fn {
    ($name:ident, $pattern:expr) => {
        fn $name() -> &'static Regex {
            static CELL: OnceLock<Regex> = OnceLock::new();
            re(&CELL, $pattern)
        }
    };
}

regex_fn!(copilot_plan_used_up, r"^\s*(?:Add a payment method to continue\.?|Error: You have exceeded your monthly quota(?-u:\b)[^\n]*)\s*$");
regex_fn!(copilot_plan_used_up_text, r"(?-u:\b)Add a payment method to continue(?-u:\b)|(?-u:\b)exceeded your monthly quota(?-u:\b)");
regex_fn!(grok_empty_answer, r"(?-u:\b)empty response from model(?-u:\b)");
regex_fn!(hermes_failure_report, r"^\s*[^\n]+\n\nProvider said: ([^\n]+)");
regex_fn!(hermes_unknown_execution, r"(?-u:\b)unknown_execution(?-u:\b)");
regex_fn!(hermes_unsent, r"\(nothing was submitted\)");
regex_fn!(hermes_gateway, r"^Gateway disconnected(?-u:\b)");
regex_fn!(cursor_stream_failure, r"(?-u:\b)RetriableError: \[(?:canceled|aborted|unavailable|deadline_exceeded)\] ");
regex_fn!(cursor_noise, r"^\s*Error: (?:[A-Za-z0-9_$]+: )?WritableIterable is closed\s*$");
regex_fn!(cursor_sign_in_lost, r"^\n\n(?:Please sign in to continue|Error: \[unauthenticated\] Backend rejected authentication\.[^\n]*)$");
regex_fn!(cursor_plan_used_up, r"^(?:\n\nUpgrade your plan to continue|\s*Add a payment method to continue\.?\s*)$");
regex_fn!(cursor_connection_lost, r"^\s*Error: RetriableError: \[(?:canceled|aborted|unavailable|deadline_exceeded)\] [^\n]*\s*$");
regex_fn!(devin_empty_answer, r"(?-u:\b)The model ended its turn without a response(?-u:\b)");
regex_fn!(session_already_active, r"(?i)(?-u:\b)session is already active(?-u:\b)");
regex_fn!(opencode_out_of_memory, r"(?i)(?-u:\b)out of memory(?-u:\b)|(?-u:\b)insufficient memory(?-u:\b)|(?-u:\b)memory limit exceeded(?-u:\b)");
regex_fn!(opencode_timed_out, r"(?i)(?-u:\b)timed out(?-u:\b)");
regex_fn!(nvidia_not_served, r"(?-u:\b)Function '[^']*': Not found for account(?-u:\b)");
regex_fn!(nvidia_degraded, r"(?i)(?-u:\b)DEGRADED function cannot be invoked(?-u:\b)");
regex_fn!(nvidia_safety, r"(?i)(?-u:\b)input rejected by content safety screening(?-u:\b)");
regex_fn!(missing_finish_reason, r"(?-u:\b)missing_finish_reason(?-u:\b)");
regex_fn!(antigravity_invalid_credentials, r"(?i)(?-u:\b)Request had invalid authentication credentials(?-u:\b)");
regex_fn!(antigravity_invalid_argument, r"(?i)(?-u:\b)Request contains an invalid argument(?-u:\b)");
regex_fn!(antigravity_network, r"(?-u:\b)connection reset by peer(?-u:\b)|(?-u:\b)unexpected EOF(?-u:\b)|(?-u:\b)forcibly closed by the remote host(?-u:\b)");
regex_fn!(antigravity_verification, r"Verification Required|Verification required\. Please complete verification in your browser|Please verify your account in your browser to continue|Verify your account to continue\.|(?-u:\b)VALIDATION_REQUIRED(?-u:\b)");
regex_fn!(antigravity_unreadable_history, r"(?-u:\b)contains invalid UTF-8(?-u:\b)|(?-u:\b)does not match to a display_name(?-u:\b)");
regex_fn!(antigravity_location, r"(?i)(?-u:\b)User location is not supported(?-u:\b)");
regex_fn!(antigravity_capacity, r"(?-u:\b)MODEL_CAPACITY_EX(?:HAUSTED|CEEDED)(?-u:\b)|(?-u:\b)[Nn]o capacity available for model(?-u:\b)");
regex_fn!(antigravity_quota_reached, r"(?i)(?-u:\b)quota(?-u:\b).{0,40}(?-u:\b)reached(?-u:\b)");
regex_fn!(antigravity_resource_exhausted, r"(?-u:\b)RESOURCE_EXHAUSTED(?-u:\b)");
regex_fn!(antigravity_rate_limited, r"(?i)(?-u:\b)(?:status|code|HTTP(?:/[\d.]+)?)\W{0,4}429(?-u:\b)|(?-u:\b)resource has been exhausted(?-u:\b)|(?-u:\b)rate[ _-]?limit|(?-u:\b)too many requests(?-u:\b)|(?-u:\b)quota(?-u:\b).{0,40}(?-u:\b)(?:exceeded|exhausted)(?-u:\b)");
regex_fn!(antigravity_model_unavailable, r"(?i)(?-u:\b)model(?-u:\b).{0,60}(?-u:\b)(?:not found|not supported|does not exist|is unavailable|retired|is no longer (?:available|supported))(?-u:\b)|(?-u:\b)unknown model(?-u:\b)|(?-u:\b)models/\S+ is not found(?-u:\b)|(?-u:\b)(?:status|code|HTTP(?:/[\d.]+)?)\W{0,4}410(?-u:\b)");
regex_fn!(antigravity_unavailable, r"(?-u:\b)(?:UNAVAILABLE|DEADLINE_EXCEEDED)(?-u:\b)");
regex_fn!(antigravity_service_failure, r"(?i)(?-u:\b)(?:status|code|HTTP(?:/[\d.]+)?)\W{0,4}50[0-4](?-u:\b)|(?-u:\b)service unavailable(?-u:\b)|(?-u:\b)overloaded(?-u:\b)|(?-u:\b)deadline exceeded(?-u:\b)|(?-u:\b)internal server error(?-u:\b)");
regex_fn!(antigravity_internal_prefix, r"^(?:RequestError:\s*)?Internal error:\s*");
regex_fn!(kimi_tool_call_turn, r"^[0-9]+:");

/// The flavor regexes the client matches against answer chunks and texts, by TS property name.
pub fn flavor_regex(flavor: Flavor, name: &str) -> Option<&'static Regex> {
    use Flavor::*;
    match (flavor, name) {
        (Copilot, "planUsedUpChunk") => Some(copilot_plan_used_up()),
        (Grok, "emptyAnswerError") => Some(grok_empty_answer()),
        (Hermes | CustomHermes, "failureReport") => Some(hermes_failure_report()),
        (Cursor, "noiseChunk") => Some(cursor_noise()),
        (Cursor, "signInLostChunk") => Some(cursor_sign_in_lost()),
        (Cursor, "planUsedUpChunk") => Some(cursor_plan_used_up()),
        (Cursor, "connectionLostChunk") => Some(cursor_connection_lost()),
        (Devin, "emptyAnswerError") => Some(devin_empty_answer()),
        _ => None,
    }
}

fn is_hermes(f: Flavor) -> bool {
    matches!(f, Flavor::Hermes | Flavor::CustomHermes)
}

fn is_kimi(f: Flavor) -> bool {
    matches!(f, Flavor::Kimi | Flavor::CustomKimi)
}

fn is_custom(f: Flavor) -> bool {
    matches!(f, Flavor::Custom | Flavor::CustomHermes | Flavor::CustomKimi | Flavor::CustomKiro)
}

/// Boolean-like flags of a flavor (`true`, or `"unconfined"` for `relayStdioMcpServers`), as JSON.
pub fn flavor_flag(flavor: Flavor, name: &str) -> Value {
    use Flavor::*;
    let on = match name {
        "authRequiredSignsOut" => matches!(flavor, Kimi | Antigravity),
        "keepModelsOnRefreshFailure" => matches!(flavor, OpenCode | Antigravity),
        "bridgeToolsWithoutCard" | "mcpCallInputNamesServer" | "restartNoticeOnReload" => flavor == Antigravity,
        "processWideModel" => flavor == Cursor,
        "setsConfigOnlyOnChange" => is_hermes(flavor),
        "sessionProcesses" => flavor == Mistral,
        "streamAnswerBeforePromptReturns" => matches!(flavor, OpenCode | Antigravity),
        "thoughtsInsideAnswer" | "childSessionUpdates" | "mcpServersPerDirectory" => flavor == OpenCode,
        "reopenKeepsPrompts" => is_hermes(flavor) || matches!(flavor, OpenCode | Grok | CustomOmp | Antigravity),
        "unsentBackgroundTurns" | "messagePerId" => is_kimi(flavor) || flavor == OpenCode,
        "resendsAnswer" | "catalogAsMcpTools" => is_hermes(flavor),
        "mcpServersLoadWithSession" => flavor == Cursor,
        "mcpToolsFixedAtStart" | "unsentTaskTurns" => is_kimi(flavor),
        "compactsItself" => flavor == Copilot,
        "workspaceAsAdditionalDirectory" => flavor == Mistral,
        "relayStdioMcpServers" => {
            return match flavor {
                Grok | Antigravity => json!("unconfined"),
                Copilot | OpenCode => json!(true),
                _ => Value::Null,
            }
        }
        _ => false,
    };
    if on { json!(true) } else { Value::Null }
}

/// Valued settings of a flavor by TS property name (`null` when unset).
pub fn flavor_value(flavor: Flavor, name: &str) -> Value {
    use Flavor::*;
    match (flavor, name) {
        (Cline, "subagentTools") => json!(["spawn_agent"]),
        (Hermes | CustomHermes, "subagentTools") if flavor == Hermes => json!(["delegate_task"]),
        (Kimi, "subagentTools") => json!(["Agent"]),
        (Copilot, "clientMeta") => json!({"github.com/copilot": {"events": ["session.error", "session.info"]}}),
        (Grok | Kimi, "turnStallMs") => json!(12 * 60_000),
        (Grok | OpenCode | Antigravity, "openToolStallMs") => json!(30 * 60_000),
        (Antigravity, "mcpToolCallLimitMs") => json!(180_000),
        (Antigravity, "contextCompaction") => json!("handoff"),
        (Hermes | CustomHermes, "sessionProcessesBefore") => json!("0.22.3"),
        (Hermes | CustomHermes, "mcpServerLimit") => json!(16),
        (Devin, "steerByPromptCapability") => json!("cognition.ai/midTurnPrompts"),
        (Mistral, "probeCloseDelayMs") => json!(5_000),
        (Mistral, "effortCategories") => json!(["thought_level", "thinking"]),
        (OpenCode, "promptMediaBase64Bytes") => json!(8 * 1024 * 1024),
        (OpenCode, "mcpConnectLimitMs") => json!(30_000),
        (OpenCode, "contextCompaction") => json!("handoff"),
        (CustomKiro, "modelConfigId") => json!("model"),
        (CustomKiro, "mcpToolCallLimitMs") => json!(120_000),
        _ => Value::Null,
    }
}

fn details_is(error: &RequestError, details: &str) -> bool {
    error.data_str("details") == Some(details)
}

fn hermes_session_not_found(error: &RequestError) -> Option<bool> {
    (error.code == -32603 && details_is(error, "not_found")).then_some(true)
}

fn omp_session_not_found(error: &RequestError, session: &str) -> Option<bool> {
    (error.code == -32603).then(|| details_is(error, &format!("Unsupported ACP session: {session}")))
}

fn gemini_session_not_found(error: &RequestError, session: &str) -> Option<bool> {
    if error.code == -32602 && error.message == format!("Session not found: {session}") {
        return Some(true);
    }
    let details = if error.code == -32603 { error.data_str("details") } else { None };
    details
        .is_some_and(|d| d.starts_with(&format!("Invalid session identifier \"{session}\"")))
        .then_some(true)
}

/// `sessionNotFound`: Some(true/false) when the flavor knows the code, None to try generic checks.
pub fn session_not_found(flavor: Flavor, error: &RequestError, session: &str) -> Option<bool> {
    use Flavor::*;
    match flavor {
        Cline => (error.code == -32603).then(|| details_is(error, &format!("session not found: {session}"))),
        Hermes => hermes_session_not_found(error),
        Cursor => (error.code == -32602).then(|| error.data_str("message") == Some(&format!("Session \"{session}\" not found"))),
        Kimi => (error.code == -32602).then(|| error.data_str("session_id") == Some("Session not found")),
        Devin => (error.code == -32016).then(|| error.data_str("cognition.ai/errorKind") == Some("session_not_found")),
        Mistral => (error.code == -32602).then(|| error.data_str("session_id") == Some(session)),
        OpenCode => (error.code == -32602).then(|| {
            let Some(data) = error.data.as_ref().filter(|d| d.is_object()) else { return false };
            if data.get("sessionId").and_then(Value::as_str) != Some(session) {
                return false;
            }
            error.message == format!("Invalid params: session not found: {session}")
                || data.get("cwd").and_then(Value::as_str).is_some_and(|cwd| {
                    error.message == format!("Invalid params: session {session} does not belong to cwd: {cwd}")
                })
        }),
        CustomOmp => omp_session_not_found(error, session),
        CustomHermes => hermes_session_not_found(error).or_else(|| omp_session_not_found(error, session)),
        Custom | CustomKimi | CustomKiro => {
            gemini_session_not_found(error, session).or_else(|| omp_session_not_found(error, session))
        }
        Antigravity => Some(antigravity_session_not_found(error, session)),
        Default | Copilot | Grok => None,
    }
}

/// Antigravity `sessionNotFound`.
fn antigravity_session_not_found(error: &RequestError, session: &str) -> bool {
    if error.code == -32603 && error.message.starts_with(&format!("Failed to read session {session};")) {
        return true;
    }
    if error.code == -32602 && error.message == format!("Session not found: {session}") {
        return true;
    }
    let Some(data) = error.data.as_ref().filter(|d| d.is_object()) else { return false };
    if error.code == -32603 {
        return error.data_str("details") == Some(&format!("Session not found: {session}"));
    }
    error.code == -32002
        && (data.get("sessionId").and_then(Value::as_str) == Some(session)
            || data.get("uri").and_then(Value::as_str) == Some(&format!("session {session}")))
}

fn request_with(error: &FlavorError, code: i64, key: &str, value: &str) -> bool {
    error.request().is_some_and(|e| e.code == code && e.data_str(key) == Some(value))
}

/// Hermes: the gateway behind the agent dropped.
pub fn lost_server_until_restart(flavor: Flavor, error: &FlavorError) -> bool {
    is_hermes(flavor)
        && error.request().is_some_and(|e| {
            e.code == -32603 && e.data_str("details").is_some_and(|d| hermes_gateway().is_match(d))
        })
}

/// Hermes: the agent refuses every message until restarted.
pub fn refuses_until_restart(flavor: Flavor, error: &FlavorError) -> bool {
    is_hermes(flavor) && request_with(error, -32603, "details", "invalid_params")
}

pub fn session_busy(flavor: Flavor, error: &FlavorError) -> bool {
    is_hermes(flavor) && request_with(error, -32603, "details", "session_busy")
}

pub fn config_conflict(flavor: Flavor, error: &FlavorError) -> bool {
    is_hermes(flavor) && request_with(error, -32603, "details", "revision_conflict")
}

pub fn stale_session(flavor: Flavor, error: &FlavorError) -> bool {
    is_kimi(flavor) && request_with(error, -32600, "code", "session.stale")
}

/// Custom agents: "session is already active" (code -32602).
pub fn session_still_active(flavor: Flavor, error: &FlavorError) -> bool {
    is_custom(flavor)
        && error.request().is_some_and(|e| e.code == -32602 && session_already_active().is_match(&error.text()))
}

/// OpenCode: the server is still starting (`ServiceUnavailableError`).
pub fn is_open_code_starting(error: &FlavorError) -> bool {
    request_with(error, -32603, "errorName", "ServiceUnavailableError")
}

pub fn is_open_code_internal_failure(error: &FlavorError) -> bool {
    error.request().is_some_and(|e| e.code == -32603 && e.message == "Internal error: Internal service failure")
}

pub fn still_starting(flavor: Flavor, error: &FlavorError) -> bool {
    flavor == Flavor::OpenCode && is_open_code_starting(error)
}

pub fn server_lost(flavor: Flavor, error: &FlavorError) -> bool {
    flavor == Flavor::OpenCode && request_with(error, -32603, "errorName", "ServerUnavailable")
}

/// Kimi: the model change was not written because `config.toml` is not writable.
pub fn model_set_unsaved(flavor: Flavor, error: &RequestError) -> bool {
    is_kimi_exact(flavor) && error.code == -32603 && error.data_str("details").is_some_and(|d| d.contains("config.toml"))
}

fn is_kimi_exact(f: Flavor) -> bool {
    f == Flavor::Kimi
}

pub fn config_set_unsaved(flavor: Flavor, error: &RequestError) -> bool {
    flavor == Flavor::Mistral && error.code == -32602 && error.message.contains("cannot write config file")
}

/// Messages (English source text of the TS `sourceText` keys).
pub mod text {
    pub const ANTIGRAVITY_VERIFICATION: &str = "Google must verify your account before Gemini can answer. Verify your Google account in a browser, then send your message again.";
    pub const ANTIGRAVITY_LOCATION: &str = "Google does not let Gemini work from the network location of the computer that runs this agent. Use Gemini on another computer, or choose another provider for this agent.\n{detail}";
    pub const ANTIGRAVITY_CAPACITY: &str = "Google has no free capacity for this Gemini model now. Your plan's quota is not the cause. Try again in a few minutes, or choose another model.\n{detail}";
    pub const ANTIGRAVITY_QUOTA: &str = "Google says a Gemini usage limit is reached. The limit can be for one model, so the usage page of your plan can show more left. Choose another Gemini model, or wait for the reset.\n{detail}";
    pub const ANTIGRAVITY_RATE_LIMITED: &str = "Gemini refused the request because a rate limit or the plan's quota is reached. Wait a few minutes or choose another model, then try again.\n{detail}";
    pub const ANTIGRAVITY_MODEL_UNAVAILABLE: &str = "Gemini cannot use this model now. Choose another model, then try again.\n{detail}";
    pub const ANTIGRAVITY_SERVICE_FAILURE: &str = "Google's Gemini service did not complete the request. Try again in a few minutes.\n{detail}";
    pub const ANTIGRAVITY_SIGN_IN_REFUSED: &str = "Google did not accept the Gemini sign-in for this request. Send your message again. If the error continues, reconnect Gemini in Settings.\n{detail}";
    pub const ANTIGRAVITY_REQUEST_REJECTED: &str = "Gemini refused this request. Choose another model, then send your message again. If it fails again, start a new chat.\n{detail}";
    pub const ANTIGRAVITY_NETWORK: &str = "Gemini lost its connection to Google. Send your message again. ({cause})";

    pub const ACP_PLAN_USED_UP: &str = "{provider} says that your plan is used up. Choose another model, or upgrade your {provider} plan.";
    pub const COPILOT_ANSWER_INCOMPLETE: &str = "The model stopped before its answer was complete. Send your message again, or select a different model for this agent.";
    pub const COPILOT_THINKING_REJECTED: &str = "GitHub Copilot could not use this model: the model did not accept its thinking setting. Select a different model for this agent, then send your message again.";
    pub const HERMES_TURN_FAILED: &str = "Hermes could not finish this turn. If its reply gives a reason, do what it says. If not, an MCP server of this agent can be unavailable: check it in Marketplace, Apps, then send your message again.";
    pub const HERMES_REFUSED: &str = "Hermes refused this message before it started. Send it again. If Hermes refuses each message, restart CodeBot on the computer that runs this agent.";
    pub const HERMES_CONNECTION_LOST: &str = "Hermes lost its connection during this message, so it does not know if the work finished. Check what the agent did before you send the message again.";
    pub const ACP_SERVER_LOST: &str = "{provider} lost its connection. Send your message again.";
    pub const CURSOR_SIGN_IN_UNUSABLE: &str = "Cursor could not connect to its server with your sign-in. Check your internet connection, then sign in to Cursor again.";
    pub const CURSOR_NO_MODELS: &str = "Cursor did not send its list of models. Select Connect to sign in to Cursor again. If this message stays, check that your Cursor plan includes models.";
    pub const ACP_NO_ANSWER: &str = "{provider} ended the turn with no answer. Send the message again, or start a new chat.";
    pub const ACP_REFUSED_NO_REASON: &str = "{provider} stopped without an answer. Send the message again.";
    pub const OPENCODE_NO_ANSWER: &str = "The OpenCode model ended the turn with no answer. Try again, or choose another model.";
    pub const OPENCODE_REASONING_WITHOUT_ANSWER: &str = "The OpenCode model ended the turn after its reasoning, with no answer. Try again, or choose another model.";
    pub const GROK_CONNECTION_FAILED: &str = "Grok cannot connect to its service. Check your internet connection, then send the message again.";
    pub const GROK_SERVICE_FAILURE: &str = "The Grok service is busy or has an error. Try again in a few minutes, or choose another model.";
    pub const ACP_SIGN_IN_LOST: &str = "{provider} lost its sign-in, so CodeBot ended its process. Send your message again.";
    pub const UNRESPONSIVE: &str = "{provider} did not answer in time, so CodeBot ended its process.";
    pub const TURN_STALLED: &str = "{provider} stopped responding, so CodeBot ended this turn. Send the message again, or choose another model.";
    pub const TOOL_LOOP_STOPPED: &str = "{provider} repeated a failed step many times, so CodeBot stopped this turn. Send the message again, or choose another model.";
    pub const PROMPT_CANCELLED: &str = "{provider} cancelled this message before it started. Send the message again.";
    pub const NO_MODELS: &str = "ACP CLI did not advertise any ACP models. CodeBot will not guess a fallback model.";
    pub const MODEL_NOT_OFFERED: &str = "{provider} does not offer {model} now. Choose another model for this agent, then try again.";
    pub const SETTINGS_TIMED_OUT: &str = "{provider} did not answer in time. Try again in a moment.";
    pub const SETTINGS_CONFLICT: &str = "{provider} changed this chat while CodeBot applied its settings. Try again.";
    pub const SETTING_UNAVAILABLE: &str = "This setting is not available in the current provider session.";
    pub const SETTING_INVALID: &str = "This value is not available for the setting.";
    pub const SETTINGS_BUSY: &str = "Wait for the current turn to finish before changing a session setting.";
    pub const TURN_ACTIVE: &str = "The ACP thread already has an active turn.";
    pub const ACP_SESSION_STALE: &str = "{provider} could not load the latest version of this chat. Send your message again.";
    pub const STEER_UNSUPPORTED: &str = "This provider cannot steer a running turn. Your message stays in the queue.";
    pub const STEER_TURN_CHANGED: &str = "The active turn changed before this message could be steered.";
    pub const PLAN_UNANSWERED: &str = "The user did not answer the plan approval, so plan mode is off. Do not edit files yet. Show the plan to the user and wait for their reply.";
    pub const PLAN_APPROVE: &str = "Approve";
    pub const PLAN_STOP: &str = "Stop planning";
    pub const REFUSED_UNTIL_RESTART: &str = "{provider} refused a message, so CodeBot ended its process. Send your message again.";
    pub const SERVER_LOST_ENDED: &str = "{provider} lost its connection, so CodeBot ended its process.";
    pub const RETRY_UNREACHABLE: &str = "{provider} cannot connect to its server. Retry {attempt} of {maxAttempts}.";
    pub const RETRY_SERVER_ERROR: &str = "The {provider} server is busy or has an error. Retry {attempt} of {maxAttempts}.";
    pub const RETRY_RECOVERED: &str = "{provider} gets answers from its server again.";
    pub const MODEL_RETRY_UNREACHABLE: &str = "{provider} cannot connect to the model provider. It tries again: attempt {attempt}.";
    pub const MODEL_RETRY_SERVER_ERROR: &str = "The model provider is busy or has an error. {provider} tries again: attempt {attempt}.";
    pub const MODEL_RETRY_OUT_OF_MEMORY: &str = "The model server ran out of memory for this chat. {provider} tries again: attempt {attempt}. A new chat needs less memory.";
    pub const MODEL_RETRY_RECOVERED: &str = "The model provider answers again.";

    /// Fill `{provider}`.
    pub fn with_provider(template: &str, provider: &str) -> String {
        template.replace("{provider}", provider)
    }
}

fn copilot_name() -> &'static str {
    "GitHub Copilot"
}

fn cursor_name() -> &'static str {
    "Cursor"
}

fn is_hermes_gateway_lost(error: &FlavorError) -> bool {
    error.request().is_some_and(|e| {
        e.code == -32603 && e.data_str("details").is_some_and(|d| hermes_gateway().is_match(d))
    })
}

fn is_hermes_refusal(error: &FlavorError) -> bool {
    request_with(error, -32603, "details", "invalid_params")
}

fn hermes_turn_failure(error: &FlavorError, detail: &str) -> String {
    let admitted = match error {
        FlavorError::Request(e) => e.data_str("details") == Some("admitted_turn_failed"),
        _ => false,
    };
    if admitted {
        return text::HERMES_TURN_FAILED.into();
    }
    if is_hermes_gateway_lost(error) {
        return text::HERMES_CONNECTION_LOST.into();
    }
    if is_hermes_refusal(error) { text::HERMES_REFUSED.into() } else { detail.into() }
}

/// The request-error part of Antigravity `turnFailure` (`geminiRequestFailure`): a known Google failure gets its own
/// text and the detail; any other failure keeps the detail. (The reset-time fields of the full text are not added.)
fn antigravity_request_failure(error: &FlavorError, detail: &str) -> String {
    if error.request().is_none() {
        return detail.into();
    }
    let reason = antigravity_internal_prefix().replace(detail, "");
    if antigravity_verification().is_match(&reason) {
        return text::ANTIGRAVITY_VERIFICATION.into();
    }
    if antigravity_unreadable_history().is_match(&reason) {
        return detail.into();
    }
    let table: [(&Regex, &str); 11] = [
        (antigravity_location(), text::ANTIGRAVITY_LOCATION),
        (antigravity_capacity(), text::ANTIGRAVITY_CAPACITY),
        (antigravity_quota_reached(), text::ANTIGRAVITY_QUOTA),
        (antigravity_resource_exhausted(), text::ANTIGRAVITY_RATE_LIMITED),
        (antigravity_rate_limited(), text::ANTIGRAVITY_RATE_LIMITED),
        (antigravity_model_unavailable(), text::ANTIGRAVITY_MODEL_UNAVAILABLE),
        (antigravity_unavailable(), text::ANTIGRAVITY_SERVICE_FAILURE),
        (antigravity_service_failure(), text::ANTIGRAVITY_SERVICE_FAILURE),
        (antigravity_invalid_credentials(), text::ANTIGRAVITY_SIGN_IN_REFUSED),
        (antigravity_invalid_argument(), text::ANTIGRAVITY_REQUEST_REJECTED),
        (antigravity_network(), text::ANTIGRAVITY_NETWORK),
    ];
    let Some((pattern, template)) = table.iter().find(|(pattern, _)| pattern.is_match(&reason)) else {
        return detail.into();
    };
    if std::ptr::eq(*pattern, antigravity_network()) {
        let cause = pattern.find(&reason).map_or("", |found| found.as_str());
        return template.replace("{cause}", cause);
    }
    template.replace("{detail}", &reason)
}

/// `turnFailure` for the flavors whose text does not need `classifyFailure` or OpenCode's table.
/// `label` is the provider label the user sees. None means "this flavor has no turnFailure here".
pub fn turn_failure(flavor: Flavor, error: &FlavorError, detail: &str, label: &str) -> Option<String> {
    use Flavor::*;
    let refusal = |inner: String| {
        if *error == FlavorError::Refusal {
            text::with_provider(text::ACP_REFUSED_NO_REASON, label)
        } else {
            inner
        }
    };
    match flavor {
        Copilot => Some(if copilot_plan_used_up_text().is_match(detail) {
            text::with_provider(text::ACP_PLAN_USED_UP, copilot_name())
        } else if missing_finish_reason().is_match(detail) {
            text::COPILOT_ANSWER_INCOMPLETE.into()
        } else if detail.contains("\"thinking.type.enabled\" is not supported for this model") {
            text::COPILOT_THINKING_REJECTED.into()
        } else {
            detail.into()
        }),
        Hermes => Some(hermes_turn_failure(error, detail)),
        Cursor => Some(if cursor_stream_failure().is_match(&error.text()) {
            text::with_provider(text::ACP_SERVER_LOST, cursor_name())
        } else {
            detail.into()
        }),
        Grok => Some(if error.request().is_none() {
            detail.into()
        } else {
            match crate::acp_failure::classify_failure(detail) {
                "network" => text::GROK_CONNECTION_FAILED.into(),
                "provider_unavailable" | "timeout" => text::GROK_SERVICE_FAILURE.into(),
                _ => detail.into(),
            }
        }),
        Antigravity => Some(antigravity_request_failure(error, detail)),
        CustomOmp | Custom | CustomKimi | CustomKiro => Some(refusal(detail.into())),
        CustomHermes => Some(refusal(hermes_turn_failure(error, detail))),
        _ => None,
    }
}

/// `emptyAnswerFailure`: the message when a turn ended with no answer, None when that is fine.
pub fn empty_answer_failure(flavor: Flavor, reasoned: bool, answered: bool, showed_plan_or_compaction: bool, label: &str) -> Option<String> {
    use Flavor::*;
    match flavor {
        Grok | Kimi => (!showed_plan_or_compaction).then(|| text::with_provider(text::ACP_NO_ANSWER, label)),
        OpenCode => Some(if reasoned { text::OPENCODE_REASONING_WITHOUT_ANSWER } else { text::OPENCODE_NO_ANSWER }.into()),
        CustomOmp | Custom | CustomHermes | CustomKimi | CustomKiro => {
            (!answered).then(|| text::with_provider(text::ACP_NO_ANSWER, label))
        }
        _ => None,
    }
}

pub fn no_models_after_retry(flavor: Flavor) -> Option<&'static str> {
    (flavor == Flavor::Cursor).then_some(text::CURSOR_NO_MODELS)
}

/// `signInUnusable`: Cursor's "Failed to initialize session services".
pub fn sign_in_unusable(flavor: Flavor, error: &RequestError) -> Option<&'static str> {
    (flavor == Flavor::Cursor
        && error.code == -32603
        && error.data_str("message") == Some("Failed to initialize session services"))
    .then_some(text::CURSOR_SIGN_IN_UNUSABLE)
}

const OPEN_CODE_CAUSES: &[(&str, &str)] = &[
    ("provider.auth", "authentication"),
    ("provider.rate-limit", "rate_limit"),
    ("provider.free-limit", "usage_limit"),
    ("provider.go-limit", "usage_limit"),
    ("provider.chatgpt-limit", "usage_limit"),
    ("provider.quota", "usage_limit"),
    ("provider.budget-limit", "usage_limit"),
    ("provider.model-budget-limit", "usage_limit"),
    ("provider.transport", "network"),
    ("provider.timeout", "timeout"),
    ("provider.internal", "provider_unavailable"),
    ("provider.invalid-output", "provider_internal_error"),
    ("output-limit", "provider_internal_error"),
    ("provider.invalid-request", "invalid_request"),
    ("provider.unsupported-operation", "invalid_request"),
    ("provider.no-route", "model_not_found"),
    ("permission.rejected", "permission"),
    ("ServiceUnavailableError", "provider_unavailable"),
];

fn hermes_failure_cause(error: &FlavorError, answer: &str) -> Option<&'static str> {
    let e = error.request()?;
    if e.data_str("details") != Some("admitted_turn_failed") {
        return None;
    }
    match e.data_str("failure_reason").unwrap_or("") {
        "auth" | "auth_permanent" => Some("authentication"),
        "billing" => Some("billing"),
        "rate_limit" | "upstream_rate_limit" => Some("rate_limit"),
        "overloaded" | "server_error" => Some("provider_unavailable"),
        "timeout" => Some("timeout"),
        // Unlisted reasons: classify the provider's own words from the message or the answer.
        _ => {
            let message = e.data.as_ref().and_then(|d| d.get("message")).and_then(Value::as_str).filter(|m| !m.is_empty());
            let source = message.unwrap_or(answer);
            let said = hermes_failure_report().captures(source)?.get(1)?.as_str();
            let cause = crate::acp_failure::classify_failure(said);
            (cause != "unknown").then_some(cause)
        }
    }
}

/// `failureCause` (a telemetry cause code), for the flavors that tell it from the error alone.
pub fn failure_cause(flavor: Flavor, error: &FlavorError, answer: &str) -> Option<&'static str> {
    use Flavor::*;
    let custom_refusal = || (*error == FlavorError::Refusal).then_some("unknown");
    match flavor {
        Copilot => copilot_plan_used_up_text().is_match(&error.text()).then_some("usage_limit"),
        Cursor => cursor_stream_failure().is_match(&error.text()).then_some("network"),
        Antigravity => (*error == FlavorError::Refusal).then_some("usage_limit"),
        Hermes => hermes_failure_cause(error, answer),
        CustomHermes => custom_refusal().or_else(|| hermes_failure_cause(error, answer)),
        CustomOmp | Custom | CustomKimi | CustomKiro => custom_refusal(),
        OpenCode => {
            let e = error.request()?;
            if nvidia_safety().is_match(&e.message) {
                return Some("content_blocked");
            }
            if nvidia_not_served().is_match(&e.message) {
                return Some("model_not_found");
            }
            if nvidia_degraded().is_match(&e.message) {
                return Some("provider_unavailable");
            }
            let name = e.data.as_ref()?.get("errorName")?.as_str()?;
            OPEN_CODE_CAUSES.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
        }
        _ => None,
    }
}

pub fn has_lost_turns(flavor: Flavor) -> bool {
    is_hermes(flavor)
}

/// `lostTurns` of Hermes: (refusal regex hit, unsent regex hit) for a text.
pub fn hermes_lost_turns(text: &str) -> (bool, bool) {
    (hermes_unknown_execution().is_match(text), hermes_unsent().is_match(text))
}

/// `lostTurns.discard`: arguments of the CLI call that drops a lost session.
pub fn hermes_discard_args(session_id: &str) -> Vec<String> {
    ["sessions", "discard", session_id, "--yes"].iter().map(|s| (*s).into()).collect()
}

/// `promptRun`: the id of the user message run an agent reports in a prompt response (Devin).
pub fn prompt_run(flavor: Flavor, response: &Value) -> Option<String> {
    if flavor != Flavor::Devin {
        return None;
    }
    response.get("_meta")?.get("cognition.ai/userMessageId")?.as_str().map(str::to_string)
}

/// `promptUsage` (Grok): usage object of a prompt response.
pub fn prompt_usage(flavor: Flavor, response: &Value) -> Option<Value> {
    if flavor != Flavor::Grok {
        return None;
    }
    response.get("_meta")?.get("usage").filter(|u| u.is_object()).cloned()
}

/// `loadInsteadOfResume.missing` (Hermes): the resume answer carries no `modes`.
pub fn load_instead_of_resume_missing(response: &Value) -> bool {
    response.get("modes").is_none_or(Value::is_null)
}

/// Kimi task turns: ids like `12:abc` that start a background task, and the key without the prefix.
pub fn kimi_starts_task(tool_call_id: &str, input: &Value) -> bool {
    kimi_tool_call_turn().is_match(tool_call_id)
        && input.is_object()
        && (input.get("run_in_background") == Some(&json!(true)) || input.get("task_id").is_some_and(Value::is_string))
}

pub fn kimi_tool_call_key(tool_call_id: &str) -> String {
    kimi_tool_call_turn().replace(tool_call_id, "").into_owned()
}

/// A retry the agent announces: another try is under way.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryNotice {
    pub session_id: String,
    pub attempt: i64,
    pub max_attempts: i64,
    pub unreachable: bool,
}

fn unprefixed(method: &str) -> &str {
    method.strip_prefix('_').unwrap_or(method)
}

/// Grok `retryNotice` (`x.ai/session_notification` with a `retry_state` update).
pub fn retry_notice(flavor: Flavor, method: &str, params: &Value) -> Option<RetryNotice> {
    if flavor != Flavor::Grok || unprefixed(method) != "x.ai/session_notification" {
        return None;
    }
    let update = params.get("update").filter(|u| u.is_object())?;
    if update.get("sessionUpdate")?.as_str()? != "retry_state" || update.get("type")?.as_str()? != "retrying" {
        return None;
    }
    let unreachable = match update.get("error_type").and_then(Value::as_str)? {
        "api" | "idle_timeout" => false,
        "http" => true,
        _ => return None,
    };
    let session = params.get("sessionId")?.as_str()?;
    Some(RetryNotice {
        session_id: session.into(),
        attempt: update.get("attempt")?.as_i64()?,
        max_attempts: update.get("max_retries")?.as_i64()?,
        unreachable,
    })
}

impl RetryNotice {
    /// What the user sees while the agent tries again.
    pub fn text(&self, provider: &str) -> String {
        text::with_provider(if self.unreachable { text::RETRY_UNREACHABLE } else { text::RETRY_SERVER_ERROR }, provider)
            .replace("{attempt}", &self.attempt.to_string())
            .replace("{maxAttempts}", &self.max_attempts.to_string())
    }
}

/// `MODEL_RETRY_STATUS`: what the user sees while the model provider is asked again.
pub fn model_retry_text(cause: &str, provider: &str, attempt: i64) -> String {
    let template = match cause {
        "unreachable" => text::MODEL_RETRY_UNREACHABLE,
        "outOfMemory" => text::MODEL_RETRY_OUT_OF_MEMORY,
        _ => text::MODEL_RETRY_SERVER_ERROR,
    };
    text::with_provider(template, provider).replace("{attempt}", &attempt.to_string())
}

/// A failed MCP server of a session.
#[derive(Debug, Clone, PartialEq)]
pub struct McpServerFailure {
    pub session_id: String,
    pub name: String,
    pub reason: String,
}

/// Grok `mcpServerFailure` (`x.ai/mcp/server_status`).
pub fn mcp_server_failure(flavor: Flavor, method: &str, params: &Value) -> Option<McpServerFailure> {
    if flavor != Flavor::Grok
        || method != "x.ai/mcp/server_status"
        || params.get("status")?.as_str()? != "unavailable"
        || params.get("reason")?.as_str()? != "handshake_failed"
    {
        return None;
    }
    let reason = params
        .get("detail")
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|d| !d.is_empty())
        .unwrap_or("handshake_failed");
    Some(McpServerFailure {
        session_id: params.get("sessionId")?.as_str()?.into(),
        name: params.get("name")?.as_str()?.into(),
        reason: reason.into(),
    })
}

/// A message the agent sends as its own reply (Copilot session events).
#[derive(Debug, Clone, PartialEq)]
pub struct ReplyEvent {
    pub session_id: String,
    pub reply: String,
    pub failure: Option<String>,
}

pub fn reply_event(flavor: Flavor, method: &str, params: &Value) -> Option<ReplyEvent> {
    if flavor != Flavor::Copilot
        || unprefixed(method) != "github.com/copilot/sessionEvent"
        || params.get("agentId").is_some_and(|a| !a.is_null())
    {
        return None;
    }
    let session = params.get("sessionId")?.as_str()?;
    let data = params.get("data").filter(|d| d.is_object())?;
    let message = data.get("message")?.as_str()?;
    match params.get("type").and_then(Value::as_str)? {
        "session.error" => Some(ReplyEvent { session_id: session.into(), reply: format!("Error: {message}"), failure: Some(message.into()) }),
        "session.info" if data.get("infoType").and_then(Value::as_str) == Some("model_retry") => {
            Some(ReplyEvent { session_id: session.into(), reply: format!("Info: {message}"), failure: None })
        }
        _ => None,
    }
}

/// OpenCode `retryUpdate`: `(attempt, cause)` from a `session_info_update` with retry metadata.
pub fn retry_update(flavor: Flavor, update: &Value) -> Option<(i64, &'static str)> {
    if flavor != Flavor::OpenCode || update.get("sessionUpdate")?.as_str()? != "session_info_update" {
        return None;
    }
    let retry = update.get("_meta")?.get("opencode/retry")?;
    let error = retry.get("error").filter(|e| e.is_object())?;
    let attempt = retry.get("attempt")?.as_f64()?;
    let unreachable = match error.get("type").and_then(Value::as_str)? {
        "provider.internal" | "provider.timeout" => false,
        "provider.transport" => true,
        _ => return None,
    };
    let message = error.get("message").and_then(Value::as_str).unwrap_or("");
    let cause = if unreachable {
        "unreachable"
    } else if opencode_out_of_memory().is_match(message) {
        "outOfMemory"
    } else {
        "serverError"
    };
    Some(((attempt - 1.0).max(1.0) as i64, cause))
}

/// OpenCode `modelRetryUpdate`: a model request timed out and runs again (or the note about it goes away). Only the
/// first of a row counts as a sign of life.
pub fn is_timeout_retry(flavor: Flavor, update: &Value) -> bool {
    if flavor != Flavor::OpenCode || update.get("sessionUpdate").and_then(Value::as_str) != Some("session_info_update") {
        return false;
    }
    match update.get("_meta").and_then(|meta| meta.get("opencode/retry")) {
        None => false,
        Some(Value::Null) => true,
        Some(retry) => retry
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .is_some_and(|message| opencode_timed_out().is_match(message)),
    }
}

/// A question that an agent asks the user through its own method (`userQuestions`, `planApproval`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnQuestion {
    Questions,
    Plan,
}

pub fn own_question(flavor: Flavor, method: &str) -> Option<OwnQuestion> {
    if flavor != Flavor::Grok {
        return None;
    }
    match unprefixed(method) {
        "x.ai/ask_user_question" => Some(OwnQuestion::Questions),
        "x.ai/exit_plan_mode" => Some(OwnQuestion::Plan),
        _ => None,
    }
}

impl OwnQuestion {
    /// The questions for the user, each with an id and a text.
    pub fn asked(self, params: &Value) -> Vec<Value> {
        let listed = match self {
            OwnQuestion::Plan => {
                vec![codebot_runtime::attention_prompts::plan_approval_question(params.get("planContent").unwrap_or(&Value::Null))]
            }
            OwnQuestion::Questions => params
                .get("questions")
                .and_then(Value::as_array)
                .map(|questions| questions.iter().filter(|question| question.is_object()).cloned().collect())
                .unwrap_or_default(),
        };
        listed
            .into_iter()
            .enumerate()
            .map(|(index, mut question)| {
                let text = question.get("question").and_then(Value::as_str).unwrap_or("").to_string();
                question["id"] = json!(format!("question-{index}"));
                question["question"] = json!(text);
                question
            })
            .collect()
    }

    /// The answer to the agent, from the answers of the user by question id.
    pub fn reply(self, asked: &[Value], answers: &Value) -> Value {
        let field = |question: &Value, key: &str| question.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let given: std::collections::HashMap<String, Vec<String>> = asked
            .iter()
            .map(|question| {
                let id = field(question, "id");
                let list = answers
                    .get(&id)
                    .and_then(|answer| answer.get("answers"))
                    .and_then(Value::as_array)
                    .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                (id, list)
            })
            .collect();
        let questions: Vec<(String, String)> = asked.iter().map(|question| (field(question, "id"), field(question, "question"))).collect();
        match self {
            OwnQuestion::Questions => grok_user_questions_reply(&questions, &given),
            OwnQuestion::Plan => {
                let first = questions.first().and_then(|(id, _)| given.get(id)).and_then(|list| list.first());
                grok_plan_reply(first.map(String::as_str))
            }
        }
    }
}

/// `userQuestions.reply` (Grok `x.ai/ask_user_question`): answers by question text.
pub fn grok_user_questions_reply(questions: &[(String, String)], answers: &std::collections::HashMap<String, Vec<String>>) -> Value {
    let mut given = serde_json::Map::new();
    for (id, question) in questions {
        let Some(list) = answers.get(id) else { continue };
        let Some((first, more)) = list.split_first() else { continue };
        let value = if more.is_empty() { json!(first) } else { json!(list) };
        given.insert(question.clone(), value);
    }
    if given.is_empty() {
        json!({"outcome": "cancelled"})
    } else {
        json!({"outcome": "accepted", "answers": given, "annotations": {}})
    }
}

/// `planApproval.reply` (Grok `x.ai/exit_plan_mode`) from the first answer.
pub fn grok_plan_reply(answer: Option<&str>) -> Value {
    let answer = answer.map(js_trim).filter(|a| !a.is_empty());
    match answer {
        None => json!({"outcome": "abandoned", "feedback": text::PLAN_UNANSWERED}),
        Some(a) if a == text::PLAN_APPROVE => json!({"outcome": "approved"}),
        Some(a) if a == text::PLAN_STOP => json!({"outcome": "abandoned"}),
        Some(a) => json!({"outcome": "request_changes", "feedback": a}),
    }
}

/// `shownFailureDetail`: at most 200 characters (code points), cut with an ellipsis.
pub fn shown_failure_detail(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > 200 {
        let mut out: String = chars[..199].iter().collect();
        out.push('…');
        out
    } else {
        text.to_string()
    }
}
