//! Event codecs of the Team protocol: the optional events (`optional-events.ts`, one function per feature file),
//! `optionalTeamEventToCurrent` and `withAgentTaskEventUiBlocks`. Every function returns the same JSON text as the
//! TypeScript one (`Ok(None)` is `null`, an error carries the TypeScript message).

use serde_json::{Map, Value};
use url::Url;

use crate::conversation::agent_task_conversation;
use crate::error::ProtocolError;
use crate::ipc::{bounded, flag, ident, is_agent_provider, is_sidebar_layout_snapshot, num, one_of, rec, string};
use crate::js::{is_safe_integer, utf16_len};
use crate::marks::with_conversation_ui_blocks;
use crate::wire::route_codec;

type Obj = Map<String, Value>;
/// `Ok(None)`: not an event of this feature (`null`); `Err`: the codec throws.
pub type EventResult = Result<Option<Value>, ProtocolError>;

fn fail<T>(message: &str) -> Result<T, ProtocolError> {
    Err(ProtocolError::new(message))
}

fn with_type(kind: &str, rest: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    let mut out = Obj::new();
    out.insert("type".into(), kind.into());
    for (key, value) in rest {
        out.insert(key.into(), value);
    }
    Value::Object(out)
}

fn type_is(value: &Value, kind: &str) -> bool {
    value.as_object().and_then(|m| m.get("type")).and_then(Value::as_str) == Some(kind)
}

fn route_response(path: &str, input: Option<&Value>) -> Result<Value, ProtocolError> {
    route_codec(path).unwrap_or_else(|| panic!("no codec for {path}")).response.decode(input)
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|m| m.get(key))
}

/// An object made of the listed keys of `value` (absent keys are left out: `undefined`).
fn pick(value: &Value, keys: &[&str]) -> Value {
    let mut out = Obj::new();
    for key in keys {
        if let Some(item) = field(value, key) {
            out.insert((*key).into(), item.clone());
        }
    }
    Value::Object(out)
}

fn id_text(value: Option<&Value>) -> bool {
    ident(value)
}

/// `{ type, key }` events whose key is an `isString` text of 1 to 128 units.
fn keyed(value: &Value, kind: &str, key: &'static str, message: &str) -> EventResult {
    if !type_is(value, kind) {
        return Ok(None);
    }
    if !id_text(field(value, key)) {
        return fail(message);
    }
    Ok(Some(with_type(kind, [(key, field(value, key).cloned().unwrap_or(Value::Null))])))
}

/// `{ type, key }` events decoded by the admin `identifier` decoder.
fn identified(value: &Value, kind: &str, key: &'static str, message: &str) -> EventResult {
    let _ = message;
    if !type_is(value, kind) {
        return Ok(None);
    }
    let decoded = crate::wire::Schema::Identifier.decode(field(value, key))?;
    Ok(Some(with_type(kind, [(key, decoded)])))
}

fn plain(value: &Value, kind: &str) -> EventResult {
    Ok(type_is(value, kind).then(|| with_type(kind, [])))
}

fn agent_access(value: &Value) -> EventResult {
    if !type_is(value, "agent-access-changed") {
        return Ok(None);
    }
    let revision = crate::wire::Schema::Count.decode(field(value, "revision"))?;
    Ok(Some(with_type("agent-access-changed", [("revision", revision)])))
}

/// The route response of a snapshot, rebuilt as `{ type, ...snapshot }`.
fn snapshot_event(value: &Value, kind: &str, path: &str, keys: &[&str]) -> EventResult {
    if !type_is(value, kind) {
        return Ok(None);
    }
    let input = pick(value, keys);
    let decoded = route_response(path, Some(&input))?;
    let mut out = Obj::new();
    out.insert("type".into(), kind.into());
    if let Value::Object(map) = decoded {
        out.extend(map);
    }
    Ok(Some(Value::Object(out)))
}

fn agent_hidden(value: &Value) -> EventResult {
    if !type_is(value, "hidden-agents-changed") {
        return Ok(None);
    }
    let decoded = route_response("/v1/hidden-agents", Some(&pick(value, &["agents"])))?;
    Ok(Some(with_type("hidden-agents-changed", [("agents", field(&decoded, "agents").cloned().unwrap_or(Value::Null))])))
}

