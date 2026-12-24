//! The OpenCode flavor's failure texts (`src/backend/acp-flavor-opencode.ts`): `turnFailure` with its auth texts
//! and request failure table, `textToolCallFailure`, `restoreFailure`, and the remote server flavor
//! (`OPENCODE_REMOTE_ACP_FLAVOR`). The diagnostic predicates of `src/backend/agent/provider-diagnostics.ts` that
//! the table needs are here too. Conformance: `tests/acp_opencode.rs` against
//! `tests/fixtures/opencode-failures.cases.json` (recorder `tests/ts/record-opencode-failures.ts`).

use std::sync::OnceLock;

use fancy_regex::Regex as FancyRegex;
use regex::Regex;
use serde_json::Value;

use crate::acp_flavor::{FlavorError, RequestError, shown_failure_detail};

/// The English texts of `sourceText(...)` keys this flavor uses (`packages/i18n/src/messages/en/error/provider.ts`).
pub mod text {
    pub const CREDENTIALS_REJECTED: &str = "The model provider rejected the API key. Fix the OpenCode key in Settings, or the provider's key with `opencode auth login`. Then try again or choose another model.\n{detail}";
    pub const AUTH_REQUIRED: &str = "OpenCode has no sign-in for the model provider \"{provider}\". Choose a model with the Free label, or connect the provider: paste an OpenCode Go key in the OpenCode settings, or run `opencode auth login` in a terminal. Then try again.";
    pub const AUTH_REQUIRED_UNKNOWN: &str = "OpenCode has no sign-in for the provider of this model. Choose a model with the Free label, or connect the provider: paste an OpenCode Go key in the OpenCode settings, or run `opencode auth login` in a terminal. Then try again.";
    pub const PROVIDER_REFUSED: &str = "The model provider \"{provider}\" refused the request. OpenCode has a key for this provider, so the cause can be your network: some providers block VPNs, proxies or some countries. Turn off the VPN or use a different network, then try again. If the error continues, the key can be incorrect: run `opencode auth login` in a terminal and enter the key again.";
    pub const FREE_MODEL_REFUSED: &str = "OpenCode refused this free model. Some free models are not available in every country. Choose a different model with the Free label, or paste an OpenCode Go key in the OpenCode settings and choose an OpenCode Go model.";
    pub const ENDPOINT_ACCESS_REFUSED: &str = "The endpoint \"{provider}\" refused the request. Its API key or headers can be wrong, or its account cannot use this model. Check them in Server settings → Providers, or choose another model. Then try again.";
    pub const ENDPOINT_KEY_MISSING: &str = "The endpoint \"{provider}\" needs an API key. Add the key in Server settings → Providers, then try again.";
    pub const ENDPOINT_EFFORT_REFUSED: &str = "The endpoint \"{provider}\" refused the reasoning effort of this model. In Server settings → Providers, edit \"{provider}\". Under Efforts, keep only the efforts that this model accepts, or select No reasoning. Then try again.";
    pub const KEY_EXPIRED: &str = "Your OpenCode API key expired. Create a new key in OpenCode Console, paste it in the OpenCode settings, then try again.";
    pub const KEY_REFUSED: &str = "OpenCode Go refused your saved API key. The key may have expired. Create a new key in OpenCode Console, paste it in the OpenCode settings, then try again.";
    pub const OWN_GO_KEY_REFUSED: &str = "OpenCode did not use the key that you saved in CodeBot. It used a different OpenCode Go key that OpenCode keeps itself, and OpenCode Go refused that key. To remove that key, run `opencode auth logout opencode-go` in a terminal on the computer that runs the agent, and choose the key. Then try again.";
    pub const GO_REQUEST_REFUSED: &str = "OpenCode Go refused the request. A new API key does not fix this. Your OpenCode Go plan may not be active, or OpenCode Go may block your network: some services block VPNs, proxies or some countries. Make sure that your plan is active in OpenCode Console, or turn off the VPN, then try again. You can also choose a different model.";
    pub const SERVICE_FAILURE: &str = "OpenCode could not complete this turn because its local service failed. Try again. If the error continues, reconnect OpenCode in Settings.";
    pub const RATE_LIMITED: &str = "The model provider refused the request because of its rate limit. Wait a few minutes or choose another model, then try again.\n{detail}";
    pub const BILLING: &str = "The model provider refused the request because of the account's billing. Waiting does not fix this. Add a payment method or funds in the provider account, or choose another model.\n{detail}";
    pub const INVALID_UPLOAD: &str = "OpenCode's model provider reported an invalid upload request. Choose another model and continue. Check saved routines before you create them again.\n{detail}";
    pub const OUT_OF_MEMORY: &str = "The model server ran out of memory for this chat. Start a new chat, or load the model with a smaller context length and enter the same window in its CodeBot provider settings.";
    pub const CONTEXT_TOO_SMALL: &str = "This chat does not fit in the model's context window. In Ollama or LM Studio, load the model with a larger context length, and enter the same window in its CodeBot provider settings. Or choose a larger model.";
    pub const FREE_LIMIT: &str = "The free OpenCode models reached their usage limit. All free models share this limit. To continue, paste an OpenCode Go key in the OpenCode settings, or choose a model from another provider.";
    pub const PROVIDER_FAILED: &str = "The model provider failed on its side. Your connection is not the cause. Try again later or choose another model.\n{detail}";
    pub const MODEL_UNAVAILABLE: &str = "This model is not available to you. Select a different model for this agent.\n{detail}";
    pub const INCOMPLETE_REPLY: &str = "The model's reply was cut off or was not valid. Send your message again, or choose another model.\n{detail}";
    pub const OUTPUT_LIMIT: &str = "The model's reply was longer than its output limit three times, so the turn stopped. Choose a lower effort or another model, then send your message again.";
    pub const OUTPUT_LIMIT_ENDPOINT: &str = "The model's reply was longer than its output limit three times, so the turn stopped. In Settings, open Custom provider, click Edit on this endpoint, and set a larger Max output for this model. Or choose a lower effort or another model.";
    pub const REASONING_OVERLAP: &str = "OpenCode could not read the reasoning of this model at this effort. Select a lower effort or another model, then send your message again.";
    pub const MODEL_NOT_SERVED: &str = "The model provider does not offer this model to your account now. Choose another model, then send your message again.";
    pub const SAFETY_BLOCKED: &str = "The model provider blocked this message because of its safety rules. Send your request again with different words. If it also blocks your next messages, start a new chat or choose another model.";
    pub const NETWORK: &str = "OpenCode could not connect to the model provider. Check the network connection of the computer that runs CodeBot, then try again.\n{detail}";
    pub const TOOL_CALLS_AS_TEXT: &str = "The OpenCode model wrote its actions as text and did not do them. Try again, or choose another model.";
    pub const REMOTE_LOST: &str = "CodeBot lost the connection to the OpenCode server. Check that the server runs and that this computer can reach it, then send the message again. ({detail})";
    pub const REMOTE_UNAUTHORIZED: &str = "The OpenCode server refused the username or password. Use the value of OPENCODE_SERVER_PASSWORD on the server, and the username opencode unless the server sets another one.";
}

