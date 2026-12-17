//! Event codecs of the v1 and provider-aware profiles (`decodeTeamProtocolV1Event` in `v1.ts` and
//! `decodeTeamProtocolProviderAwareEvent` in `provider-aware-codec.ts`: one codec, parametrised by `Profile`).
//! A child of `v1_http`, so it uses the validators and projections there.

use super::*;

/// `TeamProtocolV1EventDecodeResult`.
#[derive(Debug, Clone, PartialEq)]
pub enum EventDecode {
    Known(Value),
    Unknown(String),
    /// `{ kind: "invalid", type }` (`None` is `type: null`).
    Invalid(Option<String>),
}

const EVENT_KEYS: &[(&str, &[&str])] = &[
    ("status", &["type", "status"]),
    ("usage-changed", &["type", "usage"]),
    ("bots-changed", &["type", "bots"]),
    ("memories-changed", &["type", "botId"]),
    ("routines-changed", &["type", "botId"]),
    ("sidebar-layout-changed", &["type", "layout"]),
    ("conversation", &["type", "snapshot"]),
    ("conversation-invalidated", &["type", "botId", "revision"]),
    ("conversation-page", &["type", "page"]),
    ("conversation-delta", &["type", "botId", "threadId", "turnId", "messageId", "delta", "createdAt", "revision"]),
    ("queue-invalidated", &["type", "botId"]),
    ("queue-changed", &["type", "snapshot"]),
    ("turn-started", &["type", "botId", "threadId", "turnId", "origin"]),
    ("turn-completed", &["type", "botId", "threadId", "turnId", "status", "origin"]),
    ("prompt", &["type", "requestId", "botId", "threadId", "turnId", "questions"]),
    ("agent-input-resolved", &["type", "kind", "requestId", "botId"]),
    ("browser-takeover-requested", &["type", "request"]),
    ("browser-takeover-resolved", &["type", "requestId", "botId"]),
    ("approval", &["type", "approval"]),
    ("runtime-snapshot", &["type", "snapshot"]),
    ("browser-changed", &["type", "tabs", "activeTabId"]),
    ("browser-control-changed", &["type", "state"]),
    ("error", &["type", "botId", "code", "message"]),
    ("team-identity", &["type", "serverId", "serverName", "logoVersion"]),
    ("team-presence", &["type", "snapshot"]),
    ("team-direct-message", &["type", "message", "memberIds"]),
    ("team-direct-typing", &["type", "senderMemberId", "recipientMemberId", "typing"]),
];

fn event_keys(kind: &str) -> Option<&'static [&'static str]> {
    EVENT_KEYS.iter().find(|(name, _)| *name == kind).map(|(_, keys)| *keys)
}

pub fn is_event_type(kind: &str) -> bool {
    event_keys(kind).is_some()
}

/// `projectV1Approval(value, runtime)`.
fn project_approval(value: &Value, runtime: bool) -> Value {
    let mut keys = vec!["requestId", "botId", "threadId", "turnId", "kind", "command", "cwd", "reason", "grantRoot", "permissions"];
    if runtime {
        keys.push("truncated");
    }
    let mut projected = project(value, &keys);
    if let Some(permissions) = projected.get("permissions").filter(|p| p.is_object()) {
        let mut permissions = project(permissions, &["fileSystem", "network"]);
        nest(&mut permissions, "fileSystem", &["read", "write"]);
        projected.insert("permissions".into(), Value::Object(permissions));
    }
    Value::Object(projected)
}

/// `projectV1RuntimeSnapshot`.
fn project_runtime_snapshot(value: &Value) -> Value {
    let mut projected = project(
        value,
        &["bots", "activeTurns", "work", "latestMessages", "attentionComplete", "pendingPrompts", "pendingApprovals", "pendingBrowserTakeovers", "failedTurns"],
    );
    each_project(&mut projected, "bots", &["id", "name", "notifications", "preview", "updatedAt", "avatarSeed", "avatarHue", "avatarUrl"]);
    each_project(&mut projected, "activeTurns", &["botId", "threadId", "turnId"]);
    each_project(&mut projected, "work", &["id", "botId", "turnId", "status", "text", "error"]);
    each_project(&mut projected, "latestMessages", &["botId", "id", "text", "createdAt"]);
    each(&mut projected, "pendingPrompts", |prompt| {
        let mut item = project(prompt, &["requestId", "botId", "threadId", "turnId", "questions"]);
        each(&mut item, "questions", project_prompt_question);
        Value::Object(item)
    });
    each(&mut projected, "pendingApprovals", |approval| project_approval(approval, true));
    each_project(&mut projected, "pendingBrowserTakeovers", &["requestId", "botId", "threadId", "turnId", "tabId"]);
    each_project(&mut projected, "failedTurns", &["botId", "turnId"]);
    Value::Object(projected)
}

