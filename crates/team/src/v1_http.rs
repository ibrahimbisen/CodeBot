//! Port of the v1 HTTP shapes of `packages/contracts/src/team-protocol/v1.ts` (lines 1038 to 2827):
//! route table, key projections and validators of the core routes. Every function mirrors the TypeScript one
//! of the same name; the conformance test replays values recorded from the TypeScript code.

use serde_json::{Map, Value};

use crate::error::ProtocolError;
use crate::js::{as_number, is_safe_integer, utf16_len};
use crate::support::decode_support_v1;

type Obj = Map<String, Value>;
type Res<T> = Result<T, ProtocolError>;

/// Provider names that a profile accepts.
#[derive(Clone, Copy)]
pub enum Names {
    List(&'static [&'static str]),
    /// `/^[a-z][a-z0-9-]{0,63}$/u`
    Open,
}

/// `ProviderAwareProfile` of `provider-aware-codec.ts` (v1 is the same codec with the three first providers).
#[derive(Clone, Copy)]
pub struct Profile {
    pub providers: Names,
    pub auth_kinds: Names,
    /// Characters allowed after the first one of an agent model id (besides letters and digits).
    pub model_extra: &'static str,
    pub efforts: &'static [&'static str],
    pub max_capabilities: usize,
    /// The v8 base adapter adds `displayName` to the providers of the agent status it encodes.
    pub display_names: bool,
}

const DEFAULT_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub const V1: Profile = Profile {
    providers: Names::List(&["codex", "claude", "grok"]),
    auth_kinds: Names::List(&["chatgpt", "claude", "grok"]),
    model_extra: "._:/-",
    efforts: DEFAULT_EFFORTS,
    max_capabilities: 64,
    display_names: false,
};

const P4: &[&str] = &["codex", "claude", "grok", "opencode"];
const P5: &[&str] = &["codex", "claude", "grok", "opencode", "antigravity", "acp"];
const P6: &[&str] = &["codex", "claude", "grok", "opencode", "antigravity", "acp", "cursor", "cline"];
const P7: &[&str] = &["codex", "claude", "grok", "opencode", "antigravity", "acp", "cursor", "cline", "pi", "muse"];
const A4: &[&str] = &["chatgpt", "claude", "grok", "opencode"];
const A5: &[&str] = &["chatgpt", "claude", "grok", "opencode", "antigravity", "acp"];
const A6: &[&str] = &["chatgpt", "claude", "grok", "opencode", "antigravity", "acp", "cursor", "cline"];
const A7: &[&str] = &["chatgpt", "claude", "grok", "opencode", "antigravity", "acp", "cursor", "cline", "pi", "muse"];

/// The `vN-base.ts` profiles (provider-aware codec of protocol N).
pub const V4_BASE: Profile =
    Profile { providers: Names::List(P4), auth_kinds: Names::List(A4), model_extra: "._:/[]-", efforts: DEFAULT_EFFORTS, max_capabilities: 64, display_names: false };
pub const V5_BASE: Profile =
    Profile { providers: Names::List(P5), auth_kinds: Names::List(A5), model_extra: "._:/[]-", efforts: DEFAULT_EFFORTS, max_capabilities: 64, display_names: false };
pub const V6_BASE: Profile =
    Profile { providers: Names::List(P6), auth_kinds: Names::List(A6), model_extra: "._:/[],=-", efforts: DEFAULT_EFFORTS, max_capabilities: 64, display_names: false };
pub const V7_BASE: Profile =
    Profile { providers: Names::List(P7), auth_kinds: Names::List(A7), model_extra: "._:/[],=-", efforts: DEFAULT_EFFORTS, max_capabilities: 128, display_names: false };
pub const V8_BASE: Profile = Profile {
    providers: Names::Open,
    auth_kinds: Names::Open,
    model_extra: "._:/[],=-",
    efforts: &["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"],
    max_capabilities: 128,
    display_names: true,
};

pub(crate) fn names_match(names: Names, value: Option<&Value>) -> bool {
    match (names, value) {
        (Names::List(list), v) => one_of(list, v),
        (Names::Open, Some(Value::String(s))) => {
            let b = s.as_bytes();
            !b.is_empty() && b.len() <= 64 && b[0].is_ascii_lowercase() && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        }
        _ => false,
    }
}

#[path = "v1_events.rs"]
pub mod events;

const MEMBER: &[&str] = &["id", "username", "email", "name", "avatarUrl", "role", "createdAt", "disabled"];
const BOT: &[&str] = &[
    "id", "provider", "name", "title", "description", "notifications", "model", "reasoningEffort", "threadId",
    "workspacePath", "preview", "updatedAt", "avatarSeed", "avatarHue", "avatarUrl", "marketplaceSource",
];
const DIRECT_MESSAGE: &[&str] = &["id", "threadId", "senderMemberId", "recipientMemberId", "text", "createdAt", "sequence"];
const BROWSER_TAB: &[&str] = &["id", "title", "url", "loading", "ownerThreadId", "ownerBotId"];
const HUES: [f64; 10] = [0.0, 30.0, 55.0, 100.0, 150.0, 185.0, 215.0, 245.0, 280.0, 320.0];
const MEMORY: &[&str] = &["id", "botId", "text", "origin", "sourceTurnId", "createdAt", "updatedAt"];
const ROUTINE: &[&str] = &["id", "botId", "name", "instruction", "active", "timezone", "trigger", "createdAt", "updatedAt"];
const ROUTINE_RUN: &[&str] = &[
    "id", "routineId", "botId", "triggerId", "kind", "scheduledFor", "routineName", "instruction", "deliveryId", "status",
    "error", "createdAt", "updatedAt",
];
const SIDEBAR: &[&str] = &["revision", "sections", "order", "agentAssignments", "agentOrder"];
const PAGE_KEYS: &[&str] = &["botId", "threadId", "activeTurnId", "revision", "messages", "references", "pageInfo", "readState"];
const CONVERSATION_KEYS: &[&str] = &["botId", "threadId", "activeTurnId", "revision", "messages", "readState"];
const READ_STATE: &[&str] = &["unreadCount", "firstUnreadMessageId", "throughMessageId"];
const DIRECT_READ_STATE: &[&str] = &["unreadCount", "firstUnreadMessageId", "throughSequence"];

fn invalid(message: &str) -> ProtocolError {
    ProtocolError::new(message)
}

// ---- value helpers ------------------------------------------------------------------------------------------

fn rec(value: &Value) -> Option<&Obj> {
    value.as_object()
}

fn string(value: &Value) -> Option<&str> {
    value.as_str()
}

fn num(value: &Value) -> Option<f64> {
    as_number(value)
}

/// `value.key` where undefined and absent are the same thing.
fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|map| map.get(key))
}

fn is_undefined(value: Option<&Value>) -> bool {
    value.is_none()
}

fn is_null(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Null))
}

fn limited(value: Option<&Value>, limit: usize) -> bool {
    matches!(value, Some(Value::String(s)) if !s.is_empty() && utf16_len(s) <= limit)
}

pub(crate) fn ident(value: Option<&Value>) -> bool {
    limited(value, 128)
}

pub(crate) fn bounded(value: Option<&Value>, limit: usize) -> bool {
    matches!(value, Some(Value::String(s)) if utf16_len(s) <= limit)
}

fn nullable_ident(value: Option<&Value>) -> bool {
    is_null(value) || ident(value)
}

fn optional_nullable_ident(value: Option<&Value>) -> bool {
    is_undefined(value) || is_null(value) || ident(value)
}

pub(crate) fn one_of(values: &[&str], value: Option<&Value>) -> bool {
    matches!(value, Some(Value::String(s)) if values.contains(&s.as_str()))
}

fn boolean(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(_)))
}

fn is_number(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Number(_)))
}

fn non_negative_integer(value: Option<&Value>) -> bool {
    value.and_then(num).is_some_and(|n| is_safe_integer(n) && n >= 0.0)
}

fn positive_integer(value: Option<&Value>) -> bool {
    value.and_then(num).is_some_and(|n| is_safe_integer(n) && n > 0.0)
}

fn integer_in_range(value: Option<&Value>, minimum: f64, maximum: f64) -> bool {
    value.and_then(num).is_some_and(|n| is_safe_integer(n) && n >= minimum && n <= maximum)
}

fn integer(value: Option<&Value>) -> bool {
    value.and_then(num).is_some_and(|n| n.is_finite() && n.fract() == 0.0)
}

fn revision(value: Option<&Value>) -> bool {
    value.and_then(num).is_some_and(|n| n.is_finite() && n.fract() == 0.0 && n >= 0.0)
}

fn hue(value: Option<&Value>) -> bool {
    value.and_then(num).is_some_and(|n| HUES.contains(&n))
}

fn timestamp(value: Option<&Value>) -> bool {
    limited(value, 64) && value.and_then(string).and_then(crate::jsdate::parse).is_some_and(f64::is_finite)
}

fn http_url(value: Option<&Value>, limit: usize) -> bool {
    if !limited(value, limit) {
        return false;
    }
    value
        .and_then(string)
        .and_then(|text| url::Url::parse(text).ok())
        .is_some_and(|url| url.scheme() == "https" || url.scheme() == "http")
}

