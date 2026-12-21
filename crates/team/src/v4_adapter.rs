//! Port of the HTTP functions of `v4-adapter.ts` .. `v8-adapter.ts` (one generic adapter, the versions differ in a few
//! lines) with their leaf codecs: `remote-desktop-setup-v1.ts`, `browser-navigation-v1.ts`, `browser-view-v1.ts`
//! (HTTP part), `queue-edit-v1.ts`, `analytics-v1.ts`, `host-analytics-v1.ts`, `profile-v4.ts`, `profile-v8.ts`,
//! `current-adapter-routes.ts`, `vN.ts` (duplicate agent), `message-client-id-v1.ts`.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::conversation::{with_conversation_plans, with_conversation_senders, with_exchange_expects_reply};
use crate::ipc::*;
use crate::js::{is_safe_integer, stringify, utf16_len};
use crate::jsdate;
use crate::marks::*;
use crate::routes::*;
use crate::tz::is_valid_time_zone;
use crate::v1_adapter::{to_current_agent_keys, to_current_agent_keys_object_for_path, to_wire_agent_keys};
use crate::v1_adapter::{decode_request_current, decode_response_current, encode_request_with, encode_response_with};
use crate::v1_http::{self, decode_response_with, model_pattern, names_match, pathname, Profile};

const SECRET_PATH: &str = "/v1/browser-secrets/respond";

// ---- route shapes (pathname of `new URL(path, "http://codebot.invalid")`) ------------------------------------------

fn matches(cell: &'static OnceLock<Regex>, pattern: &str, text: &str) -> bool {
    cell.get_or_init(|| Regex::new(pattern).expect("static pattern")).is_match(text)
}

fn is_remote_desktop_setup_route(method: &str, path: &str) -> bool {
    method == "POST" && matches!(pathname(path).as_str(), "/v1/remote-screen/setup" | "/v1/remote-screen/test")
}
pub(crate) fn is_browser_display_route(method: &str, path: &str) -> bool {
    method == "GET" && pathname(path) == "/v1/browser/display"
}
fn is_browser_load_route(method: &str, path: &str) -> bool {
    method == "POST" && pathname(path) == "/v1/browser/load"
}
fn is_browser_view_sessions_route(method: &str, path: &str) -> bool {
    method == "POST" && pathname(path) == "/v1/browser/view/sessions"
}
pub(crate) fn is_browser_view_session_route(method: &str, path: &str) -> bool {
    static P: OnceLock<Regex> = OnceLock::new();
    method == "DELETE" && matches(&P, r"^/v1/browser/view/sessions/[^/]+$", &pathname(path))
}
pub(crate) fn is_queue_edit_route(method: &str, path: &str) -> bool {
    static P: OnceLock<Regex> = OnceLock::new();
    method == "POST" && matches(&P, r"^/v1/agents/[^/]+/queue/edit$", &pathname(path))
}
pub(crate) fn scoped_usage_route(method: &str, path: &str) -> bool {
    static P: OnceLock<Regex> = OnceLock::new();
    method == "GET" && matches(&P, r"^/v1/agents/[^/]+/usage$", &pathname(path))
}
fn duplicate_route(method: &str, path: &str) -> bool {
    static P: OnceLock<Regex> = OnceLock::new();
    method == "POST" && matches(&P, r"^/v1/agents/[^/]+/duplicate$", &pathname(path))
}
fn read_path(path: &str) -> String {
    let name = pathname(path);
    name.strip_suffix("/unread").map_or(name.clone(), |head| format!("{head}/read"))
}
fn agent_path(path: &str) -> String {
    let name = pathname(path);
    name.strip_suffix("/duplicate").map_or(name.clone(), str::to_string)
}

fn invalid<T>(message: &str) -> Res<T> {
    err(message)
}

fn obj(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("the adapter wrote JSON")
}

fn empty() -> Value {
    Value::Object(Obj::new())
}

fn spread(base: &Value, extra: &Value) -> Value {
    let mut out = base.as_object().cloned().unwrap_or_default();
    for (key, value) in extra.as_object().into_iter().flatten() {
        out.insert(key.clone(), value.clone());
    }
    Value::Object(out)
}

// ---- remote-desktop-setup-v1.ts --------------------------------------------------------------------------------------