/// `OPENCODE_REMOTE_LOST` and `OPENCODE_REMOTE_UNAUTHORIZED` (`opencode-remote-agent.ts`): the `errorName`s the
/// remote server agent puts on its request errors.
pub const OPENCODE_REMOTE_LOST: &str = "RemoteServerLost";
pub const OPENCODE_REMOTE_UNAUTHORIZED: &str = "RemoteUnauthorized";

/// `AcpCustomEndpoint`: the custom provider endpoint of the turn's model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomEndpoint {
    pub name: String,
    pub has_credentials: bool,
}

/// What `turnFailure` reads from the client options besides the error: `thread.currentModelId`,
/// `customEndpoint(model)`, `savedKey(model)`, `providerKeyStored(provider)`, `providerRefusalStatus(threadId)` and
/// `savedKeyShadowed()`, read at the end of the turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenCodeTurnFacts {
    pub model: Option<String>,
    pub endpoint: Option<CustomEndpoint>,
    pub saved_key: bool,
    /// The providers with a stored key (`providerKeyStored`), as given by the app.
    pub providers_with_key: Vec<String>,
    pub refusal_status: Option<i64>,
    pub saved_key_shadowed: bool,
    /// The turn ran on an OpenCode server (`OPENCODE_REMOTE_ACP_FLAVOR`), not on the local CLI.
    pub remote: bool,
    /// `endpointModels`: every model id of a custom endpoint, so the silence limit follows the session's current
    /// model during the turn (also when the turn runs OpenCode's default model).
    pub endpoint_models: Vec<String>,
}