fn project_queue_snapshot(value: &Value) -> Value {
    let mut projected = project(value, &["botId", "deliveries"]);
    each(&mut projected, "deliveries", project_queue_delivery);
    Value::Object(projected)
}

fn project_event(profile: &Profile, value: &Value) -> Res<Value> {
    let Some(kind) = field(value, "type").and_then(string) else { return Ok(value.clone()) };
    let Some(keys) = event_keys(kind) else { return Ok(value.clone()) };
    let mut projected = project(value, keys);
    let object = |map: &Obj, key: &str| map.get(key).is_some_and(Value::is_object);
    match kind {
        "status" if object(&projected, "status") => {
            let next = project_response(profile, "GET agent-status", &projected["status"])?;
            projected.insert("status".into(), next);
        }
        "usage-changed" if object(&projected, "usage") => {
            let next = project_response(profile, "GET agent-usage", &projected["usage"])?;
            projected.insert("usage".into(), next);
        }
        "bots-changed" => each(&mut projected, "bots", project_bot),
        "sidebar-layout-changed" if object(&projected, "layout") => {
            let next = project_sidebar_layout(&projected["layout"]);
            projected.insert("layout".into(), next);
        }
        "conversation" if object(&projected, "snapshot") => {
            let next = project_conversation(&projected["snapshot"], false, false);
            projected.insert("snapshot".into(), next);
        }
        "conversation-page" if object(&projected, "page") => {
            let next = project_response(profile, "GET conversation-page", &projected["page"])?;
            projected.insert("page".into(), next);
        }
        "queue-changed" if object(&projected, "snapshot") => {
            let next = project_queue_snapshot(&projected["snapshot"]);
            projected.insert("snapshot".into(), next);
        }
        "prompt" => each(&mut projected, "questions", project_prompt_question),
        "browser-takeover-requested" => nest(&mut projected, "request", &["requestId", "botId", "threadId", "turnId", "tabId"]),
        "approval" if object(&projected, "approval") => {
            let next = project_approval(&projected["approval"], false);
            projected.insert("approval".into(), next);
        }
        "runtime-snapshot" if object(&projected, "snapshot") => {
            let next = project_runtime_snapshot(&projected["snapshot"]);
            projected.insert("snapshot".into(), next);
        }
        "browser-changed" => each_project(&mut projected, "tabs", BROWSER_TAB),
        "browser-control-changed" if object(&projected, "state") => {
            let next = project_response(profile, "GET browser-control", &projected["state"])?;
            projected.insert("state".into(), next);
        }
        "team-presence" if object(&projected, "snapshot") => {
            let next = project_response(profile, "GET team-presence", &projected["snapshot"])?;
            projected.insert("snapshot".into(), next);
        }
        "team-direct-message" => nest(&mut projected, "message", DIRECT_MESSAGE),
        _ => {}
    }
    Ok(Value::Object(projected))
}

fn string_list(value: Option<&Value>, count: usize, length: usize) -> bool {
    matches!(value, Some(Value::Array(items)) if items.len() <= count && items.iter().all(|i| bounded(Some(i), length)))
}

fn nullable_text(value: Option<&Value>, limit: usize) -> bool {
    is_null(value) || bounded(value, limit)
}

fn approval_permissions(value: Option<&Value>, runtime: bool) -> bool {
    let (items, path) = if runtime { (3, 240) } else { (100, 4_096) };
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let Some(file_system) = field(v, "fileSystem").filter(|f| f.is_object()) else { return false };
    string_list(field(file_system, "read"), items, path) && string_list(field(file_system, "write"), items, path) && boolean(field(v, "network"))
}

fn approval(value: Option<&Value>, runtime: bool) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    let (short, path) = if runtime { (240, 240) } else { (100_000, 4_096) };
    request_id(f("requestId"))
        && ident(f("botId"))
        && ident(f("threadId"))
        && ident(f("turnId"))
        && one_of(&["command", "file-change", "permissions"], f("kind"))
        && nullable_text(f("command"), short)
        && nullable_text(f("cwd"), path)
        && nullable_text(f("reason"), short)
        && nullable_text(f("grantRoot"), path)
        && (!runtime || boolean(f("truncated")))
        && (is_null(f("permissions")) || approval_permissions(f("permissions"), runtime))
}