fn decode_remote_desktop_request(path: &str, value: &Value) -> Res {
    let Some(map) = value.as_object() else { return invalid("Invalid remote desktop setup request.") };
    if pathname(path).ends_with("/setup") {
        if !map.is_empty() {
            return invalid("Invalid remote desktop setup request.");
        }
        return Ok(empty());
    }
    let session_ok = string(map.get("sessionId")).is_some_and(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'));
    if map.len() != 2 || !session_ok || !one_of(&["start", "status", "stop"], map.get("action")) {
        return invalid("Invalid remote desktop test request.");
    }
    Ok(obj(vec![("sessionId", map["sessionId"].clone()), ("action", map["action"].clone())]))
}

fn check_state(value: Option<&Value>) -> bool {
    one_of(&["not-checked", "checking", "allowed", "blocked", "unavailable", "failed"], value)
}

fn decode_remote_desktop_response(path: &str, value: &Value) -> Res {
    let map = value.as_object();
    if pathname(path).ends_with("/setup") {
        let get = |key: &str| map.and_then(|m| m.get(key));
        let ok = map.is_some()
            && one_of(&["darwin", "win32", "linux"], get("platform"))
            && bounded(get("hostName"), 255)
            && bounded(get("username"), 255)
            && (matches!(get("checkedAt"), Some(Value::Null))
                || (bounded(get("checkedAt"), 40) && string(get("checkedAt")).is_some_and(|s| jsdate::parse(s).is_some_and(f64::is_finite))))
            && ["screenRecording", "accessibility", "service", "displays", "guiSession"].iter().all(|k| check_state(get(k)))
            && flag(get("restartRequired"))
            && num(get("activeSessions")).is_some_and(|n| is_safe_integer(n) && n >= 0.0)
            && (matches!(get("message"), Some(Value::Null)) || bounded(get("message"), 1000));
        if !ok {
            return invalid("Invalid remote desktop setup response.");
        }
        let map = map.expect("checked");
        let keys = ["platform", "hostName", "username", "checkedAt", "screenRecording", "accessibility", "service", "displays", "guiSession", "restartRequired", "activeSessions", "message"];
        return Ok(obj(keys.iter().map(|k| (*k, map[*k].clone())).collect()));
    }
    let get = |key: &str| map.and_then(|m| m.get(key));
    let ok = map.is_some()
        && flag(get("active"))
        && flag(get("mouse"))
        && flag(get("keyboard"))
        && string(get("code")).is_some_and(|s| s.is_empty() || (s.len() == 4 && s.bytes().all(|c| c.is_ascii_digit())));
    if !ok {
        return invalid("Invalid remote desktop test response.");
    }
    let map = map.expect("checked");
    Ok(obj(["active", "mouse", "keyboard", "code"].iter().map(|k| (*k, map[*k].clone())).collect()))
}

// ---- browser-navigation-v1.ts / browser-view-v1.ts -------------------------------------------------------------------

fn decode_browser_load_request(value: &Value) -> Res {
    let map = value.as_object();
    let get = |key: &str| map.and_then(|m| m.get(key));
    if map.is_none() || !ident(get("tabId")) || !bounded(get("url"), 8192) || string(get("url")).is_some_and(str::is_empty) {
        return invalid("Invalid browser load request.");
    }
    Ok(obj(vec![("tabId", get("tabId").cloned().unwrap_or_default()), ("url", get("url").cloned().unwrap_or_default())]))
}

fn decode_browser_view_session_request(value: &Value) -> Res {
    match value.as_object() {
        Some(map) if ident(map.get("tabId")) => Ok(obj(vec![("tabId", map["tabId"].clone())])),
        _ => invalid("Invalid browser view request."),
    }
}

/// `browserViewStreamSessionId`.
fn stream_session_id(path: &str) -> Option<String> {
    static P: OnceLock<Regex> = OnceLock::new();
    let name = pathname(path);
    let re = P.get_or_init(|| Regex::new(r"^/v1/browser/view/sessions/([A-Za-z0-9_-]{1,64})/stream$").expect("static pattern"));
    re.captures(&name).map(|c| c[1].to_string())
}

fn decode_browser_view_session_response(value: &Value) -> Res {
    let map = value.as_object();
    let get = |key: &str| map.and_then(|m| m.get(key));
    let ok = map.is_some()
        && ident(get("id"))
        && ident(get("tabId"))
        && bounded(get("streamPath"), 8192)
        && stream_session_id(string(get("streamPath")).unwrap_or("")).as_deref() == string(get("id"));
    if !ok {
        return invalid("Invalid browser view response.");
    }
    let map = map.expect("checked");
    Ok(obj(vec![("id", map["id"].clone()), ("tabId", map["tabId"].clone()), ("streamPath", map["streamPath"].clone())]))
}

fn decode_browser_display_response(profile: &Profile, value: &Value) -> Res {
    let map = value.as_object();
    let tabs = map.and_then(|m| m.get("tabs"));
    if !matches!(tabs, Some(Value::Array(_))) {
        return invalid("Invalid browser display response.");
    }
    let map = map.expect("checked");
    let active = map.get("activeTabId");
    if !matches!(active, Some(Value::Null)) && !ident(active) {
        return invalid("Invalid browser display response.");
    }
    let tabs = decode_response_with(profile, "GET", "/v1/browser/tabs", 200, &map["tabs"])?;
    if !tabs.is_array() {
        return invalid("Invalid browser display response.");
    }
    Ok(obj(vec![("tabs", tabs), ("activeTabId", active.cloned().unwrap_or(Value::Null))]))
}

// ---- queue-edit-v1.ts and the queue marks ----------------------------------------------------------------------------

fn id_list(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Array(items)) if items.iter().all(|i| ident(Some(i))))
}

fn len_of(value: Option<&Value>) -> usize {
    value.and_then(Value::as_array).map_or(0, Vec::len)
}

fn decode_queue_edit_request(value: &Value) -> Res {
    let map = value.as_object();
    let get = |key: &str| map.and_then(|m| m.get(key));
    if map.is_none() || !ident(get("deliveryId")) || !ident(get("editId")) {
        return invalid("Invalid queue edit request.");
    }
    let base = |action: &Value| obj(vec![("action", action.clone()), ("deliveryId", get("deliveryId").cloned().unwrap_or_default()), ("editId", get("editId").cloned().unwrap_or_default())]);
    let action = get("action").cloned().unwrap_or(Value::Null);
    if matches!(string(Some(&action)), Some("begin" | "cancel")) {
        return Ok(base(&action));
    }
    if string(Some(&action)) == Some("retain-attachments") && matches!(get("attachmentDraftIds"), Some(Value::Array(items)) if items.len() <= 10) && id_list(get("attachmentDraftIds")) {
        return Ok(spread(&base(&action), &obj(vec![("attachmentDraftIds", get("attachmentDraftIds").cloned().unwrap_or_default())])));
    }
    if string(Some(&action)) != Some("save")
        || !bounded(get("text"), 100_000)
        || !matches!(get("keepAttachmentIds"), Some(Value::Array(_)))
        || !id_list(get("keepAttachmentIds"))
        || !matches!(get("attachmentDraftIds"), Some(Value::Array(_)))
        || !id_list(get("attachmentDraftIds"))
        || len_of(get("keepAttachmentIds")) + len_of(get("attachmentDraftIds")) > 10
    {
        return invalid("Invalid queue edit request.");
    }
    Ok(obj(vec![
        ("action", action),
        ("deliveryId", get("deliveryId").cloned().unwrap_or_default()),
        ("editId", get("editId").cloned().unwrap_or_default()),
        ("text", get("text").cloned().unwrap_or_default()),
        ("keepAttachmentIds", get("keepAttachmentIds").cloned().unwrap_or_default()),
        ("attachmentDraftIds", get("attachmentDraftIds").cloned().unwrap_or_default()),
    ]))
}