impl OpenCodeTurnFacts {
    /// The `codebotOpenCode` turn option: `{model?, endpoint: {name, hasCredentials} | null, savedKey,
    /// providersWithKey, refusalStatus, savedKeyShadowed}`. Missing or wrong fields read as not set.
    pub fn from_json(value: &Value) -> Self {
        let flag = |key: &str| value.get(key).and_then(Value::as_bool) == Some(true);
        let endpoint = value.get("endpoint").and_then(|endpoint| {
            Some(CustomEndpoint {
                name: endpoint.get("name")?.as_str()?.to_string(),
                has_credentials: endpoint.get("hasCredentials").and_then(Value::as_bool) == Some(true),
            })
        });
        Self {
            model: value.get("model").and_then(Value::as_str).map(str::to_string),
            endpoint,
            saved_key: flag("savedKey"),
            providers_with_key: value
                .get("providersWithKey")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default(),
            refusal_status: value.get("refusalStatus").and_then(Value::as_i64),
            saved_key_shadowed: flag("savedKeyShadowed"),
            remote: false,
            endpoint_models: value
                .get("endpointModels")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default(),
        }
    }

    fn provider_key_stored(&self, provider: &str) -> bool {
        self.providers_with_key.iter().any(|p| p == provider)
    }
}

/// `restoreFailure`: what to do when resuming or loading a session failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreFailure {
    WaitForStart,
    ListSessions,
    ConfirmMissing,
}

impl RestoreFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            RestoreFailure::WaitForStart => "wait-for-start",
            RestoreFailure::ListSessions => "list-sessions",
            RestoreFailure::ConfirmMissing => "confirm-missing",
        }
    }
}

/// JavaScript `\b` is an ASCII word boundary: write `\b` in the patterns below and get `(?-u:\b)`.
fn js(pattern: &str) -> String {
    pattern.replace(r"\b", r"(?-u:\b)")
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(&js(pattern)).expect("opencode regex"))
}

/// fancy-regex has no `(?-u:...)`: the ASCII word boundary is written with lookarounds there.
fn fancy(cell: &'static OnceLock<FancyRegex>, pattern: &str) -> &'static FancyRegex {
    const BOUNDARY: &str = r"(?:(?<=[A-Za-z0-9_])(?![A-Za-z0-9_])|(?<![A-Za-z0-9_])(?=[A-Za-z0-9_]))";
    cell.get_or_init(|| FancyRegex::new(&pattern.replace(r"\b", BOUNDARY)).expect("opencode regex"))
}

macro_rules! pattern {
    ($name:ident, $pattern:expr) => {
        fn $name() -> &'static Regex {
            static CELL: OnceLock<Regex> = OnceLock::new();
            re(&CELL, $pattern)
        }
    };
}

macro_rules! fancy_pattern {
    ($name:ident, $pattern:expr) => {
        fn $name() -> &'static FancyRegex {
            static CELL: OnceLock<FancyRegex> = OnceLock::new();
            fancy(&CELL, $pattern)
        }
    };
}

fn fancy_match(re: &FancyRegex, text: &str) -> bool {
    re.is_match(text).unwrap_or(false)
}