fn browser_takeover(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    request_id(f("requestId")) && ident(f("botId")) && ident(f("threadId")) && ident(f("turnId")) && ident(f("tabId"))
}

fn runtime_prompt_question(value: &Value) -> bool {
    let Some(v) = Some(value).filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    ident(f("id"))
        && bounded(f("header"), 80)
        && bounded(f("question"), 240)
        && boolean(f("isSecret"))
        && (is_null(f("options"))
            || matches!(f("options"), Some(Value::Array(o)) if o.len() <= 5 && o.iter().all(|x| {
                x.is_object() && bounded(field(x, "label"), 120) && bounded(field(x, "description"), 120)
            })))
}

fn bounded_list(value: Option<&Value>, limit: usize, check: impl Fn(&Value) -> bool) -> bool {
    matches!(value, Some(Value::Array(items)) if items.len() <= limit && items.iter().all(check))
}

fn runtime_snapshot(value: Option<&Value>) -> bool {
    let Some(v) = value.filter(|v| v.is_object()) else { return false };
    let f = |k: &str| field(v, k);
    let sizes = ["pendingPrompts", "pendingApprovals", "pendingBrowserTakeovers"].map(|k| f(k).and_then(Value::as_array).map_or(0, Vec::len));
    bounded_list(f("bots"), 100, |b| {
        let f = |k: &str| field(b, k);
        b.is_object()
            && ident(f("id"))
            && bounded(f("name"), 80)
            && boolean(f("notifications"))
            && bounded(f("preview"), 240)
            && (is_null(f("updatedAt")) || bounded(f("updatedAt"), 160))
            && matches!(f("avatarSeed").and_then(string), Some(seed) if seed_pattern(seed))
            && (is_null(f("avatarHue")) || hue(f("avatarHue")))
            && (is_null(f("avatarUrl")) || bounded(f("avatarUrl"), 2_048))
    })
    && bounded_list(f("activeTurns"), 100, |t| t.is_object() && ident(field(t, "botId")) && ident(field(t, "threadId")) && ident(field(t, "turnId")))
    && bounded_list(f("work"), 7, |w| {
        let f = |k: &str| field(w, k);
        w.is_object()
            && ident(f("id"))
            && ident(f("botId"))
            && nullable_ident(f("turnId"))
            && one_of(&["starting", "running", "failed"], f("status"))
            && bounded(f("text"), 240)
            && nullable_text(f("error"), 240)
    })
    && bounded_list(f("latestMessages"), 100, |m| {
        m.is_object() && ident(field(m, "botId")) && ident(field(m, "id")) && bounded(field(m, "text"), 240) && bounded(field(m, "createdAt"), 160)
    })
    && boolean(f("attentionComplete"))
    && bounded_list(f("pendingPrompts"), 4, |p| {
        let f = |k: &str| field(p, k);
        p.is_object()
            && request_id(f("requestId"))
            && ident(f("botId"))
            && ident(f("threadId"))
            && ident(f("turnId"))
            && matches!(f("questions"), Some(Value::Array(q)) if q.len() <= 32 && q.iter().all(runtime_prompt_question))
    })
    && bounded_list(f("pendingApprovals"), 4, |a| approval(Some(a), true))
    && bounded_list(f("pendingBrowserTakeovers"), 4, |t| browser_takeover(Some(t)))
    && sizes.iter().sum::<usize>() <= 4
    && bounded_list(f("failedTurns"), 100, |t| t.is_object() && ident(field(t, "botId")) && ident(field(t, "turnId")))
}

fn turn_origin(value: Option<&Value>) -> bool {
    value.is_none() || one_of(&["user", "routine", "bot", "unknown"], value)
}

fn is_text(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::String(_)))
}