/// `withQueueMarks`.
fn with_queue_marks(projected: &Value, source: &Value) -> Res {
    let (Some(projected_map), Some(Value::Array(deliveries))) = (projected.as_object(), projected.get("deliveries")) else { return Ok(projected.clone()) };
    let Some(Value::Array(sources)) = source.as_object().and_then(|m| m.get("deliveries")) else { return Ok(projected.clone()) };
    let mut marks: Vec<(String, Obj)> = Vec::new();
    for delivery in sources {
        let Some(delivery) = delivery.as_object() else { continue };
        let mut present = Obj::new();
        for (key, message) in [("editing", "Invalid queue edit mark."), ("expectsReply", "Invalid queue reply mark.")] {
            let Some(mark) = delivery.get(key) else { continue };
            if !mark.is_boolean() {
                return invalid(message);
            }
            present.insert(key.into(), mark.clone());
        }
        if let Some(id) = delivery.get("id").and_then(Value::as_str)
            && !present.is_empty()
        {
            match marks.iter_mut().find(|(known, _)| known == id) {
                Some(entry) => entry.1 = present,
                None => marks.push((id.to_string(), present)),
            }
        }
    }
    if marks.is_empty() {
        return Ok(projected.clone());
    }
    let mapped: Vec<Value> = deliveries
        .iter()
        .map(|delivery| {
            let (Some(fields), Some(id)) = (delivery.as_object(), delivery.get("id").and_then(Value::as_str)) else { return delivery.clone() };
            match marks.iter().find(|(known, _)| known == id) {
                Some((_, extra)) => {
                    let mut copy = fields.clone();
                    for (key, value) in extra {
                        copy.insert(key.clone(), value.clone());
                    }
                    Value::Object(copy)
                }
                None => delivery.clone(),
            }
        })
        .collect();
    let mut result = projected_map.clone();
    result.insert("deliveries".into(), Value::Array(mapped));
    Ok(Value::Object(result))
}

// ---- analytics-v1.ts / host-analytics-v1.ts --------------------------------------------------------------------------

fn analytics_record(value: Option<&Value>) -> Res<&Obj> {
    match value.and_then(Value::as_object) {
        Some(map) => Ok(map),
        None => invalid("Invalid analytics response."),
    }
}

fn analytics_text(value: Option<&Value>) -> Res {
    if bounded(value, 256) { Ok(value.cloned().unwrap_or_default()) } else { invalid("Invalid analytics text.") }
}

fn analytics_number(value: Option<&Value>) -> Res {
    match num(value) {
        Some(n) if n.is_finite() && n >= 0.0 => Ok(value.cloned().unwrap_or_default()),
        _ => invalid("Invalid analytics number."),
    }
}

fn analytics_totals(value: Option<&Value>) -> Res<Obj> {
    let input = analytics_record(value)?;
    let mut out = Obj::new();
    for key in ["uncachedInput", "cachedInput", "cacheCreation", "output", "estimatedCostUsd"] {
        out.insert(key.into(), if matches!(input.get(key), Some(Value::Null)) { Value::Null } else { analytics_number(input.get(key))? });
    }
    for key in ["processedTokens", "sessions", "userMessages", "assistantMessages", "turns", "missingUsageTurns", "unpricedRecords", "incompleteRecords"] {
        out.insert(key.into(), analytics_number(input.get(key))?);
    }
    Ok(out)
}

fn with_fields(mut base: Obj, extra: Vec<(&str, Value)>) -> Value {
    for (key, value) in extra {
        base.insert(key.into(), value);
    }
    Value::Object(base)
}

fn share_of(row: &Obj) -> Res {
    let share = analytics_number(row.get("share"))?;
    if share.as_f64().is_some_and(|n| n > 1.0) {
        return invalid("Invalid analytics share.");
    }
    Ok(share)
}

fn analytics_rows(value: Option<&Value>, each: impl Fn(&Obj) -> Res) -> Res<Vec<Value>> {
    let mut out = Vec::new();
    for row in value.and_then(Value::as_array).into_iter().flatten() {
        out.push(each(analytics_record(Some(row))?)?);
    }
    Ok(out)
}

/// `decodeAnalyticsV1Response`.
fn decode_analytics_v1_response(value: &Value) -> Res {
    let input = analytics_record(Some(value))?;
    if !matches!(input.get("daily"), Some(Value::Array(_))) || !matches!(input.get("models"), Some(Value::Array(_))) {
        return invalid("Invalid analytics rows.");
    }
    let mut out = Obj::new();
    for key in ["agentId", "startDate", "endDate", "timeZone", "collectionStartedAt"] {
        out.insert(key.into(), analytics_text(input.get(key))?);
    }
    out.insert("updatedAt".into(), if matches!(input.get("updatedAt"), Some(Value::Null)) { Value::Null } else { analytics_text(input.get("updatedAt"))? });
    out.insert("totals".into(), Value::Object(analytics_totals(input.get("totals"))?));
    out.insert(
        "daily".into(),
        Value::Array(analytics_rows(input.get("daily"), |day| Ok(with_fields(analytics_totals(Some(&Value::Object(day.clone())))?, vec![("date", analytics_text(day.get("date"))?)])))?),
    );
    out.insert(
        "models".into(),
        Value::Array(analytics_rows(input.get("models"), |model| {
            let share = share_of(model)?;
            let totals = analytics_totals(Some(&Value::Object(model.clone())))?;
            Ok(with_fields(totals, vec![("provider", analytics_text(model.get("provider"))?), ("model", analytics_text(model.get("model"))?), ("share", share)]))
        })?),
    );
    Ok(Value::Object(out))
}