fn ident_list(value: Option<&Value>, limit: usize) -> bool {
    matches!(value, Some(Value::Array(items)) if items.len() <= limit && items.iter().all(|i| ident(Some(i))))
}

fn request_id(value: Option<&Value>) -> bool {
    is_number(value) || ident(value)
}

fn queue_status(value: Option<&Value>) -> bool {
    one_of(&["queued", "starting", "running", "completed", "failed", "interrupted", "cancelled"], value)
}

fn queue_position(value: Option<&Value>) -> bool {
    is_null(value) || value.and_then(num).is_some_and(|n| n.fract() == 0.0 && n >= 1.0)
}

fn list_all(value: Option<&Value>, check: impl Fn(&Value) -> bool) -> bool {
    matches!(value, Some(Value::Array(items)) if items.iter().all(check))
}

// ---- projections --------------------------------------------------------------------------------------------

/// `projectV1Object`: the wire keys that are present, in wire order.
pub fn project(value: &Value, keys: &[&str]) -> Obj {
    let mut out = Obj::new();
    if let Some(map) = rec(value) {
        for key in keys {
            if let Some(item) = map.get(*key) {
                out.insert((*key).to_string(), item.clone());
            }
        }
    }
    out
}

fn project_value(value: &Value, keys: &[&str]) -> Value {
    Value::Object(project(value, keys))
}

/// Replaces `key` with the projection when it holds an object.
fn nest(map: &mut Obj, key: &str, keys: &[&str]) {
    if let Some(item) = map.get(key)
        && item.is_object() {
            let projected = project_value(item, keys);
            map.insert(key.to_string(), projected);
        }
}

/// Replaces `key` with a transformed array when it holds an array.
fn each(map: &mut Obj, key: &str, transform: impl Fn(&Value) -> Value) {
    if let Some(Value::Array(items)) = map.get(key) {
        let mapped = items.iter().map(transform).collect();
        map.insert(key.to_string(), Value::Array(mapped));
    }
}

fn each_project(map: &mut Obj, key: &str, keys: &'static [&'static str]) {
    each(map, key, |item| project_value(item, keys));
}

fn project_bot(value: &Value) -> Value {
    let mut projected = project(value, BOT);
    nest(&mut projected, "marketplaceSource", &["agentId", "versionId", "version", "skillIds", "routineIds"]);
    Value::Object(projected)
}

fn project_sidebar_layout(value: &Value) -> Value {
    let mut projected = project(value, SIDEBAR);
    each_project(&mut projected, "sections", &["id", "name"]);
    Value::Object(projected)
}

fn project_attachment(value: &Value) -> Value {
    project_value(value, &["id", "name", "size", "kind", "mimeType", "previewKind", "previewUrl"])
}

fn project_prompt_question(value: &Value) -> Value {
    let mut projected = project(value, &["id", "header", "question", "isSecret", "options"]);
    each_project(&mut projected, "options", &["label", "description"]);
    Value::Object(projected)
}

fn project_question_prompt(value: &Value) -> Value {
    let mut projected = project(value, &["requestId", "questions", "resolution"]);
    each(&mut projected, "questions", project_prompt_question);
    if let Some(resolution) = projected.get("resolution").filter(|r| r.is_object()) {
        let mut resolution = project(resolution, &["status", "responses"]);
        if let Some(Value::Object(responses)) = resolution.get("responses") {
            let mapped: Obj = responses.iter().map(|(id, response)| (id.clone(), project_value(response, &["status", "answers"]))).collect();
            resolution.insert("responses".into(), Value::Object(mapped));
        }
        projected.insert("resolution".into(), Value::Object(resolution));
    }
    Value::Object(projected)
}

fn project_exchange(value: &Value) -> Value {
    let mut projected = project(value, &["direction", "messageId", "senderBotId", "recipientBotIds", "replyToMessageId", "deliveries", "peers"]);
    each_project(&mut projected, "deliveries", &["id", "recipientBotId", "status", "position", "error"]);
    Value::Object(projected)
}

fn project_reaction(value: &Value) -> Value {
    let mut projected = project(value, &["emoji", "actor"]);
    nest(&mut projected, "actor", &["kind", "botId"]);
    Value::Object(projected)
}

pub fn project_conversation_message(value: &Value) -> Value {
    let mut projected = project(
        value,
        &[
            "id", "turnId", "author", "text", "createdAt", "status", "itemType", "source", "senderBotId", "replyToMessageId",
            "attachments", "imageGeneration", "delivery", "exchange", "reaction", "reactions", "routine", "questionPrompt",
        ],
    );
    each(&mut projected, "attachments", project_attachment);
    nest(&mut projected, "delivery", &["id", "status", "position"]);
    if projected.get("exchange").is_some_and(Value::is_object) {
        let item = project_exchange(&projected["exchange"]);
        projected.insert("exchange".into(), item);
    }
    each(&mut projected, "reactions", project_reaction);
    nest(&mut projected, "routine", &["routineId", "runId", "name", "scheduledFor"]);
    nest(&mut projected, "imageGeneration", &["prompt", "resolution", "aspectRatio", "error"]);
    if projected.get("questionPrompt").is_some_and(Value::is_object) {
        let item = project_question_prompt(&projected["questionPrompt"]);
        projected.insert("questionPrompt".into(), item);
    }
    Value::Object(projected)
}

pub(crate) fn project_conversation(value: &Value, page: bool, include_read_state: bool) -> Value {
    let mut projected = project(value, if page { PAGE_KEYS } else { CONVERSATION_KEYS });
    each(&mut projected, "messages", project_conversation_message);
    if !include_read_state {
        projected.shift_remove("readState");
    } else {
        nest(&mut projected, "readState", READ_STATE);
    }
    if page {
        if let Some(Value::Object(references)) = projected.get("references") {
            let mapped: Obj = references.iter().map(|(id, message)| (id.clone(), project_conversation_message(message))).collect();
            projected.insert("references".into(), Value::Object(mapped));
        }
        nest(&mut projected, "pageInfo", &["hasOlder", "olderCursor"]);
    }
    Value::Object(projected)
}

fn project_queue_delivery(value: &Value) -> Value {
    let mut projected = project(
        value,
        &[
            "id", "messageId", "recipientBotId", "sender", "text", "attachments", "replyToMessageId", "status", "position",
            "turnId", "error", "createdAt",
        ],
    );
    nest(&mut projected, "sender", &["kind", "botId", "routineId", "runId", "routineName", "scheduledFor"]);
    each(&mut projected, "attachments", project_attachment);
    Value::Object(projected)
}

fn project_routine_schedule(value: &Value) -> Value {
    let kind = field(value, "kind").and_then(string).unwrap_or("");
    let keys: &[&str] = match kind {
        "hourly" => &["kind", "minute"],
        "daily" | "weekdays" => &["kind", "time"],
        "weekly" => &["kind", "weekday", "time"],
        "monthly" => &["kind", "day", "time"],
        "interval" => &["kind", "amount", "unit", "anchorAt"],
        "advanced" => &["kind", "months", "days", "time"],
        "custom" => &["kind", "expression"],
        _ => &["kind"],
    };
    project_value(value, keys)
}

fn project_routine_value(value: &Obj) -> Value {
    let mut projected = value.clone();
    if let Some(trigger) = value.get("trigger").filter(|t| t.is_object()) {
        let mut item = project(trigger, &["id", "routineId", "schedule", "nextRunAt", "createdAt", "updatedAt"]);
        if item.get("schedule").is_some_and(Value::is_object) {
            let schedule = project_routine_schedule(&item["schedule"]);
            item.insert("schedule".into(), schedule);
        }
        projected.insert("trigger".into(), Value::Object(item));
    }
    Value::Object(projected)
}

fn project_usage_limit(value: &Value) -> Value {
    let mut projected = project(value, &["id", "primary", "secondary"]);
    for key in ["primary", "secondary"] {
        nest(&mut projected, key, &["usedPercent", "windowDurationMins", "resetsAt"]);
    }
    Value::Object(projected)
}

fn project_error(value: &Value) -> Res<Value> {
    let bad = || invalid("Invalid Team protocol v1 HTTP error response.");
    let mut projected = project(value, &["error", "code", "host", "client"]);
    if !bounded(projected.get("error"), 100_000) {
        return Err(bad());
    }
    const CODES: &[&str] = &[
        "client_update_required", "host_update_required", "protocol_error", "host_unavailable", "host_permissions_required",
        "session_capacity_reached", "session_expired", "session_revoked", "protocol_mismatch", "connection_failed",
    ];
    if let Some(code) = projected.get("code")
        && !one_of(CODES, Some(code)) {
            return Err(bad());
        }
    if let Some(host) = projected.get("host") {
        if !host.is_object() {
            return Err(bad());
        }
        let mut host = project(host, &["appVersion", "protocol", "capabilities"]);
        nest(&mut host, "protocol", &["minimum", "maximum"]);
        let decoded = decode_support_v1(&Value::Object(host)).map_err(|_| bad())?;
        projected.insert("host".into(), decoded.to_value());
    }
    if let Some(client) = projected.get("client") {
        if !client.is_object() {
            return Err(bad());
        }
        let client = project(client, &["appVersion", "protocol"]);
        if !bounded(client.get("appVersion"), 64) || !integer_in_range(client.get("protocol"), 1.0, 65_535.0) {
            return Err(bad());
        }
        projected.insert("client".into(), Value::Object(client));
    }
    Ok(Value::Object(projected))
}