fn known_event(profile: &Profile, value: &Value) -> bool {
    let f = |k: &str| field(value, k);
    let kind = f("type").and_then(string).unwrap_or("");
    match kind {
        "status" => agent_status(profile, f("status")),
        "usage-changed" => account_usage(f("usage")),
        "bots-changed" => matches!(f("bots"), Some(Value::Array(b)) if b.len() <= 100 && b.iter().all(|x| bot_summary(profile, Some(x)))),
        "memories-changed" | "routines-changed" | "queue-invalidated" => is_text(f("botId")),
        "sidebar-layout-changed" => sidebar_layout(f("layout")),
        "conversation" => conversation_snapshot(f("snapshot")),
        "queue-changed" => queue_snapshot(f("snapshot")),
        "conversation-invalidated" => is_text(f("botId")) && is_number(f("revision")),
        "conversation-page" => conversation_page(f("page")),
        "conversation-delta" => {
            ["botId", "threadId", "turnId", "messageId", "delta", "createdAt"].iter().all(|k| is_text(f(k))) && is_number(f("revision"))
        }
        "turn-started" => ["botId", "threadId", "turnId"].iter().all(|k| is_text(f(k))) && turn_origin(f("origin")),
        "turn-completed" => ["botId", "threadId", "turnId", "status"].iter().all(|k| is_text(f(k))) && turn_origin(f("origin")),
        "prompt" => {
            (is_text(f("requestId")) || is_number(f("requestId")))
                && ["botId", "threadId", "turnId"].iter().all(|k| is_text(f(k)))
                && matches!(f("questions"), Some(Value::Array(q)) if q.len() <= 32 && q.iter().all(|x| prompt_question(Some(x))))
        }
        "agent-input-resolved" => one_of(&["prompt", "approval"], f("kind")) && (is_text(f("requestId")) || is_number(f("requestId"))) && is_text(f("botId")),
        "browser-takeover-requested" => browser_takeover(f("request")),
        "browser-takeover-resolved" => (is_text(f("requestId")) || is_number(f("requestId"))) && is_text(f("botId")),
        "approval" => approval(f("approval"), false),
        "runtime-snapshot" => runtime_snapshot(f("snapshot")),
        "browser-changed" => {
            matches!(f("tabs"), Some(Value::Array(t)) if t.iter().all(|x| browser_tab(Some(x)))) && (is_null(f("activeTabId")) || is_text(f("activeTabId")))
        }
        "browser-control-changed" => browser_control(f("state")),
        "error" => is_text(f("code")) && is_text(f("message")),
        "team-identity" => is_text(f("serverId")) && is_text(f("serverName")) && (is_null(f("logoVersion")) || is_text(f("logoVersion"))),
        "team-presence" => presence_snapshot(f("snapshot")),
        "team-direct-message" => {
            let message = f("message");
            direct_message(message)
                && matches!(f("memberIds"), Some(Value::Array(ids)) if ids.len() == 2
                    && Some(&ids[0]) == message.and_then(|m| field(m, "senderMemberId"))
                    && Some(&ids[1]) == message.and_then(|m| field(m, "recipientMemberId")))
        }
        "team-direct-typing" => is_text(f("senderMemberId")) && is_text(f("recipientMemberId")) && boolean(f("typing")),
        _ => false,
    }
}

/// `decodeTeamProtocolV1Event` / `decodeTeamProtocolProviderAwareEvent`.
pub fn decode_event(profile: &Profile, value: &Value) -> Res<EventDecode> {
    let Some(kind) = rec(value).and_then(|m| m.get("type")).and_then(Value::as_str) else { return Ok(EventDecode::Invalid(None)) };
    if event_keys(kind).is_none() {
        return Ok(EventDecode::Unknown(kind.to_string()));
    }
    let projected = project_event(profile, value)?;
    Ok(if known_event(profile, &projected) { EventDecode::Known(projected) } else { EventDecode::Invalid(Some(kind.to_string())) })
}

/// `encodeTeamProtocolV1Event`: the JSON text of a known event, else `None`.
pub fn encode_event(profile: &Profile, value: &Value) -> Res<Option<String>> {
    Ok(match decode_event(profile, value)? {
        EventDecode::Known(event) => Some(crate::js::stringify(&event)),
        _ => None,
    })
}

/// The JSON text of `JSON.stringify(decodeTeamProtocolV1Event(value))`.
pub fn decode_event_text(profile: &Profile, value: &Value) -> Res<String> {
    let mut out = Obj::new();
    match decode_event(profile, value)? {
        EventDecode::Known(event) => {
            out.insert("kind".into(), "known".into());
            out.insert("event".into(), event);
        }
        EventDecode::Unknown(kind) => {
            out.insert("kind".into(), "unknown".into());
            out.insert("type".into(), kind.into());
        }
        EventDecode::Invalid(kind) => {
            out.insert("kind".into(), "invalid".into());
            out.insert("type".into(), kind.map_or(Value::Null, Value::from));
        }
    }
    Ok(crate::js::stringify(&Value::Object(out)))
}