fn notification_levels(value: &Value) -> EventResult {
    if !type_is(value, "agent-notification-levels-changed") {
        return Ok(None);
    }
    let decoded = route_response("/v1/agent-notification-levels", Some(&pick(value, &["server", "agents"])))?;
    Ok(Some(with_type(
        "agent-notification-levels-changed",
        [("server", field(&decoded, "server").cloned().unwrap_or(Value::Null)), ("agents", field(&decoded, "agents").cloned().unwrap_or(Value::Null))],
    )))
}

pub(crate) fn https_origin(text: &str) -> bool {
    Url::parse(text).is_ok_and(|url| url.scheme() == "https" && url.origin().ascii_serialization() == text)
}

fn http_sign_in(value: &Value) -> EventResult {
    if !type_is(value, "browser-http-sign-in-changed") {
        return Ok(None);
    }
    let decoded = route_response("/v1/browser/http-sign-in", Some(&pick(value, &["tabs"])))?;
    let tabs = field(&decoded, "tabs").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut out = Vec::new();
    for entry in &tabs {
        if !string(field(entry, "origin")).is_some_and(https_origin) {
            return fail("Invalid browser HTTP sign-in prompt.");
        }
        out.push(pick(entry, &["tabId", "origin", "refused"]));
    }
    Ok(Some(with_type("browser-http-sign-in-changed", [("tabs", Value::Array(out))])))
}

fn tab_list_event(value: &Value, kind: &str, path: &str, key: &'static str) -> EventResult {
    if !type_is(value, kind) {
        return Ok(None);
    }
    let decoded = route_response(path, Some(&pick(value, &[key])))?;
    Ok(Some(with_type(kind, [(key, field(&decoded, key).cloned().unwrap_or(Value::Null))])))
}

fn agent_tasks(value: &Value) -> EventResult {
    let Some(kind) = value.as_object().and_then(|m| m.get("type")).and_then(Value::as_str) else { return Ok(None) };
    match kind {
        "agent-tasks-changed" => {
            let decoded = route_response("/v1/agent-tasks/list", field(value, "snapshot"))?;
            Ok(Some(with_type(kind, [("snapshot", decoded)])))
        }
        "agent-task-conversation" => {
            let task_id = crate::wire::Schema::Identifier.decode(field(value, "taskId"))?;
            let decoded = agent_task_conversation(field(value, "snapshot"))?;
            if !crate::agent_events::is_conversation_snapshot(Some(&decoded)) {
                return fail("Invalid agent task conversation event.");
            }
            Ok(Some(with_type(kind, [("taskId", task_id), ("snapshot", decoded)])))
        }
        "agent-task-conversation-delta" => {
            let schema = delta_schema();
            let decoded = schema.decode(Some(value))?;
            Ok(Some(with_type(kind, [])).map(|mut event| {
                if let (Value::Object(target), Value::Object(source)) = (&mut event, decoded) {
                    for key in ["taskId", "agentId", "threadId", "turnId", "messageId", "delta", "createdAt", "revision"] {
                        if let Some(item) = source.get(key) {
                            target.insert(key.into(), item.clone());
                        }
                    }
                }
                event
            }))
        }
        _ => Ok(None),
    }
}

fn delta_schema() -> &'static crate::wire::Schema {
    use std::sync::OnceLock;
    static SCHEMA: OnceLock<crate::wire::Schema> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let id = serde_json::json!({"op": "identifier"});
        let json = serde_json::json!({"op": "fields", "required": {
            "taskId": id, "agentId": id, "threadId": id, "turnId": id, "messageId": id,
            "delta": {"op": "string", "max": 100000},
            "createdAt": {"op": "string", "max": 160},
            "revision": {"op": "check", "kind": "num", "numeric": "isSafeInteger", "min": 0, "message": "Invalid agent task revision."}
        }, "optional": {}});
        crate::wire::schema_from_json(&json).expect("delta schema")
    })
}