pattern!(out_of_memory, r"(?i)\bout of memory\b|\binsufficient memory\b|\bmemory limit exceeded\b");
pattern!(text_tool_call_ending, concat!(
    r"(?:^|\n)[ \t]*(?:<",
    r"(?:[A-Za-z0-9_.-]+:|[|\x{ff5c}]DSML[|\x{ff5c}])?(?:function_calls?|tool_calls?|invoke|execute)",
    r"\b[^>]*>[\s\S]*</",
    r"(?:[A-Za-z0-9_.-]+:|[|\x{ff5c}]DSML[|\x{ff5c}])?(?:function_calls?|tool_calls?|invoke|execute)",
    r">|<\x{ff5c}tool\x{2581}calls\x{2581}begin\x{ff5c}>[\s\S]*<\x{ff5c}tool\x{2581}calls\x{2581}end\x{ff5c}>|\[Assistant tool call\]:[ \t]*[A-Za-z0-9_.-]+\([\s\S]*\))\s*$"
));
pattern!(service_failure, r"\bOpenCode service failure\b");
pattern!(nvidia_not_served, r"\bFunction '[^']*': Not found for account\b");
pattern!(nvidia_degraded, r"(?i)\bDEGRADED function cannot be invoked\b");
pattern!(nvidia_safety, r"(?i)\binput rejected by content safety screening\b");
pattern!(effort_named, r"(?i)\breasoning[_ .]?effort\b");
pattern!(effort_refused, r"(?i)\b(?:does not support|doesn't support|not supported|unsupported|unrecognized|unknown|unexpected|invalid|not allowed|not permitted)\b");
pattern!(credentials_rejected, r"(?i)invalid api key|api key not valid|unauthori[sz]ed|token refresh failed|authentication failed");
pattern!(request_error_prefix, r"^RequestError:\s*Internal error:\s*");
pattern!(internal_error_prefix, r"^Internal error:\s*");
pattern!(key_expired, r"(?i)\bapi key has expired\b[\s\S]*\bopencode console\b");
pattern!(reasoning_overlap, r"\breasoning start before end\b");
pattern!(free_model_name, r"(?i)\bfree$");
pattern!(billing, r"(?i)\bno payment method\b|\binsufficient (?:account )?(?:funds|balance)\b|\bpayment required\b");
pattern!(rate_limited, r"(?i)\brate[ _-]?limit|\btoo many requests\b");
pattern!(invalid_upload, r"(?i)\binvalid upload request\b");
pattern!(model_unavailable, r"(?i)\bmodel[_ ]not[_ ]found\b|\bmodel_not_supported\b|不支持模型");
pattern!(provider_failed, r"(?i)\binternal server error\b|\bservice unavailable\b|\bendpoint is unavailable\b|\bbad gateway\b|\bgateway time-?out\b|\boverloaded\b|\bupstream request failed\b");
pattern!(network, r"(?i)\b(?:cannot|unable to|could not) connect\b|\bfetch failed\b|\bfailed to fetch\b|\bgetaddrinfo\b|\b(?:ENOTFOUND|EAI_AGAIN|ECONNREFUSED|ECONNRESET|ETIMEDOUT)\b|\bsocket hang up\b");
pattern!(context_too_small, r"(?i)\bcannot be reduced further without losing the latest exchange\b|\bnothing to compact yet\b|\bnothing to compact \(session too small\)|\bgreater than the context length\b|\blonger than the context length\b|\bexceeds the available context size\b|\bexceed_context_size_error\b|\bcontext_length_exceeded\b|\bleaves no room for generation\b");
pattern!(image_too_small_a, r"(?i)\bimage\b[^.\n]{0,80}\btoo small\b");
pattern!(image_word, r"(?i)\bimage\b");
pattern!(image_too_small_b, r"(?i)\b(?:height|width)\b[^.\n]{0,60}\bmust be at least [0-9]+ ?(?:px|pixels?)\b");
pattern!(image_too_small_c, r"(?i)\bmust be larger than factor\b|\bimage length and width do not meet the model restrictions\b");
pattern!(image_too_large, r"(?i)\bimage\b[^.\n]{0,80}\bexceeds? (?:the )?max(?:imum)? (?:allowed size|dimensions?)\b");
fancy_pattern!(image_count, r"(?i)\b(?:at most|a maximum of) [0-9]+ image(?:s|\(s\))? may be provided\b|\btoo many images in (?:the |this |one )?(?:request|prompt|message)\b|\b[0-9]+ images\b[^.\n]{0,40}\bexceed[A-Za-z0-9_]* (?:the )?maximum of [0-9]+(?! ?(?:[kmg]i?b|bytes?|px|pixels?)\b)(?: images| allowed)?\b|\b(?:request|prompt|message) (?:has|contains) more images than (?:the )?(?:limit|maximum) of [0-9]+\b");
fancy_pattern!(image_count_limit, r"(?i)\b(?:at most|no more than|maximum of) [0-9]+ image(?:s|\(s\))?(?![A-Za-z0-9_-])|\bmaximum number of images\b");
pattern!(image_quota_period, r"(?i)\b(?:per|a|each|every) (?:second|minute|hour|day|week|month)\b|\b(?:hourly|daily|weekly|monthly|quota)\b");
pattern!(unreadable_content, r#"(?i)\[unsupported_content_type\]|\bis not a multimodal model\b|\bmultimodal processing is not enabled\b|\bcontent part type "[^"]*" is not supported\b|\binvalid part type\b|\b(?:supports?|accepts?) (?:text[- ]only|only text)\b|\bdoes not support media type\b|\bimage_url is only supported by certain models\b|\b(?:does not|doesn['’]t|that) support image input\b|\bcontent\.type is invalid, allowed values: \[\\?['"]?text\\?['"]?\]"#);

/// `isContextTooSmallFailure`.
pub fn is_context_too_small_failure(message: &str) -> bool {
    context_too_small().is_match(message)
}

/// `isImageTooSmallDiagnostic`.
pub fn is_image_too_small_diagnostic(message: &str) -> bool {
    image_too_small_a().is_match(message)
        || (image_word().is_match(message) && image_too_small_b().is_match(message))
        || image_too_small_c().is_match(message)
}

/// `isImageTooLargeDiagnostic`.
pub fn is_image_too_large_diagnostic(message: &str) -> bool {
    image_too_large().is_match(message)
}

/// `isImageCountDiagnostic`.
pub fn is_image_count_diagnostic(message: &str) -> bool {
    fancy_match(image_count(), message)
        || message
            .split(['.', ';', '\n'])
            .any(|clause| fancy_match(image_count_limit(), clause) && !image_quota_period().is_match(clause))
}

/// `isUnreadableContentDiagnostic`.
pub fn is_unreadable_content_diagnostic(message: &str) -> bool {
    unreadable_content().is_match(message)
}

/// `isFreeOpencodeModel` of `@codebot/contracts/agent-providers`.
pub fn is_free_opencode_model(id: &str, name: &str) -> bool {
    id.trim().to_lowercase() == "opencode/big-pickle" || free_model_name().is_match(name.trim())
}

fn data_name(error: &RequestError) -> Option<&str> {
    error.data.as_ref()?.as_object()?.get("errorName")?.as_str()
}

fn request<'a>(error: &'a FlavorError<'a>, code: i64) -> Option<&'a RequestError> {
    match error {
        FlavorError::Request(e) if e.code == code => Some(e),
        _ => None,
    }
}

/// `isOpenCodeServiceFailure`.
fn is_service_failure(error: &FlavorError) -> bool {
    request(error, -32603).is_some_and(|e| service_failure().is_match(&e.message))
}

/// `isOpenCodeServerLost`.
pub fn is_server_lost(error: &FlavorError) -> bool {
    request(error, -32603).is_some_and(|e| data_name(e) == Some("ServerUnavailable"))
}

fn is_safety_refusal(error: &FlavorError) -> bool {
    *error == FlavorError::Refusal || request(error, -32603).is_some_and(|e| nvidia_safety().is_match(&e.message))
}

fn is_reasoning_effort_refusal(error: &FlavorError) -> bool {
    request(error, -32603).is_some_and(|e| effort_named().is_match(&e.message) && effort_refused().is_match(&e.message))
}

fn with(template: &str, key: &str, value: &str) -> String {
    template.replace(&format!("{{{key}}}"), value)
}

fn auth_required(error: &FlavorError, facts: &OpenCodeTurnFacts) -> Option<String> {
    request(error, -32000)?;
    if let Some(endpoint) = &facts.endpoint {
        let template = if endpoint.has_credentials { text::ENDPOINT_ACCESS_REFUSED } else { text::ENDPOINT_KEY_MISSING };
        return Some(with(template, "provider", &endpoint.name));
    }
    let model = facts.model.as_deref();
    if let Some(model) = model
        && model.to_lowercase().starts_with("opencode/")
        && is_free_opencode_model(model, model)
    {
        return Some(text::FREE_MODEL_REFUSED.into());
    }
    if facts.saved_key {
        if facts.refusal_status == Some(403) {
            return Some(text::GO_REQUEST_REFUSED.into());
        }
        return Some(if facts.saved_key_shadowed { text::OWN_GO_KEY_REFUSED } else { text::KEY_REFUSED }.into());
    }
    let provider = model.and_then(|m| m.find('/').map(|at| &m[..at])).unwrap_or("");
    if provider.is_empty() {
        return Some(text::AUTH_REQUIRED_UNKNOWN.into());
    }
    let template = if provider.to_lowercase() != "opencode-go" && facts.provider_key_stored(provider) {
        text::PROVIDER_REFUSED
    } else {
        text::AUTH_REQUIRED
    };
    Some(with(template, "provider", provider))
}

/// One line the flavor writes: `log` is the client's diagnostic (redacted by the caller's `redact`), `warn` is the
/// TS module logger (`logger.warn`), which the app log keeps and the client does not emit.
#[derive(Debug, Clone, PartialEq)]
pub enum FailureNote {
    Diagnostic(String),
    Warn(String),
}

fn request_failure(
    error: &FlavorError,
    detail: &str,
    redact: &dyn Fn(&str) -> String,
    notes: &mut Vec<FailureNote>,
    endpoint: Option<&CustomEndpoint>,
) -> String {
    if is_safety_refusal(error) {
        notes.push(FailureNote::Warn("A model provider's safety rules refused an OpenCode turn.".into()));
        return text::SAFETY_BLOCKED.into();
    }
    let Some(e) = request(error, -32603) else { return detail.into() };
    let reason = internal_error_prefix().replace(&e.message, "").into_owned();
    let name = data_name(e);
    let shown = |template: &str| with(template, "detail", &shown_failure_detail(&redact(&reason)));
    if name == Some("provider.free-limit") {
        return text::FREE_LIMIT.into();
    }
    if key_expired().is_match(detail) {
        return text::KEY_EXPIRED.into();
    }
    if codebot_runtime::turn_lifecycle::causes::is_usage_limit_diagnostic(&reason) {
        return redact(&reason);
    }
    if is_image_too_small_diagnostic(&reason) || is_image_too_large_diagnostic(&reason) || is_image_count_diagnostic(&reason) {
        return redact(&reason);
    }
    if is_unreadable_content_diagnostic(&reason) {
        notes.push(FailureNote::Diagnostic(format!("OpenCode model refused the chat content: {reason}")));
        return redact(&reason);
    }
    if name == Some("provider.invalid-output") {
        return shown(text::INCOMPLETE_REPLY);
    }
    if name == Some("output-limit") {
        return if endpoint.is_some() { text::OUTPUT_LIMIT_ENDPOINT } else { text::OUTPUT_LIMIT }.into();
    }
    if reasoning_overlap().is_match(&reason) {
        notes.push(FailureNote::Diagnostic(format!("OpenCode could not read the model's reasoning stream: {reason}")));
        return text::REASONING_OVERLAP.into();
    }
    if out_of_memory().is_match(&reason) {
        notes.push(FailureNote::Warn("A model server ran out of memory for an OpenCode request.".into()));
        return text::OUT_OF_MEMORY.into();
    }
    if is_context_too_small_failure(&reason) {
        notes.push(FailureNote::Diagnostic(format!("OpenCode request does not fit the model's context window: {reason}")));
        return text::CONTEXT_TOO_SMALL.into();
    }
    if nvidia_not_served().is_match(&reason) {
        notes.push(FailureNote::Diagnostic(format!("The model provider does not serve this model to the account: {reason}")));
        return text::MODEL_NOT_SERVED.into();
    }
    if nvidia_degraded().is_match(&reason) {
        return shown(text::PROVIDER_FAILED);
    }
    let table: [(&str, &Regex); 6] = [
        (text::BILLING, billing()),
        (text::RATE_LIMITED, rate_limited()),
        (text::INVALID_UPLOAD, invalid_upload()),
        (text::MODEL_UNAVAILABLE, model_unavailable()),
        (text::PROVIDER_FAILED, provider_failed()),
        (text::NETWORK, network()),
    ];
    let template = table.iter().find(|(_, re)| re.is_match(&reason)).map(|(t, _)| *t).or(match name {
        Some("provider.internal" | "provider.unknown") => Some(text::PROVIDER_FAILED),
        Some("provider.no-route") => Some(text::MODEL_UNAVAILABLE),
        _ => None,
    });
    match template {
        Some(template) => shown(template),
        None => detail.into(),
    }
}

/// `OPENCODE_ACP_FLAVOR.turnFailure`: the text the user sees for a failed turn, and the lines it logs.
pub fn turn_failure(
    error: &FlavorError,
    detail: &str,
    redact: &dyn Fn(&str) -> String,
    facts: &OpenCodeTurnFacts,
) -> (String, Vec<FailureNote>) {
    let mut notes = Vec::new();
    if let Some(text) = auth_required(error, facts) {
        return (text, notes);
    }
    if credentials_rejected().is_match(detail) {
        let shown = shown_failure_detail(&request_error_prefix().replace(detail, ""));
        return (with(text::CREDENTIALS_REJECTED, "detail", &shown), notes);
    }
    if is_service_failure(error) || crate::acp_flavor::is_open_code_internal_failure(error) || is_server_lost(error) {
        return (text::SERVICE_FAILURE.into(), notes);
    }
    if let Some(endpoint) = &facts.endpoint
        && is_reasoning_effort_refusal(error)
    {
        notes.push(FailureNote::Warn("A custom endpoint refused the reasoning effort.".into()));
        return (with(text::ENDPOINT_EFFORT_REFUSED, "provider", &endpoint.name), notes);
    }
    let shown = request_failure(error, detail, redact, &mut notes, facts.endpoint.as_ref());
    (shown, notes)
}

/// `OPENCODE_REMOTE_ACP_FLAVOR.turnFailure`: the remote server's own errors first, then the local table.
pub fn remote_turn_failure(
    error: &FlavorError,
    detail: &str,
    redact: &dyn Fn(&str) -> String,
    facts: &OpenCodeTurnFacts,
) -> (String, Vec<FailureNote>) {
    if let FlavorError::Request(e) = error {
        match data_name(e) {
            Some(OPENCODE_REMOTE_LOST) => {
                let message = e.data.as_ref().and_then(|d| d.get("message")).and_then(Value::as_str).unwrap_or("");
                return (with(text::REMOTE_LOST, "detail", &shown_failure_detail(&redact(message))), Vec::new());
            }
            Some(OPENCODE_REMOTE_UNAUTHORIZED) => return (text::REMOTE_UNAUTHORIZED.into(), Vec::new()),
            _ => {}
        }
    }
    turn_failure(error, detail, redact, facts)
}

/// `textToolCallFailure`: an answer that ends with tool calls written as text.
pub fn text_tool_call_failure(answer: &str) -> Option<&'static str> {
    text_tool_call_ending().is_match(answer).then_some(text::TOOL_CALLS_AS_TEXT)
}

/// `restoreFailure` (`method` is `resume` or `load`). The remote flavor has none.
pub fn restore_failure(error: &FlavorError, method: &str) -> Option<RestoreFailure> {
    if method == "resume" && crate::acp_flavor::is_open_code_starting(error) {
        return Some(RestoreFailure::WaitForStart);
    }
    is_service_failure(error).then_some(RestoreFailure::ListSessions)
}