// ---- route table --------------------------------------------------------------------------------------------

/// `teamProtocolV1HttpRoute`: the route name ("POST join") of a method and path.
pub fn route(method: &str, path: &str) -> Option<String> {
    let pathname = pathname(path);
    let exact = match format!("{method} {pathname}").as_str() {
        "GET /v1/compatibility" => "GET compatibility",
        "GET /v1/identity" => "GET identity",
        "POST /v1/invitations/preview" => "POST invitation-preview",
        "POST /v1/join" => "POST join",
        "POST /v1/join/account" => "POST join-account",
        "POST /v1/auth/login" => "POST auth-login",
        "POST /v1/auth/account" => "POST auth-account",
        "POST /v1/auth/password" => "POST auth-password",
        "GET /v1/me" => "GET me",
        "GET /v1/team/presence" => "GET team-presence",
        "GET /v1/remote-screen/capabilities" => "GET remote-capabilities",
        "POST /v1/remote-screen/sessions" => "POST remote-session",
        "PUT /v1/remote-screen/display" => "PUT remote-display",
        "GET /v1/direct/threads" => "GET direct-threads",
        "GET /v1/messages/search" => "GET message-search",
        "POST /v1/direct/messages" => "POST direct-message",
        "GET /v1/browser/tabs" => "GET browser-tabs",
        "GET /v1/browser/control" => "GET browser-control",
        "POST /v1/browser/open" => "POST browser-open",
        "POST /v1/browser/activate" => "POST browser-activate",
        "POST /v1/browser/navigate" => "POST browser-navigate",
        "POST /v1/browser/reload" => "POST browser-reload",
        "POST /v1/browser/close" => "POST browser-close",
        "POST /v1/browser/preview" => "POST browser-preview",
        "POST /v1/browser/visible" => "POST browser-visible",
        "POST /v1/attachments" => "POST attachment-upload",
        "GET /v1/team/members" => "GET team-members",
        "POST /v1/team/invites" => "POST team-invites",
        "GET /v1/team/invites" => "GET team-invites",
        "GET /v1/team/sessions" => "GET team-sessions",
        "GET /v1/agents/status" => "GET agent-status",
        "GET /v1/sidebar-layout" => "GET sidebar-layout",
        "POST /v1/sidebar-layout/actions" => "POST sidebar-action",
        "GET /v1/agents/usage" => "GET agent-usage",
        "GET /v1/agents/models" => "GET agent-models",
        "GET /v1/agents" => "GET agents",
        "POST /v1/agents" => "POST agents",
        "GET /v1/agents/conversation-reads" => "GET conversation-reads",
        "POST /v1/prompts/respond" => "POST prompt-response",
        "POST /v1/approvals/respond" => "POST approval-response",
        "POST /v1/browser-takeovers/respond" => "POST browser-takeover-response",
        _ => "",
    };
    if !exact.is_empty() {
        return Some(exact.to_string());
    }
    let segments: Vec<&str> = pathname.split('/').collect(); // ["", "v1", ...]
    let one = |s: &str| !s.is_empty();
    if segments.len() == 5 && segments[..3] == ["", "v1", "team"] && segments[3] == "members" && one(segments[4]) && method == "PATCH" {
        return Some("PATCH team-member".into());
    }
    if segments.len() >= 5 && segments[..4] == ["", "v1", "direct", "conversations"] && one(segments[4]) {
        let tail = match segments.len() {
            5 => Some(""),
            6 if segments[5] == "read" || segments[5] == "page" => Some(segments[5]),
            _ => None,
        };
        match (tail, method) {
            (Some("page"), "GET") => return Some("GET direct-conversation-page".into()),
            (Some(""), "GET") => return Some("GET direct-conversation".into()),
            (Some("read"), "POST") => return Some("POST direct-conversation-read".into()),
            _ => {}
        }
    }
    // /^\/v1\/agents\/[^/]+(?:\/(.*))?$/u
    let rest = pathname.strip_prefix("/v1/agents/")?;
    let (id, action) = match rest.split_once('/') {
        Some((id, action)) => (id, action),
        None => (rest, ""),
    };
    if id.is_empty() {
        return None;
    }
    let action = if rest.contains('/') { action } else { "" };
    let name = |s: &str| !s.is_empty() && !s.contains('/');
    if action.is_empty() && method == "PATCH" {
        return Some("PATCH agent".into());
    }
    let simple = |m: &str, route: &str| -> Option<String> { (method == m).then(|| route.to_string()) };
    match action {
        "memories" => return simple("GET", "GET memories").or_else(|| simple("POST", "POST memories")),
        "routines" => return simple("GET", "GET routines").or_else(|| simple("POST", "POST routines")),
        "avatar" if method == "PUT" || method == "DELETE" => return Some(format!("{method} agent-avatar")),
        "conversation" => return simple("GET", "GET conversation"),
        "conversation-page" => return simple("GET", "GET conversation-page"),
        "conversation/read" => return simple("POST", "POST conversation-read"),
        "messages" => return simple("POST", "POST messages"),
        "queue" => return simple("GET", "GET queue"),
        "failures/acknowledge" => return simple("POST", "POST failure-acknowledge"),
        "reactions" => return simple("POST", "POST reaction"),
        "queue/cancel" => return simple("POST", "POST queue-cancel"),
        "queue/steer" => return simple("POST", "POST queue-steer"),
        "queue/update" => return simple("POST", "POST queue-update"),
        "queue/reorder" => return simple("POST", "POST queue-reorder"),
        "interrupt" => return simple("POST", "POST interrupt"),
        _ => {}
    }
    let parts: Vec<&str> = action.split('/').collect();
    match parts.as_slice() {
        ["memories", m] if name(m) && method == "PATCH" => Some("PATCH memory".into()),
        ["routines", r] if name(r) && method == "PATCH" => Some("PATCH routine".into()),
        ["routines", r, "test"] if name(r) && method == "POST" => Some("POST routine-test".into()),
        ["routines", r, "runs"] if name(r) && method == "GET" => Some("GET routine-runs".into()),
        _ => None,
    }
}

/// `new URL(path, "http://codebot.invalid").pathname` (query and fragment dropped, dot segments resolved).
pub fn pathname(path: &str) -> String {
    let base = url::Url::parse("http://codebot.invalid").expect("static base");
    base.join(path).map_or_else(|_| path.to_string(), |u| u.path().to_string())
}

fn request_kind_object(route: &str) -> bool {
    !matches!(
        route,
        "GET compatibility" | "GET identity" | "GET me" | "GET team-presence" | "GET remote-capabilities" | "GET direct-threads"
            | "GET message-search" | "GET direct-conversation" | "GET direct-conversation-page" | "GET browser-tabs"
            | "GET browser-control" | "POST attachment-upload" | "GET team-members" | "GET team-invites" | "GET team-sessions"
            | "GET agent-status" | "GET sidebar-layout" | "GET agent-usage" | "GET agent-models" | "GET agents"
            | "GET conversation-reads" | "GET memories" | "GET routines" | "POST routine-test" | "GET routine-runs"
            | "PUT agent-avatar" | "DELETE agent-avatar" | "GET conversation" | "GET conversation-page" | "GET queue"
    )
}

/// 0 = array, 1 = nullable-object, 2 = object.
fn response_kind(route: &str) -> u8 {
    match route {
        "GET identity" => 1,
        "GET direct-threads" | "GET browser-tabs" | "GET team-members" | "GET team-invites" | "GET team-sessions"
        | "GET agent-models" | "GET agents" | "GET memories" | "GET routines" | "GET routine-runs" => 0,
        _ => 2,
    }
}

fn request_keys(route: &str) -> Option<&'static [&'static str]> {
    Some(match route {
        "POST invitation-preview" => &["inviteToken"],
        "POST join" => &["inviteToken", "username", "password"],
        "POST join-account" => &["inviteToken", "accountTicket"],
        "POST auth-login" => &["username", "password"],
        "POST auth-account" => &["accountTicket"],
        "POST auth-password" => &["currentPassword", "newPassword"],
        "POST remote-session" => &[],
        "PUT remote-display" => &["displayId"],
        "POST direct-message" => &["memberId", "text", "clientMessageId"],
        "POST direct-conversation-read" => &["throughSequence"],
        "POST browser-open" => &["url", "ownerThreadId", "ownerBotId", "focus"],
        "POST browser-activate" | "POST browser-reload" | "POST browser-close" | "POST browser-preview" => &["tabId"],
        "POST browser-navigate" => &["tabId", "direction"],
        "POST browser-visible" => &["visible", "bounds"],
        "PATCH team-member" => &["role", "disabled"],
        "POST team-invites" => &["role", "email"],
        "POST sidebar-action" => &["type", "name", "agentId", "sectionId", "direction", "steps", "beforeAgentId"],
        "POST agents" => &["name", "description", "avatarSeed", "avatarHue", "initialMessage"],
        "PATCH agent" => &["name", "title", "description", "notifications", "provider", "model", "reasoningEffort", "avatarSeed", "avatarHue"],
        "POST memories" | "PATCH memory" => &["text"],
        "POST routines" => &["botId", "name", "instruction", "active", "timezone", "schedule"],
        "PATCH routine" => &["botId", "routineId", "name", "instruction", "active", "timezone", "schedule"],
        "POST conversation-read" => &["throughMessageId"],
        "POST messages" => &["text", "attachmentDraftIds", "replyToMessageId"],
        "POST failure-acknowledge" | "POST interrupt" => &["turnId"],
        "POST reaction" => &["messageId", "emoji"],
        "POST queue-cancel" => &["deliveryId"],
        "POST queue-steer" => &["deliveryId", "expectedTurnId"],
        "POST queue-update" => &["deliveryId", "text", "keepAttachmentIds", "attachmentDraftIds"],
        "POST queue-reorder" => &["deliveryIds"],
        "POST prompt-response" => &["requestId", "answers"],
        "POST approval-response" | "POST browser-takeover-response" => &["requestId", "decision"],
        _ => return None,
    })
}