fn channel_event(value: &Value) -> EventResult {
    let Some(kind) = string(field(value, "type")).filter(|_| value.is_object()) else { return Ok(None) };
    match kind {
        "channel-memories-changed" | "channel-routines-changed" => {
            if !id_text(field(value, "channelId")) {
                return fail("Invalid channel event.");
            }
            Ok(Some(with_type(kind, [("channelId", field(value, "channelId").cloned().unwrap_or(Value::Null))])))
        }
        "channels-changed" => {
            let revision_ok = num(field(value, "revision")).is_some_and(|n| is_safe_integer(n) && n >= 0.0);
            if !id_text(field(value, "channelId")) || !revision_ok {
                return fail("Invalid channel event.");
            }
            Ok(Some(with_type(kind, [("channelId", field(value, "channelId").cloned().unwrap_or(Value::Null)), ("revision", field(value, "revision").cloned().unwrap_or(Value::Null))])))
        }
        _ => Ok(None),
    }
}

fn group_chat_event(value: &Value) -> EventResult {
    let Some(kind) = string(field(value, "type")).filter(|_| value.is_object()) else { return Ok(None) };
    let channel_id = || field(value, "channelId").cloned().unwrap_or(Value::Null);
    match kind {
        "channel-people-changed" => {
            if !id_text(field(value, "channelId")) {
                return fail("Invalid group chat event.");
            }
            Ok(Some(with_type(kind, [("channelId", channel_id())])))
        }
        "channel-typing" => {
            let typing = matches!(field(value, "typing"), Some(Value::Bool(_)));
            if !id_text(field(value, "channelId")) || !id_text(field(value, "memberId")) || !typing {
                return fail("Invalid group chat event.");
            }
            let member_id = field(value, "memberId").cloned().unwrap_or(Value::Null);
            let flag = field(value, "typing").cloned().unwrap_or(Value::Null);
            Ok(Some(with_type(kind, [("channelId", channel_id()), ("memberId", member_id), ("typing", flag)])))
        }
        _ => Ok(None),
    }
}

const APPEARANCE_SHAPES: &[&str] = &["squircle", "cercle", "galet", "capsule", "carre", "losange", "triangle", "pentagone", "hexagone", "nuage"];