/// `decodeHostAnalyticsV1Response`.
fn decode_host_analytics_v1_response(value: &Value) -> Res {
    let input = analytics_record(Some(value))?;
    if !["daily", "models", "agents", "providerDaily"].iter().all(|k| matches!(input.get(*k), Some(Value::Array(_)))) {
        return invalid("Invalid analytics rows.");
    }
    let mut out = Obj::new();
    if input.get("agentId").is_some() {
        out.insert("agentId".into(), analytics_text(input.get("agentId"))?);
    }
    for key in ["startDate", "endDate", "timeZone", "collectionStartedAt"] {
        out.insert(key.into(), analytics_text(input.get(key))?);
    }
    out.insert("updatedAt".into(), if matches!(input.get("updatedAt"), Some(Value::Null)) { Value::Null } else { analytics_text(input.get("updatedAt"))? });
    out.insert("totals".into(), Value::Object(analytics_totals(input.get("totals"))?));
    out.insert(
        "daily".into(),
        Value::Array(analytics_rows(input.get("daily"), |day| Ok(with_fields(analytics_totals(Some(&Value::Object(day.clone())))?, vec![("date", analytics_text(day.get("date"))?)])))?),
    );
    out.insert(
        "models".into(),
        Value::Array(analytics_rows(input.get("models"), |model| {
            let share = share_of(model)?;
            let totals = analytics_totals(Some(&Value::Object(model.clone())))?;
            Ok(with_fields(totals, vec![("provider", analytics_text(model.get("provider"))?), ("model", analytics_text(model.get("model"))?), ("share", share)]))
        })?),
    );
    out.insert(
        "agents".into(),
        Value::Array(analytics_rows(input.get("agents"), |agent| {
            let share = share_of(agent)?;
            let totals = analytics_totals(Some(&Value::Object(agent.clone())))?;
            Ok(with_fields(totals, vec![("agentId", analytics_text(agent.get("agentId"))?), ("share", share)]))
        })?),
    );
    out.insert(
        "providerDaily".into(),
        Value::Array(analytics_rows(input.get("providerDaily"), |cell| {
            let cost = if matches!(cell.get("estimatedCostUsd"), Some(Value::Null)) { Value::Null } else { analytics_number(cell.get("estimatedCostUsd"))? };
            Ok(obj(vec![
                ("date", analytics_text(cell.get("date"))?),
                ("provider", analytics_text(cell.get("provider"))?),
                ("processedTokens", analytics_number(cell.get("processedTokens"))?),
                ("estimatedCostUsd", cost),
            ]))
        })?),
    );
    Ok(Value::Object(out))
}

// ---- current-adapter-routes.ts ---------------------------------------------------------------------------------------

fn decode_unread_request(value: &Value) -> Res {
    match value.as_object() {
        Some(map) if map.is_empty() => Ok(empty()),
        _ => invalid("Invalid conversation-unread request."),
    }
}

pub(crate) fn decode_scoped_usage_request(value: &Value) -> Res {
    match value.as_object() {
        Some(map) if map.is_empty() => Ok(empty()),
        _ => invalid("Invalid model-scoped usage request."),
    }
}

fn is_profile_generation(path: &str) -> bool {
    pathname(path).ends_with("/generate")
}

// ---- profile-v4.ts / profile-v8.ts -----------------------------------------------------------------------------------

fn profile_bounded(value: Option<&Value>, limit: usize) -> bool {
    bounded(value, limit)
}

fn profile_draft(label: &str, value: Option<&Value>, complete: bool) -> Res {
    let map = value.and_then(Value::as_object);
    let get = |key: &str| map.and_then(|m| m.get(key));
    let ok = map.is_some()
        && profile_bounded(get("name"), 80)
        && profile_bounded(get("title"), 120)
        && profile_bounded(get("description"), 2_000)
        && !(complete && (!string(get("name")).is_some_and(has_text) || !string(get("description")).is_some_and(has_text)))
        && is_avatar_seed(get("avatarSeed"))
        && (matches!(get("avatarHue"), Some(Value::Null)) || is_avatar_hue(get("avatarHue")))
        && (matches!(get("sectionId"), Some(Value::Null)) || ident(get("sectionId")));
    if !ok {
        return invalid(&format!("Invalid profile {label} draft."));
    }
    Ok(obj(["name", "title", "description", "avatarSeed", "avatarHue", "sectionId"].iter().map(|k| (*k, get(k).cloned().unwrap_or_default())).collect()))
}

fn profile_request(label: &str, generate: bool, value: &Value) -> Res {
    let map = value.as_object();
    let get = |key: &str| map.and_then(|m| m.get(key));
    if map.is_none() || (get("agentId").is_some() && !ident(get("agentId"))) {
        return invalid(&format!("Invalid profile {label} request."));
    }
    let mut agent = Obj::new();
    if let Some(id) = get("agentId") {
        agent.insert("agentId".into(), id.clone());
    }
    if generate {
        if !bounded(get("prompt"), 100_000) || !string(get("prompt")).is_some_and(has_text) {
            return invalid(&format!("Invalid profile {label} prompt."));
        }
        let mut out = Obj::new();
        out.insert("prompt".into(), get("prompt").cloned().unwrap_or_default());
        out.extend(agent);
        if get("draft").is_some() {
            out.insert("draft".into(), profile_draft(label, get("draft"), false)?);
        }
        return Ok(Value::Object(out));
    }
    let uuid = string(get("operationId")).is_some_and(is_uuid_v4);
    if !uuid
        || (get("initialMessage").is_some() && !bounded(get("initialMessage"), 100_000))
        || (get("agentId").is_none() && !string(get("initialMessage")).is_some_and(has_text))
    {
        return invalid(&format!("Invalid profile {label} save."));
    }
    let mut out = Obj::new();
    out.insert("operationId".into(), get("operationId").cloned().unwrap_or_default());
    out.extend(agent);
    out.insert("draft".into(), profile_draft(label, get("draft"), true)?);
    if let Some(message) = get("initialMessage") {
        out.insert("initialMessage".into(), message.clone());
    }
    Ok(Value::Object(out))
}