fn response_keys(route: &str) -> Option<&'static [&'static str]> {
    Some(match route {
        "GET compatibility" => &["appVersion", "protocol", "capabilities"],
        "GET identity" => &["serverId", "serverName", "fingerprint", "publicKey", "enabledOnLaunch", "logoVersion", "challenge", "signature"],
        "POST invitation-preview" => &["role", "expiresAt", "emailBound"],
        "POST join" | "POST join-account" | "POST auth-login" | "POST auth-account" => &["member", "sessionToken", "sessionExpiresAt"],
        "GET me" | "GET team-members" | "PATCH team-member" => MEMBER,
        "GET team-presence" => &["serverId", "members", "updatedAt"],
        "GET remote-capabilities" => &[
            "ready", "platform", "unattended", "runtime", "protocolVersion", "displays", "selectedDisplayId", "activeSessions", "maxSessions",
        ],
        "POST remote-session" => &[
            "id", "serverId", "viewerUrl", "viewerGrant", "displays", "selectedDisplayId", "phase", "transport", "errorCode",
            "message", "createdAt", "grantExpiresAt",
        ],
        "GET direct-threads" => &["threadId", "otherMemberId", "lastMessage", "unreadCount", "updatedAt"],
        "POST direct-message" => DIRECT_MESSAGE,
        "GET direct-conversation" => &["threadId", "otherMemberId", "messages", "revision", "readState"],
        "GET direct-conversation-page" => &["threadId", "otherMemberId", "messages", "revision", "pageInfo", "readState"],
        "POST direct-conversation-read" => DIRECT_READ_STATE,
        "GET browser-tabs" | "POST browser-open" => BROWSER_TAB,
        "GET browser-control" => &["sessions"],
        "POST browser-preview" => &["dataUrl", "width", "height"],
        "POST attachment-upload" => &["id", "name", "size", "kind", "mimeType", "previewKind", "previewUrl"],
        "POST team-invites" => &["id", "role", "expiresAt", "usedAt", "inviteUrl", "email"],
        "GET team-invites" => &["id", "role", "expiresAt", "usedAt", "email"],
        "GET team-sessions" => &["id", "memberId", "username", "createdAt", "expiresAt"],
        "GET agent-status" => &["phase", "cliVersion", "auth", "providers", "capabilities", "message", "fullAccess"],
        "GET sidebar-layout" | "POST sidebar-action" => SIDEBAR,
        "GET agent-usage" => &["limits"],
        "GET agent-models" => &["provider", "id", "name", "description", "defaultReasoningEffort", "supportedReasoningEfforts"],
        "GET agents" | "POST agents" | "PATCH agent" | "PUT agent-avatar" | "DELETE agent-avatar" => BOT,
        "GET conversation-reads" => &[],
        "GET memories" | "POST memories" | "PATCH memory" => MEMORY,
        "GET routines" | "POST routines" | "PATCH routine" => ROUTINE,
        "POST routine-test" | "GET routine-runs" => ROUTINE_RUN,
        "GET conversation" => CONVERSATION_KEYS,
        "GET conversation-page" => PAGE_KEYS,
        "GET message-search" => &["results", "total", "nextCursor"],
        "POST conversation-read" => READ_STATE,
        "POST messages" => &["messageId", "deliveries"],
        "GET queue" => &["botId", "deliveries"],
        _ => return None,
    })
}

// ---- decode -------------------------------------------------------------------------------------------------

/// `decodeTeamProtocolV1HttpRequest`.
pub fn decode_request(method: &str, path: &str, value: &Value) -> Res<Value> {
    decode_request_with(&V1, method, path, value)
}

/// The request decoder of a provider-aware profile (v1 is `V1`).
pub fn decode_request_with(profile: &Profile, method: &str, path: &str, value: &Value) -> Res<Value> {
    let bad = || invalid("Invalid Team protocol v1 HTTP request.");
    let route = route(method, path).ok_or_else(bad)?;
    if !request_kind_object(&route) || !value.is_object() {
        return Err(bad());
    }
    let keys = request_keys(&route).ok_or_else(|| invalid("Team protocol v1 HTTP request projection is missing."))?;
    let mut projected = project(value, keys);
    if route == "POST browser-visible" {
        nest(&mut projected, "bounds", &["x", "y", "width", "height"]);
    }
    if (route == "POST routines" || route == "PATCH routine")
        && projected.get("schedule").is_some_and(Value::is_object) {
            let schedule = project_routine_schedule(&projected["schedule"]);
            projected.insert("schedule".into(), schedule);
        }
    let projected = Value::Object(projected);
    if !validate_request(profile, &route, &projected) {
        return Err(bad());
    }
    Ok(projected)
}

/// `decodeTeamProtocolV1HttpResponse`.
pub fn decode_response(method: &str, path: &str, status: u16, value: &Value) -> Res<Value> {
    decode_response_with(&V1, method, path, status, value)
}

/// The response decoder of a provider-aware profile.
pub fn decode_response_with(profile: &Profile, method: &str, path: &str, status: u16, value: &Value) -> Res<Value> {
    if status >= 400 {
        if !value.is_object() || !field(value, "error").is_some_and(Value::is_string) {
            return Err(invalid("Invalid Team protocol v1 HTTP error response."));
        }
        return project_error(value);
    }
    let bad = || invalid("Invalid Team protocol v1 HTTP response.");
    let route = route(method, path).ok_or_else(bad)?;
    let shape_ok = match response_kind(&route) {
        0 => value.is_array(),
        1 => value.is_null() || value.is_object(),
        _ => value.is_object(),
    };
    if !shape_ok {
        return Err(bad());
    }
    let projected = project_response(profile, &route, value)?;
    if !validate_response(profile, &route, &projected) {
        return Err(bad());
    }
    Ok(projected)
}

fn project_response(profile: &Profile, route: &str, value: &Value) -> Res<Value> {
    if route == "GET conversation-reads"
        && let Some(map) = rec(value) {
            let mapped: Obj = map
                .iter()
                .map(|(id, state)| (id.clone(), if state.is_object() { project_value(state, READ_STATE) } else { Value::Null }))
                .collect();
            return Ok(Value::Object(mapped));
        }
    let keys = response_keys(route).ok_or_else(|| invalid("Team protocol v1 HTTP response projection is missing."))?;
    if let Value::Array(items) = value {
        let mapped = items
            .iter()
            .map(|item| {
                let mut projected = if route == "GET agents" { project_bot(item) } else { project_value(item, keys) };
                if route == "GET direct-threads" {
                    if let Value::Object(map) = &mut projected {
                        nest(map, "lastMessage", DIRECT_MESSAGE);
                    }
                } else if (route == "GET routines" || route == "GET routine-runs")
                    && let Value::Object(map) = &projected {
                        return project_routine_value(map);
                    }
                projected
            })
            .collect();
        return Ok(Value::Array(mapped));
    }
    if value.is_null() {
        return Ok(Value::Null);
    }
    let mut projected = match route {
        "POST agents" | "PATCH agent" | "PUT agent-avatar" | "DELETE agent-avatar" => match project_bot(value) {
            Value::Object(map) => map,
            _ => Obj::new(),
        },
        _ => project(value, keys),
    };
    match route {
        "POST join" | "POST join-account" | "POST auth-login" | "POST auth-account" => nest(&mut projected, "member", MEMBER),
        "GET team-presence" => {
            let mut keys = MEMBER.to_vec();
            keys.extend(["online", "typingBotId"]);
            if let Some(Value::Array(members)) = projected.get("members") {
                let mapped = members.iter().map(|m| project_value(m, &keys)).collect();
                projected.insert("members".into(), Value::Array(mapped));
            }
        }
        "GET direct-conversation" | "GET direct-conversation-page" => {
            if projected.get("messages").is_some_and(Value::is_array) {
                each(&mut projected, "messages", |m| project_value(m, DIRECT_MESSAGE));
                nest(&mut projected, "readState", DIRECT_READ_STATE);
                nest(&mut projected, "pageInfo", &["hasOlder", "olderCursor"]);
            }
        }
        "GET compatibility" => nest(&mut projected, "protocol", &["minimum", "maximum"]),
        "GET agent-status" => {
            nest(&mut projected, "auth", &["kind", "accountType", "email"]);
            let open_keys: &[&str] = &["id", "state", "version", "message", "email", "connectionState", "checkError", "displayName"];
            let closed_keys: &[&str] = &["id", "state", "version", "message", "email", "connectionState", "checkError"];
            let keys = if matches!(profile.providers, Names::Open) { open_keys } else { closed_keys };
            each(&mut projected, "providers", |item| project_value(item, keys));
            nest(&mut projected, "capabilities", &["chat", "browser", "computerUse"]);
        }
        "GET agent-usage" => each(&mut projected, "limits", project_usage_limit),
        "GET sidebar-layout" | "POST sidebar-action" => return Ok(project_sidebar_layout(&Value::Object(projected))),
        "GET remote-capabilities" | "POST remote-session" => {
            each_project(&mut projected, "displays", &["id", "label", "width", "height", "primary"]);
        }
        "GET browser-control" => {
            let mut projected = project(&Value::Object(projected), &["sessions"]);
            each_project(&mut projected, "sessions", &["id", "threadId", "turnId", "callId", "tabId", "action", "phase", "startedAt"]);
            return Ok(Value::Object(projected));
        }
        "POST routines" | "PATCH routine" | "POST routine-test" => return Ok(project_routine_value(&projected)),
        "GET conversation" => return Ok(project_conversation(&Value::Object(projected), false, true)),
        "GET conversation-page" => return Ok(project_conversation(&Value::Object(projected), true, true)),
        "GET message-search" => return Ok(project_conversation_search(&Value::Object(projected))),
        "GET queue" => each(&mut projected, "deliveries", project_queue_delivery),
        "POST messages" => each_project(&mut projected, "deliveries", &["id", "recipientBotId", "status", "position"]),
        _ => {}
    }
    Ok(Value::Object(projected))
}