pub(crate) fn is_color(value: Option<&Value>) -> bool {
    string(value).is_some_and(|s| s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

fn host_appearance(value: &Value) -> EventResult {
    if !type_is(value, "host-appearance") {
        return Ok(None);
    }
    let invalid = || fail("Invalid host appearance event.");
    if !id_text(field(value, "serverId")) {
        return invalid();
    }
    let server_id = field(value, "serverId").cloned().unwrap_or(Value::Null);
    let appearance = field(value, "appearance");
    if matches!(appearance, Some(Value::Null)) {
        return Ok(Some(with_type("host-appearance", [("serverId", server_id), ("appearance", Value::Null)])));
    }
    let Some(map) = rec(appearance) else { return invalid() };
    let color = map.get("color");
    if !one_of(APPEARANCE_SHAPES, map.get("shape")) || !(matches!(color, Some(Value::Null)) || is_color(color)) {
        return invalid();
    }
    let parsed = with_type_less([("shape", map["shape"].clone()), ("color", map["color"].clone())]);
    Ok(Some(with_type("host-appearance", [("serverId", server_id), ("appearance", parsed)])))
}

fn with_type_less(rest: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(rest.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn host_restart(value: &Value) -> EventResult {
    if !type_is(value, "host-restart") {
        return Ok(None);
    }
    let version = field(value, "version");
    let version_ok = matches!(version, Some(Value::Null)) || string(version).is_some_and(|s| !s.is_empty() && utf16_len(s) <= 64);
    if !one_of(&["none", "waiting", "restarting"], field(value, "state")) || !version_ok {
        return fail("Invalid host restart event.");
    }
    Ok(Some(with_type("host-restart", [("state", field(value, "state").cloned().unwrap_or(Value::Null)), ("version", version.cloned().unwrap_or(Value::Null))])))
}

/// The `leftover-reminder` case of `isAgentEvent`.
fn is_leftover_reminder(value: &Value) -> bool {
    let finite = |v: Option<&Value>| num(v).is_some_and(f64::is_finite);
    one_of(&["reminder", "job-ask", "job-started"], field(value, "kind"))
        && is_agent_provider(field(value, "provider"))
        && num(field(value, "leftPercent")).is_some_and(|n| (0.0..=100.0).contains(&n))
        && (matches!(field(value, "resetsAt"), Some(Value::Null)) || finite(field(value, "resetsAt")))
        && (field(value, "job").is_none() || bounded(field(value, "job"), 200))
}

fn leftover_reminder(value: &Value) -> EventResult {
    if !type_is(value, "leftover-reminder") || !is_leftover_reminder(value) {
        return Ok(None);
    }
    let mut out = Obj::new();
    out.insert("type".into(), "leftover-reminder".into());
    for key in ["kind", "provider", "leftPercent", "resetsAt"] {
        out.insert(key.into(), field(value, key).cloned().unwrap_or(Value::Null));
    }
    if let Some(job) = field(value, "job") {
        out.insert("job".into(), job.clone());
    }
    Ok(Some(Value::Object(out)))
}

fn text_within(value: Option<&Value>, max: usize) -> bool {
    bounded(value, max)
}

fn live_voice(value: &Value) -> EventResult {
    if !type_is(value, "live-voice") {
        return Ok(None);
    }
    let invalid = || fail("Invalid live voice event.");
    if !id_text(field(value, "sessionId")) {
        return invalid();
    }
    let session = field(value, "sessionId").cloned().unwrap_or(Value::Null);
    match string(field(value, "kind")) {
        Some("transcript") => {
            if !one_of(&["user", "assistant"], field(value, "role")) || !text_within(field(value, "text"), 100_000) || !flag(field(value, "final")) {
                return invalid();
            }
            Ok(Some(with_type("live-voice", [("kind", "transcript".into()), ("sessionId", session), ("role", field(value, "role").cloned().unwrap_or(Value::Null)), ("text", field(value, "text").cloned().unwrap_or(Value::Null)), ("final", field(value, "final").cloned().unwrap_or(Value::Null))])))
        }
        Some("ended") => {
            let error = field(value, "error");
            if !(matches!(error, Some(Value::Null)) || text_within(error, 4_000)) {
                return invalid();
            }
            Ok(Some(with_type("live-voice", [("kind", "ended".into()), ("sessionId", session), ("error", error.cloned().unwrap_or(Value::Null))])))
        }
        _ => invalid(),
    }
}

fn machine_alert(value: &Value) -> EventResult {
    if !type_is(value, "machine-alert") {
        return Ok(None);
    }
    let percent = |v: Option<&Value>| num(v).is_some_and(|n| is_safe_integer(n) && (0.0..=100.0).contains(&n));
    if !id_text(field(value, "alertId")) || !one_of(&["disk", "memory", "cpu"], field(value, "metric")) || !percent(field(value, "percent")) || !percent(field(value, "level")) {
        return fail("Invalid machine alert event.");
    }
    Ok(Some(pick_typed(value, "machine-alert", &["alertId", "metric", "percent", "level"])))
}

fn pick_typed(value: &Value, kind: &str, keys: &[&str]) -> Value {
    let mut out = Obj::new();
    out.insert("type".into(), kind.into());
    for key in keys {
        out.insert((*key).into(), field(value, key).cloned().unwrap_or(Value::Null));
    }
    Value::Object(out)
}

fn quiet_turn(value: &Value) -> EventResult {
    if !type_is(value, "quiet-turn-completed") {
        return Ok(None);
    }
    let origin = field(value, "origin");
    let all_text = ["agentId", "threadId", "turnId", "status"].iter().all(|k| string(field(value, k)).is_some());
    if !all_text || !(origin.is_none() || one_of(&["user", "routine", "agent", "unknown"], origin)) {
        return fail("Invalid quiet turn completion.");
    }
    let mut out = pick_typed(value, "quiet-turn-completed", &["agentId", "threadId", "turnId", "status"]);
    if let (Some(origin), Value::Object(map)) = (origin, &mut out) {
        map.insert("origin".into(), origin.clone());
    }
    Ok(Some(out))
}

fn sidebar_pins(value: &Value) -> EventResult {
    if !type_is(value, "sidebar-pins-changed") {
        return Ok(None);
    }
    let decoded = route_response("/v1/sidebar-pins", Some(&pick(value, &["items", "updatedAt"])))?;
    let items = field(&decoded, "items").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut out = Vec::new();
    for entry in &items {
        if !one_of(&["agent", "channel"], field(entry, "kind")) || string(field(entry, "id")).is_none() {
            return fail("Invalid pinned chats event.");
        }
        out.push(pick(entry, &["kind", "id"]));
    }
    let updated = field(&decoded, "updatedAt").filter(|v| v.is_string()).cloned().unwrap_or(Value::Null);
    Ok(Some(with_type("sidebar-pins-changed", [("items", Value::Array(out)), ("updatedAt", updated)])))
}

fn sidebar_placements(value: &Value) -> EventResult {
    if !type_is(value, "sidebar-placements-changed") {
        return Ok(None);
    }
    let event = pick_typed(value, "sidebar-placements-changed", &["placements", "updatedAt"]);
    if !crate::agent_events::is_agent_event(&event) {
        return fail("Invalid sidebar places event.");
    }
    Ok(Some(event))
}

fn sidebar_archive(value: &Value) -> EventResult {
    if !type_is(value, "sidebar-archive-changed") {
        return Ok(None);
    }
    let event = pick_typed(value, "sidebar-archive-changed", &["agents", "channels", "updatedAt"]);
    if !crate::agent_events::is_agent_event(&event) {
        return fail("Invalid sidebar archive event.");
    }
    Ok(Some(event))
}

/// The project events of the host (`projectsWireEvent`): sent to the clients with `projects-v1`, so the phone sees a
/// project change at once. They are not in [`optional_team_event`]: a desktop that reads a remote host handles them
/// apart. The lists are checked as lists only; the client decodes each entry.
pub fn projects_event(value: &Value) -> EventResult {
    let Some(kind) = field(value, "type").and_then(Value::as_str) else { return Ok(None) };
    let (keys, lists): (&[&str], &[&str]) = match kind {
        "projects-changed" => (&["projectId", "projects"], &["projects"]),
        "project-chats-changed" => (&["projectId", "chats", "removedTaskIds"], &["chats", "removedTaskIds"]),
        "project-activity-changed" => (&["activity"], &["activity"]),
        "project-sharing-changed" => (&["projectId"], &[]),
        _ => return Ok(None),
    };
    let project_id_ok = kind == "project-activity-changed"
        || matches!(field(value, "projectId"), Some(Value::String(_)))
        || (kind == "projects-changed" && matches!(field(value, "projectId"), None | Some(Value::Null)));
    if !project_id_ok || lists.iter().any(|name| !field(value, name).is_some_and(Value::is_array)) {
        return fail("Invalid projects event.");
    }
    Ok(Some(pick_typed(value, kind, keys)))
}

fn sidebar_folders(value: &Value) -> EventResult {
    if !type_is(value, "sidebar-folders-changed") {
        return Ok(None);
    }
    let decoded = route_response("/v1/sidebar-folders", field(value, "layout"))?;
    if !is_sidebar_layout_snapshot(Some(&decoded)) {
        return fail("Invalid sidebar folders event.");
    }
    Ok(Some(with_type("sidebar-folders-changed", [("layout", decoded)])))
}

fn string_check(value: Option<&Value>, max: usize, min: usize) -> bool {
    string(value).is_some_and(|s| utf16_len(s) >= min && utf16_len(s) <= max)
}

fn web_url(value: Option<&Value>) -> bool {
    string_check(value, 8_192, 1) && string(value).and_then(|s| Url::parse(s).ok()).is_some_and(|u| u.scheme() == "http" || u.scheme() == "https")
}

fn tab_id(value: Option<&Value>) -> bool {
    string(value).is_some_and(|s| (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
}

fn finite_within(value: Option<&Value>, max: f64, min: f64) -> bool {
    num(value).is_some_and(|n| n.is_finite() && n >= min && n <= max)
}

fn client_target(value: Option<&Value>) -> Option<Value> {
    let map = rec(value)?;
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let key = keys.join(",");
    match key.as_str() {
        "ref" => string_check(map.get("ref"), 128, 1).then(|| with_type_less([("ref", map["ref"].clone())])),
        "css" => string_check(map.get("css"), 2_000, 1).then(|| with_type_less([("css", map["css"].clone())])),
        "text" => string_check(map.get("text"), 500, 1).then(|| with_type_less([("text", map["text"].clone())])),
        "x,y" => (finite_within(map.get("x"), 100_000.0, 0.0) && finite_within(map.get("y"), 100_000.0, 0.0)).then(|| with_type_less([("x", map["x"].clone()), ("y", map["y"].clone())])),
        _ => None,
    }
}

fn client_command(value: Option<&Value>) -> Option<Value> {
    let map = rec(value)?;
    let kind = string(map.get("kind"));
    let obj = |pairs: Vec<(&'static str, Value)>| Some(with_type_less(pairs));
    if kind == Some("open") {
        return web_url(map.get("url")).then(|| with_type_less([("kind", "open".into()), ("url", map["url"].clone())]));
    }
    if !tab_id(map.get("tabId")) {
        return None;
    }
    let id = map["tabId"].clone();
    match kind? {
        "navigate" => {
            if map.contains_key("url") {
                return web_url(map.get("url")).then(|| with_type_less([("kind", "navigate".into()), ("tabId", id), ("url", map["url"].clone())]));
            }
            one_of(&["back", "forward", "reload"], map.get("direction")).then(|| with_type_less([("kind", "navigate".into()), ("tabId", id), ("direction", map["direction"].clone())]))
        }
        k @ ("snapshot" | "screenshot" | "close_tab") => obj(vec![("kind", k.into()), ("tabId", id)]),
        "click" => client_target(map.get("target")).and_then(|t| obj(vec![("kind", "click".into()), ("tabId", id), ("target", t)])),
        "type" => {
            if !flag(map.get("submit")) {
                return None;
            }
            let target = client_target(map.get("target"))?;
            string_check(map.get("text"), 50_000, 0).then(|| with_type_less([("kind", "type".into()), ("tabId", id), ("target", target), ("text", map["text"].clone()), ("submit", map["submit"].clone())]))
        }
        "press" => string_check(map.get("key"), 128, 1).then(|| with_type_less([("kind", "press".into()), ("tabId", id), ("key", map["key"].clone())])),
        "scroll" => (finite_within(map.get("deltaX"), 100_000.0, -100_000.0) && finite_within(map.get("deltaY"), 100_000.0, -100_000.0))
            .then(|| with_type_less([("kind", "scroll".into()), ("tabId", id), ("deltaX", map["deltaX"].clone()), ("deltaY", map["deltaY"].clone())])),
        "wait_for" => {
            if map.contains_key("text") {
                return string_check(map.get("text"), 500, 1).then(|| with_type_less([("kind", "wait_for".into()), ("tabId", id), ("text", map["text"].clone())]));
            }
            finite_within(map.get("ms"), 30_000.0, 0.0).then(|| with_type_less([("kind", "wait_for".into()), ("tabId", id), ("ms", map["ms"].clone())]))
        }
        _ => None,
    }
}

fn client_browser(value: &Value) -> EventResult {
    if !type_is(value, "client-browser-command") {
        return Ok(None);
    }
    let invalid = || fail("Invalid client browser value.");
    if !string_check(field(value, "id"), 128, 1) || !string_check(field(value, "agentId"), 128, 1) || !string_check(field(value, "agentName"), 200, 0) {
        return invalid();
    }
    let Some(command) = client_command(field(value, "command")) else { return invalid() };
    Ok(Some(with_type(
        "client-browser-command",
        [("id", field(value, "id").cloned().unwrap_or(Value::Null)), ("agentId", field(value, "agentId").cloned().unwrap_or(Value::Null)), ("agentName", field(value, "agentName").cloned().unwrap_or(Value::Null)), ("command", command)],
    )))
}

/// `optionalTeamEvent(value, { agentTaskUiBlocks })`.
pub fn optional_team_event(value: &Value, agent_task_ui_blocks: bool) -> EventResult {
    let Some(map) = value.as_object() else { return Ok(None) };
    let _ = map;
    let event = chain(value)?;
    match event {
        Some(event) if agent_task_ui_blocks => Ok(Some(with_agent_task_event_ui_blocks(event, value)?)),
        other => Ok(other),
    }
}

fn chain(value: &Value) -> EventResult {
    // The order of `optionalTeamEvent`: the first codec that answers wins (types are distinct, so only a throw matters).
    let steps: [&dyn Fn(&Value) -> EventResult; 36] = [
        &agent_access,
        &|v| snapshot_event(v, "agent-colors-changed", "/v1/agent-colors", &["agents"]),
        &agent_hidden,
        &notification_levels,
        &|v| identified(v, "agent-session-settings-changed", "agentId", "Invalid session settings event."),
        &|v| snapshot_event(v, "chat-colors-changed", "/v1/chat-colors", &["agents", "members"]),
        &client_browser,
        &http_sign_in,
        &|v| tab_list_event(v, "browser-page-state-changed", "/v1/browser/page-state", "tabs"),
        &|v| tab_list_event(v, "browser-permissions-changed", "/v1/browser/permissions", "requests"),
        &|v| plain(v, "browser-profiles-changed"),
        &|v| tab_list_event(v, "browser-user-control-changed", "/v1/browser/user-control", "tabIds"),
        &agent_tasks,
        &channel_event,
        &host_appearance,
        &host_restart,
        &|v| plain(v, "host-turn-limits-changed"),
        &leftover_reminder,
        &|v| plain(v, "library-folders-changed"),
        &live_voice,
        &machine_alert,
        &|v| identified(v, "message-pins-changed", "agentId", "Invalid message pins event."),
        &|v| plain(v, "codebot-credits-changed"),
        &sidebar_pins,
        &sidebar_placements,
        &sidebar_archive,
        &sidebar_folders,
        &|v| keyed(v, "skills-changed", "agentId", "Invalid skills event."),
        &quiet_turn,
        &|v| keyed(v, "routine-flows-changed", "agentId", "Invalid routine flows event."),
        &|v| plain(v, "usage-credits-changed"),
        &|v| plain(v, "vault-changed"),
        &|v| keyed(v, "workflows-changed", "workflowId", "Invalid workflows event."),
        &|v| plain(v, "workflow-folders-changed"),
        &|v| plain(v, "crm-changed"),
        &group_chat_event,
    ];
    for step in steps {
        if let Some(event) = step(value)? {
            return Ok(Some(event));
        }
    }
    Ok(None)
}

/// `withAgentTaskEventUiBlocks`.
pub fn with_agent_task_event_ui_blocks(event: Value, source: &Value) -> Result<Value, ProtocolError> {
    if !type_is(&event, "agent-task-conversation") || !source.is_object() {
        return Ok(event);
    }
    let Some(snapshot) = field(&event, "snapshot") else { return Ok(event) };
    let source_snapshot = field(source, "snapshot").cloned().unwrap_or(Value::Null);
    let projected = with_conversation_ui_blocks(snapshot, &source_snapshot)?;
    let mut out = event.as_object().cloned().unwrap_or_default();
    out.insert("snapshot".into(), projected);
    Ok(Value::Object(out))
}

/// `optionalTeamEventToCurrent`.
pub fn optional_team_event_to_current(event: &Value) -> Value {
    if type_is(event, "sidebar-folders-changed") {
        return with_type("sidebar-layout-changed", [("layout", field(event, "layout").cloned().unwrap_or(Value::Null))]);
    }
    if type_is(event, "quiet-turn-completed") {
        let mut out = event.as_object().cloned().unwrap_or_default();
        out.insert("type".into(), "turn-completed".into());
        out.insert("quiet".into(), true.into());
        return Value::Object(out);
    }
    event.clone()
}