fn profile_response(profile: &Profile, label: &str, response_label: &str, generate: bool, value: &Value) -> Res {
    if generate {
        return profile_draft(label, Some(value), true);
    }
    let Some(map) = value.as_object() else { return invalid(&format!("Invalid profile {response_label} response.")) };
    let null = Value::Null;
    Ok(obj(vec![
        ("agent", decode_response_with(profile, "PATCH", "/v1/agents/profile-saved", 200, map.get("agent").unwrap_or(&null))?),
        ("layout", decode_response_with(profile, "GET", "/v1/sidebar-layout", 200, map.get("layout").unwrap_or(&null))?),
    ]))
}

/// `profileRequest` of `current-adapter-routes.ts`.
fn current_profile_request(path: &str, value: &Value) -> Res {
    if is_profile_generation(path) { parse_generate_agent_profile(value) } else { parse_save_agent_profile(value) }
}

/// `profileResponse`.
fn current_profile_response(path: &str, value: &Value) -> Res {
    if is_profile_generation(path) { decode_agent_profile_draft(value) } else { decode_save_agent_profile_result(value) }
}

fn profile_agent(parsed: &Value) -> Res {
    match parsed.get("agent") {
        Some(agent) => Ok(agent.clone()),
        None => invalid("Invalid agent profile."),
    }
}

// ---- messages and agent creation -------------------------------------------------------------------------------------

fn message_timezone(source: &Value) -> Res {
    let Some(timezone) = source.as_object().and_then(|m| m.get("timezone")) else { return Ok(empty()) };
    let Some(text) = timezone.as_str().filter(|t| utf16_len(t) <= 128) else { return invalid("Invalid message timezone.") };
    if !is_valid_time_zone(text) {
        return Ok(empty());
    }
    Ok(obj(vec![("timezone", timezone.clone())]))
}

fn decode_message_client_id(source: &Value) -> Res {
    let Some(id) = source.as_object().and_then(|m| m.get("clientMessageId")) else { return Ok(empty()) };
    if !ident(Some(id)) {
        return invalid("Invalid client message id.");
    }
    Ok(obj(vec![("clientMessageId", id.clone())]))
}

/// The sender's busy message choice (`"queue"` or `"steer"`). An older host drops it and uses its own setting.
fn decode_message_busy_mode(source: &Value) -> Res {
    let Some(mode) = source.as_object().and_then(|m| m.get("busyMessageMode")) else { return Ok(empty()) };
    if !matches!(mode.as_str(), Some("queue" | "steer")) {
        return invalid("Invalid busy message mode.");
    }
    Ok(obj(vec![("busyMessageMode", mode.clone())]))
}

fn decode_agent_create_model(profile: &Profile, value: &Value) -> Res {
    let Some(map) = value.as_object() else { return invalid("Invalid agent creation request.") };
    let mut out = Obj::new();
    if let Some(provider) = map.get("provider") {
        if !names_match(profile.providers, Some(provider)) {
            return invalid("Invalid agent provider.");
        }
        out.insert("provider".into(), provider.clone());
    }
    if let Some(model) = map.get("model") {
        if !string(Some(model)).is_some_and(|m| model_pattern(profile, m)) {
            return invalid("Invalid agent model.");
        }
        out.insert("model".into(), model.clone());
    }
    if let Some(effort) = map.get("reasoningEffort") {
        if !one_of(profile.efforts, Some(effort)) {
            return invalid("Invalid reasoning effort.");
        }
        out.insert("reasoningEffort".into(), effort.clone());
    }
    Ok(Value::Object(out))
}

// ---- the adapters ----------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
pub struct RequestOptions {
    pub preserve_semantic_tags: bool,
    pub agent_create_model: bool,
}

/// The options of the response encoders. Everything after `preserve_semantic_tags` is v7 or v8 (`false`: the peer did
/// not announce the capability).
#[derive(Clone, Copy, Default)]
pub struct ResponseOptions {
    pub preserve_semantic_tags: bool,
    pub history_extent: bool,
    pub ui_blocks: bool,
    pub subagents: bool,
    pub prompt_multi_select: bool,
    pub video_generation: bool,
    pub usage_tertiary: bool,
    pub usage_groups: bool,
    pub usage_read_failed: bool,
    pub agent_pending_runtime: bool,
    pub memory_changes: bool,
    pub queue_hold: bool,
    pub queue_hold_sign_in: bool,
}

/// One protocol version (4 to 8): the frozen provider-aware codec and the features it announces.
#[derive(Clone, Copy)]
pub struct Adapter {
    pub version: u8,
    pub profile: &'static Profile,
}

/// The frozen v1 codec behind the v3 adapter (`v3-adapter.ts`: v4 minus browser, remote desktop, secrets, marks).
pub const V3: Adapter = Adapter { version: 3, profile: &v1_http::V1 };
pub const V4: Adapter = Adapter { version: 4, profile: &v1_http::V4_BASE };
pub const V5: Adapter = Adapter { version: 5, profile: &v1_http::V5_BASE };
pub const V6: Adapter = Adapter { version: 6, profile: &v1_http::V6_BASE };
pub const V7: Adapter = Adapter { version: 7, profile: &v1_http::V7_BASE };
pub const V8: Adapter = Adapter { version: 8, profile: &v1_http::V8_BASE };