// ---- request validators -------------------------------------------------------------------------------------

fn validate_request(profile: &Profile, route: &str, value: &Value) -> bool {
    let f = |key: &str| field(value, key);
    match route {
        "POST invitation-preview" => ident(f("inviteToken")),
        "POST join" => ident(f("inviteToken")) && limited(f("username"), 64) && limited(f("password"), 256),
        "POST join-account" => ident(f("inviteToken")) && ident(f("accountTicket")),
        "POST auth-login" => limited(f("username"), 64) && limited(f("password"), 256),
        "POST auth-account" => ident(f("accountTicket")),
        "POST auth-password" => limited(f("currentPassword"), 256) && limited(f("newPassword"), 256),
        "POST remote-session" => rec(value).is_some_and(Map::is_empty),
        "PUT remote-display" => ident(f("displayId")),
        "POST direct-message" => ident(f("memberId")) && limited(f("text"), 20_000) && ident(f("clientMessageId")),
        "POST direct-conversation-read" => non_negative_integer(f("throughSequence")),
        "POST browser-open" => {
            http_url(f("url"), 8_192)
                && optional_nullable_ident(f("ownerThreadId"))
                && optional_nullable_ident(f("ownerBotId"))
                && (is_undefined(f("focus")) || boolean(f("focus")))
        }
        "POST browser-activate" | "POST browser-reload" | "POST browser-close" | "POST browser-preview" => ident(f("tabId")),
        "POST browser-navigate" => ident(f("tabId")) && one_of(&["back", "forward"], f("direction")),
        "POST browser-visible" => boolean(f("visible")) && (is_undefined(f("bounds")) || browser_bounds(f("bounds"))),
        "PATCH team-member" => {
            (is_undefined(f("role")) || one_of(&["admin", "member"], f("role")))
                && (is_undefined(f("disabled")) || boolean(f("disabled")))
                && (!is_undefined(f("role")) || !is_undefined(f("disabled")))
        }
        "POST team-invites" => one_of(&["admin", "member"], f("role")) && (is_undefined(f("email")) || limited(f("email"), 254)),
        "POST sidebar-action" => sidebar_action(value),
        "POST agents" => {
            limited(f("name"), 80)
                && bounded(f("description"), 2_000)
                && matches!(f("avatarSeed"), Some(Value::String(_)))
                && (is_null(f("avatarHue")) || hue(f("avatarHue")))
                && bounded(f("initialMessage"), 100_000)
        }
        "PATCH agent" => bot_update(profile, value),
        "POST memories" | "PATCH memory" => bounded(f("text"), 20_000),
        "POST routines" => routine_mutation(value, true),
        "PATCH routine" => routine_mutation(value, false),
        "POST conversation-read" => is_null(f("throughMessageId")) || ident(f("throughMessageId")),
        "POST messages" => {
            bounded(f("text"), 100_000)
                && (is_undefined(f("attachmentDraftIds")) || ident_list(f("attachmentDraftIds"), 10))
                && optional_nullable_ident(f("replyToMessageId"))
        }
        "POST failure-acknowledge" | "POST interrupt" => ident(f("turnId")),
        "POST reaction" => ident(f("messageId")) && (is_null(f("emoji")) || bounded(f("emoji"), 32)),
        "POST queue-cancel" => ident(f("deliveryId")),
        "POST queue-steer" => ident(f("deliveryId")) && ident(f("expectedTurnId")),
        "POST queue-update" => {
            ident(f("deliveryId"))
                && bounded(f("text"), 100_000)
                && ident_list(f("keepAttachmentIds"), 10)
                && ident_list(f("attachmentDraftIds"), 10)
        }
        "POST queue-reorder" => ident_list(f("deliveryIds"), 100),
        "POST prompt-response" => request_id(f("requestId")) && prompt_answers(f("answers")),
        "POST approval-response" => request_id(f("requestId")) && one_of(&["accept", "decline"], f("decision")),
        "POST browser-takeover-response" => request_id(f("requestId")) && one_of(&["complete", "cancel"], f("decision")),
        _ => false,
    }
}

fn finite(value: Option<&Value>) -> bool {
    value.and_then(num).is_some_and(f64::is_finite)
}

fn browser_bounds(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    ["x", "y", "width", "height"].iter().all(|k| finite(field(v, k)))
}

fn sidebar_action(value: &Value) -> bool {
    let f = |key: &str| field(value, key);
    let Some(kind) = f("type").and_then(string) else { return false };
    match kind {
        "create" => limited(f("name"), 40) && (is_undefined(f("agentId")) || ident(f("agentId"))),
        "rename" => ident(f("sectionId")) && limited(f("name"), 40),
        "delete" => ident(f("sectionId")),
        "move" => ident(f("sectionId")) && one_of(&["up", "down"], f("direction")) && (is_undefined(f("steps")) || positive_integer(f("steps"))),
        "assign" => ident(f("agentId")) && nullable_ident(f("sectionId")),
        "move-agent" => ident(f("agentId")) && nullable_ident(f("sectionId")) && nullable_ident(f("beforeAgentId")),
        _ => false,
    }
}

fn bot_update(profile: &Profile, value: &Value) -> bool {
    let f = |key: &str| field(value, key);
    let names = ["name", "title", "description", "notifications", "provider", "model", "reasoningEffort", "avatarSeed", "avatarHue"];
    if !names.iter().any(|n| !is_undefined(f(n))) {
        return false;
    }
    (is_undefined(f("name")) || bounded(f("name"), 80))
        && (is_undefined(f("title")) || bounded(f("title"), 120))
        && (is_undefined(f("description")) || bounded(f("description"), 2_000))
        && (is_undefined(f("notifications")) || boolean(f("notifications")))
        && (is_undefined(f("provider")) || names_match(profile.providers, f("provider")))
        && (is_undefined(f("model")) || bounded(f("model"), 160))
        && (is_undefined(f("reasoningEffort")) || one_of(profile.efforts, f("reasoningEffort")))
        && (is_undefined(f("avatarSeed")) || bounded(f("avatarSeed"), 128))
        && (is_undefined(f("avatarHue")) || is_null(f("avatarHue")) || hue(f("avatarHue")))
}

fn routine_mutation(value: &Value, create: bool) -> bool {
    let f = |key: &str| field(value, key);
    (!create
        || (limited(f("name"), 160)
            && bounded(f("instruction"), 100_000)
            && boolean(f("active"))
            && limited(f("timezone"), 128)
            && routine_schedule(f("schedule"))))
        && (is_undefined(f("name")) || limited(f("name"), 160))
        && (is_undefined(f("instruction")) || bounded(f("instruction"), 100_000))
        && (is_undefined(f("active")) || boolean(f("active")))
        && (is_undefined(f("timezone")) || limited(f("timezone"), 128))
        && (is_undefined(f("schedule")) || routine_schedule(f("schedule")))
}

fn routine_time(value: Option<&Value>) -> bool {
    // /^([01]\d|2[0-3]):[0-5]\d$/u
    let Some(Value::String(s)) = value else { return false };
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && matches!(b[0], b'0' | b'1' | b'2')
        && b[1].is_ascii_digit()
        && (b[0] != b'2' || b[1] <= b'3')
        && (b'0'..=b'5').contains(&b[3])
        && b[4].is_ascii_digit()
}

fn routine_schedule(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |key: &str| field(v, key);
    let Some(kind) = f("kind").and_then(string) else { return false };
    match kind {
        "hourly" => integer_in_range(f("minute"), 0.0, 59.0),
        "daily" | "weekdays" => routine_time(f("time")),
        "weekly" => integer_in_range(f("weekday"), 0.0, 6.0) && routine_time(f("time")),
        "monthly" => integer_in_range(f("day"), 1.0, 31.0) && routine_time(f("time")),
        "interval" => {
            integer_in_range(f("amount"), 1.0, 100_000.0) && one_of(&["minutes", "hours", "days"], f("unit")) && timestamp(f("anchorAt"))
        }
        "advanced" => {
            matches!(f("months"), Some(Value::Array(m)) if !m.is_empty() && m.iter().all(|x| integer_in_range(Some(x), 1.0, 12.0)))
                && routine_days(f("days"))
                && routine_time_selection(f("time"))
        }
        "custom" => limited(f("expression"), 512),
        _ => false,
    }
}

fn routine_days(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let Some(kind) = field(v, "kind").and_then(string) else { return false };
    if kind == "every-day" {
        return true;
    }
    let Some(Value::Array(days)) = field(v, "days") else { return false };
    if days.is_empty() {
        return false;
    }
    match kind {
        "days-of-week" => days.iter().all(|d| integer_in_range(Some(d), 0.0, 6.0)),
        "days-of-month" => days.iter().all(|d| integer_in_range(Some(d), 1.0, 31.0)),
        _ => false,
    }
}

fn routine_time_selection(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |key: &str| field(v, key);
    (f("kind").and_then(string) == Some("at-time") && routine_time(f("time")))
        || (f("kind").and_then(string) == Some("every")
            && integer_in_range(f("amount"), 1.0, 100_000.0)
            && one_of(&["minutes", "hours"], f("unit")))
}

fn prompt_answers(value: Option<&Value>) -> bool {
    let Some(map) = value.and_then(rec) else { return false };
    map.len() <= 32
        && map.values().all(|answers| matches!(answers, Value::Array(items) if items.iter().all(|a| bounded(Some(a), 20_000))))
}

// ---- response validators ------------------------------------------------------------------------------------

fn validate_response(profile: &Profile, route: &str, value: &Value) -> bool {
    let v = Some(value);
    let list = |check: fn(Option<&Value>) -> bool| list_all(v, |item| check(Some(item)));
    match route {
        "GET compatibility" => crate::support::decode_support(value, profile.max_capabilities).is_ok(),
        "GET identity" => value.is_null() || identity(v),
        "POST invitation-preview" => {
            one_of(&["admin", "member"], field(value, "role")) && timestamp(field(value, "expiresAt")) && boolean(field(value, "emailBound"))
        }
        "POST join" | "POST join-account" | "POST auth-login" | "POST auth-account" => {
            rec(value).is_some()
                && team_member(field(value, "member"))
                && limited(field(value, "sessionToken"), 512)
                && timestamp(field(value, "sessionExpiresAt"))
        }
        "GET me" | "PATCH team-member" => team_member(v),
        "GET team-presence" => presence_snapshot(v),
        "GET remote-capabilities" => remote_capabilities(v),
        "POST remote-session" => remote_session(v),
        "GET direct-threads" => list(direct_thread),
        "POST direct-message" => direct_message(v),
        "GET direct-conversation" => direct_conversation(v, false),
        "GET direct-conversation-page" => direct_conversation(v, true),
        "POST direct-conversation-read" => direct_read_state(v),
        "GET browser-tabs" => list(browser_tab),
        "GET browser-control" => browser_control(v),
        "POST browser-open" => browser_tab(v),
        "POST browser-preview" => browser_preview(v),
        "POST attachment-upload" => attachment(v),
        "GET team-members" => list(team_member),
        "POST team-invites" => team_invite(v, true),
        "GET team-invites" => list_all(v, |i| team_invite(Some(i), false)),
        "GET team-sessions" => list(team_session),
        "GET agent-status" => agent_status(profile, v),
        "GET sidebar-layout" | "POST sidebar-action" => sidebar_layout(v),
        "GET agent-usage" => account_usage(v),
        "GET agent-models" => list_all(v, |item| agent_model_option(profile, Some(item))),
        "GET agents" => list_all(v, |item| bot_summary(profile, Some(item))),
        "POST agents" | "PATCH agent" | "PUT agent-avatar" | "DELETE agent-avatar" => bot_summary(profile, v),
        "GET conversation-reads" => rec(value).is_some_and(|m| m.values().all(|s| conversation_read_state(Some(s)))),
        "GET memories" => list(memory),
        "POST memories" | "PATCH memory" => memory(v),
        "GET routines" => list(routine),
        "POST routines" | "PATCH routine" => routine(v),
        "POST routine-test" => routine_run(v),
        "GET routine-runs" => list(routine_run),
        "GET conversation" => conversation_snapshot(v) && conversation_read_state(field(value, "readState")),
        "GET conversation-page" => conversation_page(v),
        "GET message-search" => conversation_search(v),
        "POST conversation-read" => conversation_read_state(v),
        "POST messages" => queued_message_receipt(v),
        "GET queue" => queue_snapshot(v),
        _ => false,
    }
}

fn identity(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("serverId"))
        && limited(f("serverName"), 120)
        && limited(f("fingerprint"), 256)
        && bounded(f("publicKey"), 8_192)
        && boolean(f("enabledOnLaunch"))
        && (is_null(f("logoVersion")) || ident(f("logoVersion")))
        && (is_undefined(f("challenge")) || bounded(f("challenge"), 256))
        && (is_undefined(f("signature")) || bounded(f("signature"), 512))
}

fn team_member(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && limited(f("username"), 254)
        && (is_null(f("email")) || limited(f("email"), 254))
        && (is_null(f("name")) || limited(f("name"), 120))
        && (is_null(f("avatarUrl")) || http_url(f("avatarUrl"), 2_048))
        && one_of(&["owner", "admin", "member"], f("role"))
        && timestamp(f("createdAt"))
        && boolean(f("disabled"))
}

fn presence_member(value: &Value) -> bool {
    let f = |k: &str| field(value, k);
    value.is_object()
        && ident(f("id"))
        && limited(f("username"), 254)
        && (is_null(f("email")) || limited(f("email"), 254))
        && (is_null(f("name")) || limited(f("name"), 120))
        && (is_undefined(f("avatarUrl")) || is_null(f("avatarUrl")) || http_url(f("avatarUrl"), 2_048))
        && one_of(&["owner", "admin", "member"], f("role"))
        && timestamp(f("createdAt"))
        && boolean(f("disabled"))
        && boolean(f("online"))
        && nullable_ident(f("typingBotId"))
}

fn presence_snapshot(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    nullable_ident(field(v, "serverId"))
        && matches!(field(v, "members"), Some(Value::Array(m)) if m.len() <= 100 && m.iter().all(presence_member))
        && timestamp(field(v, "updatedAt"))
}

fn remote_display(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id")) && limited(f("label"), 160) && positive_integer(f("width")) && positive_integer(f("height")) && boolean(f("primary"))
}

fn remote_capabilities(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    boolean(f("ready"))
        && one_of(&["darwin", "win32", "linux"], f("platform"))
        && boolean(f("unattended"))
        && f("runtime").and_then(string) == Some("sunshine-moonlight")
        && f("protocolVersion").and_then(num) == Some(2.0)
        && list_all(f("displays"), |d| remote_display(Some(d)))
        && nullable_ident(f("selectedDisplayId"))
        && non_negative_integer(f("activeSessions"))
        && positive_integer(f("maxSessions"))
}

fn remote_session(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && ident(f("serverId"))
        && http_url(f("viewerUrl"), 8_192)
        && limited(f("viewerGrant"), 512)
        && list_all(f("displays"), |d| remote_display(Some(d)))
        && nullable_ident(f("selectedDisplayId"))
        && one_of(&["starting_host", "connecting", "connected", "disconnecting", "error"], f("phase"))
        && one_of(&["unknown", "p2p", "relay"], f("transport"))
        && (is_null(f("errorCode"))
            || one_of(
                &[
                    "host_unavailable", "host_permissions_required", "session_capacity_reached", "session_expired",
                    "session_revoked", "protocol_mismatch", "connection_failed",
                ],
                f("errorCode"),
            ))
        && (is_null(f("message")) || bounded(f("message"), 2_000))
        && timestamp(f("createdAt"))
        && timestamp(f("grantExpiresAt"))
}

fn direct_message(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && ident(f("threadId"))
        && ident(f("senderMemberId"))
        && ident(f("recipientMemberId"))
        && f("senderMemberId") != f("recipientMemberId")
        && limited(f("text"), 20_000)
        && timestamp(f("createdAt"))
        && non_negative_integer(f("sequence"))
}

fn direct_thread(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("threadId"))
        && ident(f("otherMemberId"))
        && direct_message(f("lastMessage"))
        && non_negative_integer(f("unreadCount"))
        && timestamp(f("updatedAt"))
}

fn page_info(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    boolean(field(v, "hasOlder")) && (is_null(field(v, "olderCursor")) || bounded(field(v, "olderCursor"), 512))
}