impl Adapter {
    /// The version text of the draft/request messages (`profile-v1.ts` for v3, else `profile-v4.ts`).
    fn label(&self) -> &'static str {
        if self.version == 3 { "v1" } else { "v4" }
    }

    fn response_label(&self) -> String {
        if self.version == 3 { "v1".into() } else { format!("v{}", self.version) }
    }

    /// `decodeTeamProtocolVNHttpRequest` (`vN.ts`): only the duplicate-agent route is not a base route.
    fn duplicate_request(&self, value: &Value) -> Res {
        let ok = value.as_object().is_some_and(|m| m.len() == 1 && string(m.get("operationId")).is_some_and(is_uuid_v4));
        if !ok {
            return invalid(&format!("Invalid Team protocol v{} duplicate-agent request.", self.version));
        }
        Ok(obj(vec![("operationId", value["operationId"].clone())]))
    }

    /// `decodeTeamProtocolVNHttpResponse` for the duplicate-agent route.
    fn duplicate_response(&self, path: &str, status: u16, value: &Value) -> Res {
        if status != 201 {
            return decode_response_with(self.profile, "PATCH", &agent_path(path), status, value);
        }
        let fail = || invalid(&format!("Invalid Team protocol v{} duplicate-agent response.", self.version));
        let Some(map) = value.as_object().filter(|m| m.contains_key("bot") && m.contains_key("layout")) else { return fail() };
        let bots = decode_response_with(self.profile, "GET", "/v1/agents", 200, &Value::Array(vec![map["bot"].clone()]))?;
        let layout = decode_response_with(self.profile, "GET", "/v1/sidebar-layout", 200, &map["layout"])?;
        match bots.as_array() {
            Some(list) if list.len() == 1 && list[0].is_object() && layout.is_object() => Ok(obj(vec![("bot", list[0].clone()), ("layout", layout)])),
            _ => fail(),
        }
    }

    fn base_encode_request(&self, method: &str, path: &str, value: &Value, preserve: bool) -> Res<String> {
        encode_request_with(self.profile, method, path, value, preserve)
    }

    fn base_encode_response(&self, method: &str, path: &str, status: u16, value: &Value, preserve: bool) -> Res<String> {
        encode_response_with(self.profile, method, path, status, value, preserve)
    }

    /// The request fields the version adds on top of the base codec for the agent routes.
    fn extras(&self, method: &str, path: &str, value: &Value, options: &RequestOptions) -> Res<Option<Value>> {
        if self.version < 4 {
            return Ok(None);
        }
        if is_agent_create_route(method, path) && options.agent_create_model {
            return Ok(Some(decode_agent_create_model(self.profile, value)?));
        }
        if self.version >= 5 && is_agent_message_route(method, path) {
            let timezone = message_timezone(value)?;
            let fields = spread(&timezone, &decode_message_client_id(value)?);
            return Ok(Some(spread(&fields, &decode_message_busy_mode(value)?)));
        }
        Ok(None)
    }

    fn encode_profile_request(&self, path: &str, value: &Value) -> Res {
        profile_request(self.label(), is_profile_generation(path), &current_profile_request(path, value)?)
    }

    fn decode_profile_request(&self, path: &str, value: &Value) -> Res {
        current_profile_request(path, &profile_request(self.label(), is_profile_generation(path), value)?)
    }

    fn encode_profile_response(&self, path: &str, value: &Value) -> Res {
        let generate = is_profile_generation(path);
        let parsed = current_profile_response(path, value)?;
        if generate {
            return profile_response(self.profile, self.label(), &self.response_label(), true, &parsed);
        }
        let agent = to_wire_agent_keys(&profile_agent(&parsed)?);
        profile_response(self.profile, self.label(), &self.response_label(), false, &obj(vec![("agent", agent), ("layout", parsed.get("layout").cloned().unwrap_or_default())]))
    }

    fn decode_profile_response(&self, path: &str, value: &Value) -> Res {
        let generate = is_profile_generation(path);
        let parsed = profile_response(self.profile, self.label(), &self.response_label(), generate, value)?;
        if generate {
            return current_profile_response(path, &parsed);
        }
        let agent = to_current_agent_keys(&profile_agent(&parsed)?);
        current_profile_response(path, &obj(vec![("agent", agent), ("layout", parsed.get("layout").cloned().unwrap_or_default())]))
    }

    /// `encodeTeamProtocolVNCurrentHttpRequest`.
    pub fn encode_request(&self, method: &str, path: &str, value: &Value, options: &RequestOptions) -> Res<String> {
        if self.version >= 4 && is_remote_desktop_setup_route(method, path) {
            return Ok(stringify(&decode_remote_desktop_request(path, value)?));
        }
        if self.version >= 4 && method == "POST" && path == SECRET_PATH {
            return Ok(stringify(&parse_browser_secret_response(value)?));
        }
        if self.version >= 4 && is_browser_load_route(method, path) {
            return Ok(stringify(&decode_browser_load_request(value)?));
        }
        if self.version >= 4 && is_browser_view_sessions_route(method, path) {
            return Ok(stringify(&decode_browser_view_session_request(value)?));
        }
        if is_queue_edit_route(method, path) {
            return Ok(stringify(&decode_queue_edit_request(value)?));
        }
        if is_agent_analytics_route(method, path) || is_host_analytics_route(method, path) {
            return Ok(stringify(&decode_scoped_usage_request(value)?));
        }
        if is_agent_profile_route(method, path) {
            return Ok(stringify(&self.encode_profile_request(path, value)?));
        }
        if is_conversation_unread_route(method, path) {
            return Ok(stringify(&decode_unread_request(value)?));
        }
        if scoped_usage_route(method, path) {
            return Ok(stringify(&decode_scoped_usage_request(value)?));
        }
        if !duplicate_route(method, path) {
            let text = self.base_encode_request(method, path, value, options.preserve_semantic_tags)?;
            return match self.extras(method, path, value, options)? {
                Some(extra) => Ok(stringify(&spread(&parse(&text), &extra))),
                None => Ok(text),
            };
        }
        Ok(stringify(&self.duplicate_request(&to_wire_agent_keys(value))?))
    }

    /// `decodeTeamProtocolVNCurrentHttpRequest`.
    pub fn decode_request(&self, method: &str, path: &str, value: &Value, options: &RequestOptions) -> Res {
        if self.version >= 4 && is_remote_desktop_setup_route(method, path) {
            return decode_remote_desktop_request(path, value);
        }
        if self.version >= 4 && method == "POST" && path == SECRET_PATH {
            return parse_browser_secret_response(value);
        }
        if self.version >= 4 && is_browser_load_route(method, path) {
            return decode_browser_load_request(value);
        }
        if self.version >= 4 && is_browser_view_sessions_route(method, path) {
            return decode_browser_view_session_request(value);
        }
        if is_queue_edit_route(method, path) {
            return decode_queue_edit_request(value);
        }
        if is_agent_analytics_route(method, path) || is_host_analytics_route(method, path) {
            return decode_scoped_usage_request(value);
        }
        if is_agent_profile_route(method, path) {
            return self.decode_profile_request(path, value);
        }
        if is_conversation_unread_route(method, path) {
            return decode_unread_request(value);
        }
        if scoped_usage_route(method, path) {
            return decode_scoped_usage_request(value);
        }
        if !duplicate_route(method, path) {
            let decoded = if options.preserve_semantic_tags {
                decode_request_current(self.profile, method, path, value)?
            } else {
                let encoded = parse(&self.base_encode_request(method, path, value, false)?);
                decode_request_current(self.profile, method, path, &encoded)?
            };
            return match self.extras(method, path, value, options)? {
                Some(extra) => Ok(spread(&decoded, &extra)),
                None => Ok(decoded),
            };
        }
        let duplicate = self.duplicate_request(value)?;
        Ok(Value::Object(to_current_agent_keys_object_for_path(path, duplicate.as_object().expect("an object"))))
    }

    /// Everything of `encodeTeamProtocolVNCurrentHttpResponse` (v4 to v6; v7 and later wrap it).
    fn encode_frozen_response(&self, method: &str, path: &str, status: u16, value: &Value, preserve: bool) -> Res<String> {
        let ok = status < 400;
        if self.version >= 4 && is_remote_desktop_setup_route(method, path) && ok {
            return Ok(stringify(&decode_remote_desktop_response(path, value)?));
        }
        if is_host_analytics_route(method, path) && ok {
            return Ok(stringify(&decode_host_analytics_v1_response(&decode_host_analytics(value)?)?));
        }
        if is_agent_analytics_route(method, path) && ok {
            return Ok(stringify(&decode_analytics_v1_response(&decode_agent_analytics(value)?)?));
        }
        if is_agent_profile_route(method, path) && ok {
            return Ok(stringify(&self.encode_profile_response(path, value)?));
        }
        if self.version >= 4 && is_browser_load_route(method, path) && ok {
            return Ok("{}".into());
        }
        if self.version >= 4 && path == SECRET_PATH && status == 204 {
            return Ok("{}".into());
        }
        if self.version >= 4 && is_browser_view_session_route(method, path) && ok {
            return Ok("{}".into());
        }
        if self.version >= 4 && is_browser_view_sessions_route(method, path) && ok {
            return Ok(stringify(&decode_browser_view_session_response(value)?));
        }
        if self.version >= 4 && is_browser_display_route(method, path) && ok {
            return Ok(stringify(&decode_browser_display_response(self.profile, &to_wire_agent_keys(value))?));
        }
        if is_queue_edit_route(method, path) && status == 204 {
            return Ok("{}".into());
        }
        if is_queue_edit_route(method, path) {
            let text = self.base_encode_response("GET", "/v1/agents/queue/queue", status, value, preserve)?;
            return Ok(stringify(&self.queue_extras(&parse(&text), value, false)?));
        }
        if self.version >= 4 && is_queue_snapshot_route(method, path) && ok {
            let text = self.base_encode_response(method, path, status, value, preserve)?;
            return Ok(stringify(&self.queue_extras(&parse(&text), value, false)?));
        }
        if self.version >= 4 && is_conversation_route(method, path) && ok {
            let projected = parse(&self.base_encode_response(method, path, status, value, preserve)?);
            return Ok(stringify(&self.conversation_marks(&projected, value)?));
        }
        if is_conversation_unread_route(method, path) {
            return self.base_encode_response(method, &read_path(path), status, value, preserve);
        }
        if scoped_usage_route(method, path) || is_agent_analytics_route(method, path) || is_host_analytics_route(method, path) {
            return self.base_encode_response(method, "/v1/agents/usage", status, value, preserve);
        }
        if !duplicate_route(method, path) {
            return self.base_encode_response(method, path, status, value, preserve);
        }
        Ok(stringify(&self.duplicate_response(path, status, &to_wire_agent_keys(value))?))
    }

    /// The marks put back on a queue snapshot (`withQueueMarks`; decoding also `withQueueHold` from v8 on).
    fn queue_extras(&self, projected: &Value, source: &Value, decoding: bool) -> Res {
        if self.version < 4 {
            return Ok(projected.clone());
        }
        let marked = with_queue_marks(projected, source)?;
        if decoding && self.version >= 8 { with_queue_hold(&marked, source, false, true) } else { Ok(marked) }
    }

    /// The marks put back on a conversation snapshot.
    fn conversation_marks(&self, projected: &Value, source: &Value) -> Res {
        if self.version < 4 {
            return Ok(projected.clone());
        }
        let marked = with_conversation_plans(&with_exchange_expects_reply(projected, source)?, source)?;
        if self.version >= 5 { with_conversation_senders(&marked, source) } else { Ok(marked) }
    }

    /// `encodeTeamProtocolVNCurrentHttpResponse`.
    pub fn encode_response(&self, method: &str, path: &str, status: u16, value: &Value, options: &ResponseOptions) -> Res<String> {
        let encoded = self.encode_frozen_response(method, path, status, value, options.preserve_semantic_tags)?;
        if self.version < 7 || status >= 400 {
            return Ok(encoded);
        }
        let v8 = self.version >= 8;
        if v8 && options.queue_hold && (is_queue_snapshot_route(method, path) || is_queue_edit_route(method, path)) {
            return Ok(stringify(&with_queue_hold(&parse(&encoded), value, true, options.queue_hold_sign_in)?));
        }
        let usage = v8 && is_usage_route(method, path);
        let conversation = is_conversation_route(method, path);
        let with_usage = usage && options.usage_tertiary;
        let with_groups = usage && options.usage_groups;
        let with_read_failed = usage && options.usage_read_failed;
        let with_extent = options.history_extent && is_history_extent_route(method, path);
        let with_blocks = options.ui_blocks && conversation;
        let with_subagents = options.subagents && conversation;
        let with_multi_select = options.prompt_multi_select && conversation;
        let with_video = options.video_generation && conversation;
        let with_pending = v8 && options.agent_pending_runtime && is_agent_list_route(method, path);
        let with_memory = v8 && options.memory_changes && conversation;
        if ![with_usage, with_groups, with_read_failed, with_extent, with_blocks, with_subagents, with_multi_select, with_video, with_pending, with_memory].contains(&true) {
            return Ok(encoded);
        }
        let mut output = parse(&encoded);
        if with_usage {
            output = with_usage_tertiary(&output, value, true)?;
        }
        if with_groups {
            output = with_usage_groups(&output, value, true)?;
        }
        if with_read_failed {
            output = with_usage_read_failed(&output, value, true)?;
        }
        if with_extent {
            output = with_page_history_extent(&output, value)?;
        }
        if with_blocks {
            output = with_conversation_ui_blocks(&output, value)?;
        }
        if with_subagents {
            output = with_conversation_subagents(&output, value)?;
        }
        if with_multi_select {
            output = with_conversation_prompt_multi_select(&output, value)?;
        }
        if with_video {
            output = with_conversation_video_generation(&output, value)?;
        }
        if with_pending {
            output = with_agent_pending_runtimes(&output, value, true)?;
        }
        if with_memory {
            output = with_conversation_memory_changes(&output, value)?;
        }
        Ok(stringify(&output))
    }

    fn decode_frozen_response(&self, method: &str, path: &str, status: u16, value: &Value) -> Res {
        let ok = status < 400;
        if self.version >= 4 && is_remote_desktop_setup_route(method, path) && ok {
            return decode_remote_desktop_response(path, value);
        }
        if is_host_analytics_route(method, path) && ok {
            return decode_host_analytics(&decode_host_analytics_v1_response(value)?);
        }
        if is_agent_analytics_route(method, path) && ok {
            return decode_agent_analytics(&decode_analytics_v1_response(value)?);
        }
        if is_agent_profile_route(method, path) && ok {
            return self.decode_profile_response(path, value);
        }
        if self.version >= 4 && is_browser_load_route(method, path) && ok {
            return Ok(empty());
        }
        if self.version >= 4 && path == SECRET_PATH && status == 204 {
            return Ok(empty());
        }
        if self.version >= 4 && is_browser_view_session_route(method, path) && ok {
            return Ok(empty());
        }
        if self.version >= 4 && is_browser_view_sessions_route(method, path) && ok {
            return decode_browser_view_session_response(value);
        }
        if self.version >= 4 && is_browser_display_route(method, path) && ok {
            return Ok(to_current_agent_keys(&decode_browser_display_response(self.profile, value)?));
        }
        if is_queue_edit_route(method, path) && status == 204 {
            return Ok(empty());
        }
        if is_queue_edit_route(method, path) {
            let decoded = decode_response_current(self.profile, "GET", "/v1/agents/queue/queue", status, value)?;
            return self.queue_extras(&decoded, value, true);
        }
        if self.version >= 4 && is_queue_snapshot_route(method, path) && ok {
            let decoded = decode_response_current(self.profile, method, path, status, value)?;
            return self.queue_extras(&decoded, value, true);
        }
        if self.version >= 4 && is_conversation_route(method, path) && ok {
            let decoded = decode_response_current(self.profile, method, path, status, value)?;
            return self.conversation_marks(&decoded, value);
        }
        if is_conversation_unread_route(method, path) {
            return decode_response_current(self.profile, method, &read_path(path), status, value);
        }
        if scoped_usage_route(method, path) || is_agent_analytics_route(method, path) || is_host_analytics_route(method, path) {
            return decode_response_current(self.profile, method, "/v1/agents/usage", status, value);
        }
        if !duplicate_route(method, path) {
            return decode_response_current(self.profile, method, path, status, value);
        }
        Ok(to_current_agent_keys(&self.duplicate_response(path, status, value)?))
    }

    /// `decodeTeamProtocolVNCurrentHttpResponse`.
    pub fn decode_response(&self, method: &str, path: &str, status: u16, value: &Value) -> Res {
        let decoded = self.decode_frozen_response(method, path, status, value)?;
        if self.version < 7 || status >= 400 {
            return Ok(decoded);
        }
        let v8 = self.version >= 8;
        if v8 && is_agent_list_route(method, path) {
            return with_agent_pending_runtimes(&decoded, value, false);
        }
        let with_usage = if v8 && is_usage_route(method, path) {
            with_usage_read_failed(&with_usage_groups(&with_usage_tertiary(&decoded, value, false)?, value, false)?, value, false)?
        } else {
            decoded
        };
        let with_extent = if is_history_extent_route(method, path) { with_page_history_extent(&with_usage, value)? } else { with_usage };
        if !is_conversation_route(method, path) {
            return Ok(with_extent);
        }
        let blocks = with_conversation_ui_blocks(&with_extent, value)?;
        let subagents = with_conversation_subagents(&blocks, value)?;
        let multi = with_conversation_prompt_multi_select(&subagents, value)?;
        let video = with_conversation_video_generation(&multi, value)?;
        if v8 { with_conversation_memory_changes(&video, value) } else { Ok(video) }
    }
}