fn direct_conversation(value: Option<&Value>, paged: bool) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("threadId"))
        && ident(f("otherMemberId"))
        && list_all(f("messages"), |m| direct_message(Some(m)))
        && revision(f("revision"))
        && (is_undefined(f("readState")) || direct_read_state(f("readState")))
        && (!paged || page_info(f("pageInfo")))
}

fn direct_read_state(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    non_negative_integer(f("unreadCount")) && nullable_ident(f("firstUnreadMessageId")) && non_negative_integer(f("throughSequence"))
}

fn browser_tab(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && bounded(f("title"), 2_000)
        && bounded(f("url"), 8_192)
        && boolean(f("loading"))
        && nullable_ident(f("ownerThreadId"))
        && nullable_ident(f("ownerBotId"))
}

fn browser_control(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    const ACTIONS: &[&str] =
        &["open", "list-tabs", "snapshot", "click", "type", "key", "scroll", "back", "forward", "reload", "screenshot", "close-tab"];
    list_all(field(v, "sessions"), |s| {
        let f = |k: &str| field(s, k);
        s.is_object()
            && ident(f("id"))
            && ident(f("threadId"))
            && ident(f("turnId"))
            && ident(f("callId"))
            && nullable_ident(f("tabId"))
            && one_of(ACTIONS, f("action"))
            && one_of(&["acting", "waiting"], f("phase"))
            && timestamp(f("startedAt"))
    })
}

fn browser_preview(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    if !bounded(f("dataUrl"), 2_000_000) {
        return false;
    }
    let text = f("dataUrl").and_then(string).unwrap_or("");
    let Some(body) = text.strip_prefix("data:image/jpeg;base64,") else { return false };
    let stripped = body.trim_end_matches('=');
    let pad = body.len() - stripped.len();
    let ok_body = !stripped.is_empty()
        && pad <= 2
        && stripped.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/');
    ok_body
        && positive_integer(f("width"))
        && f("width").and_then(num).is_some_and(|n| n <= 960.0)
        && positive_integer(f("height"))
        && f("height").and_then(num).is_some_and(|n| n <= 600.0)
}

fn team_invite(value: Option<&Value>, include_url: bool) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && one_of(&["admin", "member"], f("role"))
        && timestamp(f("expiresAt"))
        && (is_null(f("usedAt")) || timestamp(f("usedAt")))
        && (is_null(f("email")) || limited(f("email"), 254))
        && (!include_url || bounded(f("inviteUrl"), 8_192))
}

fn team_session(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id")) && ident(f("memberId")) && limited(f("username"), 254) && timestamp(f("createdAt")) && timestamp(f("expiresAt"))
}

fn agent_auth(profile: &Profile, value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    let kind = f("kind").and_then(string);
    if kind == Some("unknown") || kind == Some("signed-out") {
        return true;
    }
    if kind == Some("unsupported") {
        return bounded(f("accountType"), 160);
    }
    names_match(profile.auth_kinds, f("kind")) && (is_null(f("email")) || bounded(f("email"), 254))
}

fn provider_status(profile: &Profile, value: &Value) -> bool {
    let f = |k: &str| field(value, k);
    value.is_object()
        && names_match(profile.providers, f("id"))
        && one_of(&["not-started", "checking", "available", "sign-in-required", "not-installed", "outdated", "error"], f("state"))
        && (is_null(f("version")) || bounded(f("version"), 160))
        && (is_null(f("message")) || bounded(f("message"), 2_000))
        && (is_undefined(f("email")) || is_null(f("email")) || bounded(f("email"), 254))
        && (is_undefined(f("connectionState")) || f("connectionState").and_then(string) == Some("connecting"))
        && (is_undefined(f("checkError")) || is_null(f("checkError")) || bounded(f("checkError"), 2_000))
        && (is_undefined(f("displayName")) || (matches!(profile.providers, Names::Open) && limited(f("displayName"), 80)))
}

fn agent_status(profile: &Profile, value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    let capability = |k: &str| one_of(&["ready", "setup-required", "unavailable"], f("capabilities").and_then(|c| field(c, k)));
    one_of(&["idle", "starting", "ready", "restarting", "blocked", "stopped"], f("phase"))
        && (is_null(f("cliVersion")) || bounded(f("cliVersion"), 160))
        && agent_auth(profile, f("auth"))
        && (is_undefined(f("providers")) || list_all(f("providers"), |status| provider_status(profile, status)))
        && f("capabilities").is_some_and(Value::is_object)
        && capability("chat")
        && capability("browser")
        && capability("computerUse")
        && (is_null(f("message")) || bounded(f("message"), 2_000))
        && matches!(f("fullAccess"), Some(Value::Bool(true)))
}

fn usage_window(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    finite(f("usedPercent")) && (is_null(f("windowDurationMins")) || non_negative_integer(f("windowDurationMins"))) && (is_null(f("resetsAt")) || finite(f("resetsAt")))
}

fn account_usage(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    list_all(field(v, "limits"), |limit| {
        let f = |k: &str| field(limit, k);
        limit.is_object() && ident(f("id")) && (is_null(f("primary")) || usage_window(f("primary"))) && (is_null(f("secondary")) || usage_window(f("secondary")))
    })
}

fn agent_model_option(profile: &Profile, value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    names_match(profile.providers, f("provider"))
        && bounded(f("id"), 160)
        && limited(f("name"), 160)
        && bounded(f("description"), 2_000)
        && one_of(profile.efforts, f("defaultReasoningEffort"))
        && list_all(f("supportedReasoningEfforts"), |e| one_of(profile.efforts, Some(e)))
}

fn bot_summary(profile: &Profile, value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    let model_ok = f("model").and_then(string).is_some_and(|text| model_pattern(profile, text));
    let seed_ok = f("avatarSeed").and_then(string).is_some_and(seed_pattern);
    ident(f("id"))
        && bounded(f("name"), 80)
        && bounded(f("title"), 120)
        && bounded(f("description"), 2_000)
        && boolean(f("notifications"))
        && names_match(profile.providers, f("provider"))
        && model_ok
        && one_of(profile.efforts, f("reasoningEffort"))
        && nullable_ident(f("threadId"))
        && bounded(f("workspacePath"), 4_096)
        && bounded(f("preview"), 100_000)
        && (is_null(f("updatedAt")) || bounded(f("updatedAt"), 160))
        && seed_ok
        && (is_null(f("avatarHue")) || hue(f("avatarHue")))
        && (is_null(f("avatarUrl")) || bounded(f("avatarUrl"), 2_048))
        && (is_undefined(f("marketplaceSource")) || marketplace_source(f("marketplaceSource")))
}

/// `/^[A-Za-z0-9][A-Za-z0-9._:/-]{0,159}$/u` (the string is checked in code points, ASCII only matches).
pub(crate) fn model_pattern(profile: &Profile, text: &str) -> bool {
    let b = text.as_bytes();
    !b.is_empty()
        && b.len() <= 160
        && b[0].is_ascii_alphanumeric()
        && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || profile.model_extra.as_bytes().contains(c))
}

/// `/^[a-z0-9:-]{1,128}$/u`.
fn seed_pattern(text: &str) -> bool {
    let b = text.as_bytes();
    !b.is_empty() && b.len() <= 128 && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b':' | b'-'))
}

fn marketplace_source(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("agentId")) && ident(f("versionId")) && integer(f("version")) && ident_list(f("skillIds"), 100) && ident_list(f("routineIds"), 64)
}

fn sidebar_layout(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    if !revision(f("revision"))
        || !matches!(f("sections"), Some(Value::Array(_)))
        || !matches!(f("order"), Some(Value::Array(_)))
        || !f("agentAssignments").is_some_and(Value::is_object)
        || !matches!(f("agentOrder"), Some(Value::Array(_)))
    {
        return false;
    }
    let (Some(Value::Array(sections)), Some(Value::Array(order)), Some(Value::Object(assign)), Some(Value::Array(agent_order))) =
        (f("sections"), f("order"), f("agentAssignments"), f("agentOrder"))
    else {
        return false;
    };
    sections.len() <= 100
        && sections.iter().all(|s| {
            s.is_object() && ident(field(s, "id")) && bounded(field(s, "name"), 40) && field(s, "name").and_then(string).is_some_and(|n| !n.is_empty())
        })
        && order.iter().all(|i| ident(Some(i)))
        && assign.values().all(|i| ident(Some(i)))
        && agent_order.iter().all(|i| ident(Some(i)))
        && {
            let mut seen = std::collections::HashSet::new();
            agent_order.iter().all(|i| seen.insert(i.as_str().unwrap_or("")))
        }
}

fn memory(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && ident(f("botId"))
        && bounded(f("text"), 20_000)
        && one_of(&["automatic", "manual"], f("origin"))
        && nullable_ident(f("sourceTurnId"))
        && timestamp(f("createdAt"))
        && timestamp(f("updatedAt"))
}

fn routine(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    let Some(trigger) = f("trigger").filter(|t| t.is_object()) else { return false };
    let t = |k: &str| field(trigger, k);
    ident(f("id"))
        && ident(f("botId"))
        && limited(f("name"), 160)
        && bounded(f("instruction"), 100_000)
        && boolean(f("active"))
        && limited(f("timezone"), 128)
        && ident(t("id"))
        && ident(t("routineId"))
        && routine_schedule(t("schedule"))
        && timestamp(t("nextRunAt"))
        && timestamp(t("createdAt"))
        && timestamp(t("updatedAt"))
        && timestamp(f("createdAt"))
        && timestamp(f("updatedAt"))
}

fn routine_run(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && ident(f("routineId"))
        && ident(f("botId"))
        && nullable_ident(f("triggerId"))
        && one_of(&["scheduled", "manual"], f("kind"))
        && timestamp(f("scheduledFor"))
        && limited(f("routineName"), 160)
        && bounded(f("instruction"), 100_000)
        && nullable_ident(f("deliveryId"))
        && one_of(&["queued", "running", "needs-attention", "succeeded", "failed", "interrupted", "cancelled"], f("status"))
        && (is_null(f("error")) || bounded(f("error"), 100_000))
        && timestamp(f("createdAt"))
        && timestamp(f("updatedAt"))
}

fn conversation_read_state(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    revision(f("unreadCount")) && nullable_ident(f("firstUnreadMessageId")) && nullable_ident(f("throughMessageId"))
}

pub(crate) fn conversation_snapshot(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("botId"))
        && nullable_ident(f("threadId"))
        && nullable_ident(f("activeTurnId"))
        && revision(f("revision"))
        && list_all(f("messages"), |m| conversation_message(Some(m)))
}

fn conversation_page(value: Option<&Value>) -> bool {
    if !conversation_snapshot(value) {
        return false;
    }
    let Some(v) = value else { return false };
    let f = |k: &str| field(v, k);
    if !matches!(f("messages"), Some(Value::Array(m)) if m.len() <= 100) {
        return false;
    }
    f("references").and_then(rec).is_some_and(|r| r.values().all(|m| conversation_message(Some(m))))
        && f("pageInfo").is_some_and(Value::is_object)
        && boolean(f("pageInfo").and_then(|p| field(p, "hasOlder")))
        && (is_null(f("pageInfo").and_then(|p| field(p, "olderCursor"))) || matches!(f("pageInfo").and_then(|p| field(p, "olderCursor")), Some(Value::String(_))))
        && (is_undefined(f("readState")) || conversation_read_state(f("readState")))
}

fn conversation_message(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && matches!(f("text"), Some(Value::String(_)))
        && bounded(f("createdAt"), 160)
        && one_of(&["user", "assistant", "agent", "system"], f("author"))
        && one_of(&["streaming", "completed", "failed", "interrupted"], f("status"))
        && (is_undefined(f("turnId")) || ident(f("turnId")))
        && (is_undefined(f("itemType")) || bounded(f("itemType"), 128))
        && (is_undefined(f("source")) || one_of(&["user", "assistant", "agent", "system", "routine"], f("source")))
        && (is_undefined(f("senderBotId")) || ident(f("senderBotId")))
        && optional_nullable_ident(f("replyToMessageId"))
        && (is_undefined(f("attachments")) || attachments(f("attachments")))
        && (is_undefined(f("delivery")) || conversation_delivery(f("delivery")))
        && (is_undefined(f("exchange")) || exchange(f("exchange")))
        && (is_undefined(f("reaction")) || is_null(f("reaction")) || bounded(f("reaction"), 32))
        && (is_undefined(f("reactions")) || matches!(f("reactions"), Some(Value::Array(r)) if r.len() <= 100 && r.iter().all(|x| reaction(Some(x)))))
        && (is_undefined(f("routine")) || routine_reference(f("routine")))
        && (is_undefined(f("imageGeneration")) || image_generation(f("imageGeneration")))
        && (is_undefined(f("questionPrompt")) || question_prompt(f("questionPrompt")))
}

fn conversation_delivery(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    ident(field(v, "id")) && queue_status(field(v, "status")) && queue_position(field(v, "position"))
}

fn exchange(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    one_of(&["incoming", "outgoing"], f("direction"))
        && ident(f("messageId"))
        && ident(f("senderBotId"))
        && ident_list(f("recipientBotIds"), 100)
        && nullable_ident(f("replyToMessageId"))
        && matches!(f("deliveries"), Some(Value::Array(d)) if d.len() <= 100 && d.iter().all(|x| {
            let g = |k: &str| field(x, k);
            x.is_object() && ident(g("id")) && ident(g("recipientBotId")) && queue_status(g("status")) && queue_position(g("position"))
                && (is_null(g("error")) || bounded(g("error"), 100_000))
        }))
}

fn reaction(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let actor = field(v, "actor").filter(|a| a.is_object());
    bounded(field(v, "emoji"), 32)
        && actor.is_some_and(|a| {
            let kind = field(a, "kind").and_then(string);
            kind == Some("user") || (kind == Some("bot") && ident(field(a, "botId")))
        })
}

fn routine_reference(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("routineId")) && ident(f("runId")) && limited(f("name"), 160) && timestamp(f("scheduledFor"))
}

fn image_generation(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    (is_undefined(f("prompt")) || matches!(f("prompt"), Some(Value::String(_))))
        && matches!(f("resolution"), Some(Value::String(_)))
        && one_of(&["square", "portrait", "landscape"], f("aspectRatio"))
        && (is_undefined(f("error")) || matches!(f("error"), Some(Value::String(_))))
}

fn prompt_question(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    bounded(f("id"), 128)
        && bounded(f("header"), 120)
        && bounded(f("question"), 2_000)
        && boolean(f("isSecret"))
        && (is_null(f("options"))
            || matches!(f("options"), Some(Value::Array(o)) if o.len() <= 5 && o.iter().all(|x| {
                x.is_object() && bounded(field(x, "label"), 120) && bounded(field(x, "description"), 2_000)
            })))
}

fn question_prompt(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    request_id(f("requestId"))
        && matches!(f("questions"), Some(Value::Array(q)) if q.len() <= 32 && q.iter().all(|x| prompt_question(Some(x))))
        && (is_null(f("resolution")) || prompt_resolution(f("resolution")))
}

fn prompt_resolution(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let status = field(v, "status").and_then(string);
    if status == Some("cancelled") || status == Some("expired") {
        return true;
    }
    status == Some("answered")
        && field(v, "responses").and_then(rec).is_some_and(|responses| {
            responses.values().all(|response| {
                if !response.is_object() {
                    return false;
                }
                let st = field(response, "status").and_then(string);
                st == Some("skipped")
                    || (st == Some("answered")
                        && match field(response, "answers") {
                            None => true,
                            Some(Value::Array(a)) => a.iter().all(Value::is_string),
                            Some(_) => false,
                        })
            })
        })
}

fn attachments(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Array(items)) if items.len() <= 10 && items.iter().all(|i| attachment(Some(i))))
}

fn attachment(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && bounded(f("name"), 255)
        && f("size").and_then(num).is_some_and(|n| n >= 0.0)
        && one_of(&["image", "file"], f("kind"))
        && bounded(f("mimeType"), 255)
        && one_of(&["image", "pdf", "text", "none"], f("previewKind"))
        && (is_null(f("previewUrl")) || bounded(f("previewUrl"), 2_048))
}

pub(crate) fn conversation_search(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    list_all(f("results"), |r| r.is_object() && ident(field(r, "botId")) && conversation_message(field(r, "message")))
        && non_negative_integer(f("total"))
        && (is_null(f("nextCursor")) || bounded(f("nextCursor"), 512))
}

fn queued_message_receipt(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("messageId"))
        && list_all(f("deliveries"), |d| {
            let g = |k: &str| field(d, k);
            d.is_object() && ident(g("id")) && ident(g("recipientBotId")) && queue_status(g("status")) && queue_position(g("position"))
        })
}

fn queue_snapshot(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    ident(field(v, "botId")) && list_all(field(v, "deliveries"), |d| queue_delivery(Some(d)))
}

fn queue_delivery(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && ident(f("messageId"))
        && ident(f("recipientBotId"))
        && queue_sender(f("sender"))
        && bounded(f("text"), 100_000)
        && attachments(f("attachments"))
        && nullable_ident(f("replyToMessageId"))
        && queue_status(f("status"))
        && queue_position(f("position"))
        && nullable_ident(f("turnId"))
        && (is_null(f("error")) || bounded(f("error"), 100_000))
        && bounded(f("createdAt"), 160)
}

fn queue_sender(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    match f("kind").and_then(string) {
        Some("user") => true,
        Some("bot") => ident(f("botId")),
        Some("routine") => ident(f("routineId")) && ident(f("runId")) && bounded(f("routineName"), 80) && bounded(f("scheduledFor"), 160),
        _ => false,
    }
}

/// `projectProviderAwareConversationSearch` (same as the v1 one).
pub(crate) fn project_conversation_search(value: &Value) -> Value {
    let mut projected = project(value, &["results", "total", "nextCursor"]);
    each(&mut projected, "results", |result| {
        let mut item = project(result, &["botId", "message"]);
        if item.get("message").is_some_and(Value::is_object) {
            let message = project_conversation_message(&item["message"]);
            item.insert("message".into(), message);
        }
        Value::Object(item)
    });
    Value::Object(projected)
}
