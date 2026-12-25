//! Thread tables, piece 9: hosted site event log. Port of `database/hosted-site-event-log.ts` and the checks of
//! `packages/contracts/src/ipc-conversation-events.ts` (`isHostedSiteConversationEventUrl`, ...). Link checks use
//! the `url` crate (WHATWG, like `new URL`), so non-ASCII and `xn--` hosts behave the same as in Node.

use crate::line_json::parse_stored;
use crate::schema::{DbError, Result};
use crate::store::{CodeBotDb, EventInput};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use url::Url;

fn err(text: impl Into<String>) -> DbError {
    DbError::Message(text.into())
}

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn is_identifier(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|s| !s.is_empty() && js_len(s) <= 128)
}

fn empty_or_none(value: Option<&str>) -> bool {
    value.is_none_or(str::is_empty)
}

fn is_hostname(value: &str) -> bool {
    if value.is_empty() || js_len(value) > 253 || value != value.to_lowercase() {
        return false;
    }
    let Ok(parsed) = Url::parse(&format!("https://{value}")) else { return false };
    parsed.host_str() == Some(value)
        && parsed.port().is_none()
        && parsed.path() == "/"
        && empty_or_none(parsed.query())
        && empty_or_none(parsed.fragment())
        && value.ends_with(".codebot.example")
}

pub fn is_event_url(value: &Value, hostname: &Value) -> bool {
    let (Some(text), Some(hostname)) = (value.as_str(), hostname.as_str()) else { return false };
    if js_len(text) > 8192 || !is_hostname(hostname) {
        return false;
    }
    let Ok(parsed) = Url::parse(text) else { return false };
    if !parsed.username().is_empty() || parsed.password().is_some_and(|p| !p.is_empty()) || parsed.path() != "/" || !empty_or_none(parsed.query()) || !empty_or_none(parsed.fragment()) {
        return false;
    }
    match parsed.scheme() {
        "https" => parsed.host_str() == Some(hostname) && parsed.port().is_none(),
        "http" => {
            let Some(port) = parsed.port() else { return false };
            let label = &hostname[..hostname.len() - ".codebot.example".len()];
            port >= 1024 && parsed.host_str() == Some(&format!("{label}.codebot.localhost"))
        }
        _ => false,
    }
}

fn details_ok(value: &Value) -> bool {
    let Some(map) = value.as_object() else { return false };
    let site = map.get("siteId");
    if site.is_none() || (site != Some(&Value::Null) && !is_identifier(site)) {
        return false;
    }
    let title = map.get("title").and_then(Value::as_str);
    if !title.is_some_and(|t| js_len(t) <= 120 && !t.trim_matches(crate::store::is_js_whitespace).is_empty()) {
        return false;
    }
    let hostname = map.get("hostname");
    match hostname {
        None => return false,
        Some(Value::Null) => {}
        Some(Value::String(h)) if is_hostname(h) => {}
        _ => return false,
    }
    let url = map.get("url");
    match url {
        None => return false,
        Some(Value::Null) => {}
        Some(u) if is_event_url(u, hostname.unwrap_or(&Value::Null)) => {}
        _ => return false,
    }
    hostname != Some(&Value::Null) || url == Some(&Value::Null)
}

fn valid_action(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|a| matches!(*a, "publish" | "replace" | "delete"))
}

/// `hostedSiteConversationEvent({...})` for a system message: the event with its details spread in JSON order.
fn marker(action: &str, status: &str, operation_id: &str, text: &str) -> Option<Map<String, Value>> {
    if !is_identifier(Some(&json!(operation_id))) {
        return None;
    }
    let details = parse_stored(text).ok()?;
    if !details_ok(&details) {
        return None;
    }
    let map = details.as_object()?;
    let null = |k: &str| map.get(k) == Some(&Value::Null);
    let matches_event = if action == "publish" && status != "succeeded" { null("siteId") && null("hostname") && null("url") } else { !null("siteId") };
    if !matches_event {
        return None;
    }
    let mut event = Map::new();
    event.insert("action".into(), json!(action));
    event.insert("status".into(), json!(status));
    event.insert("operationId".into(), json!(operation_id));
    for (k, v) in map {
        event.insert(k.clone(), v.clone());
    }
    Some(event)
}

fn non_empty_string(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn agent_of(map: &Map<String, Value>) -> Option<&str> {
    let v = map.get("agentId").filter(|v| !v.is_null()).or_else(|| map.get("botId"));
    non_empty_string(v)
}

fn js_json(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".into(), |v| v.to_string())
}

/// `pendingHostedSiteTerminalEventValue`.
pub fn pending_value(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    let agent = agent_of(map)?;
    let thread = non_empty_string(map.get("threadId"))?;
    let turn = non_empty_string(map.get("turnId"))?;
    let operation = map.get("operationId")?.as_str()?;
    let action = valid_action(map.get("action"))?;
    let status = map.get("status").and_then(Value::as_str).filter(|s| matches!(*s, "succeeded" | "failed" | "interrupted" | "cancelled"))?;
    let details = map.get("details").filter(|d| d.is_object())?;
    let marker_id = map.get("markerCommandId")?.as_str()?;
    let created = map.get("createdAt")?.as_str()?;
    let event = marker(action, status, operation, &details.to_string())?;
    if marker_id != format!("hosted-site-event:{agent}:{operation}:{status}") {
        return None;
    }
    let get = |k: &str| event.get(k).cloned().unwrap_or(Value::Null);
    Some(json!({
        "agentId": agent, "threadId": thread, "turnId": turn, "operationId": get("operationId"), "action": get("action"), "status": get("status"),
        "details": { "siteId": get("siteId"), "title": get("title"), "hostname": get("hostname"), "url": get("url") },
        "markerCommandId": marker_id, "createdAt": created,
    }))
}

/// `activeHostedSiteConversationEventValue`.
pub fn active_value(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    let agent = agent_of(map)?;
    let thread = non_empty_string(map.get("threadId"))?;
    let turn = non_empty_string(map.get("turnId"))?;
    let created = map.get("createdAt")?.as_str()?;
    let event = map.get("event")?.as_object()?;
    let action = valid_action(event.get("action"))?;
    if event.get("status").and_then(Value::as_str) != Some("running") {
        return None;
    }
    let operation = event.get("operationId")?.as_str()?;
    // JSON.stringify drops undefined members.
    let mut text = Map::new();
    for key in ["siteId", "title", "hostname", "url"] {
        if let Some(v) = event.get(key) {
            text.insert(key.into(), v.clone());
        }
    }
    let mut marked = marker(action, "running", operation, &Value::Object(text).to_string())?;
    marked.insert("status".into(), json!("running"));
    Some(json!({ "agentId": agent, "threadId": thread, "turnId": turn, "createdAt": created, "event": Value::Object(marked) }))
}

fn record(db: &CodeBotDb, command: String, aggregate_type: &str, aggregate_id: &str, event_type: &str, event: &Value) -> Result<()> {
    let created = event.get("createdAt").and_then(Value::as_str).map(String::from);
    db.dispatch(
        &command,
        &[EventInput { aggregate_type: aggregate_type.into(), aggregate_id: aggregate_id.into(), event_type: event_type.into(), payload_json: event.to_string(), occurred_at: created }],
        |_, _| Ok(Value::Null),
    )?;
    Ok(())
}

fn agent_id_of(event: &Value) -> String {
    let map = event.as_object();
    map.and_then(agent_of).map(String::from).unwrap_or_else(|| js_json(event.get("agentId")))
}

pub fn record_pending(db: &CodeBotDb, event: &Value) -> Result<()> {
    if pending_value(event).is_none() {
        return Err(err("The pending hosted site terminal event is invalid."));
    }
    let agent = agent_id_of(event);
    let command = format!("hosted-site-terminal-pending:{}:{}:{}", js_str(event.get("agentId")), js_str(event.get("operationId")), js_str(event.get("status")));
    record(db, command, "hosted-site-terminal", &agent, "hosted-site.terminal-pending", event)
}

fn js_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        other => js_json(other),
    }
}

pub fn record_active(db: &CodeBotDb, event: &Value) -> Result<()> {
    if active_value(event).is_none() {
        return Err(err("The active hosted site event is invalid."));
    }
    let agent = agent_id_of(event);
    let operation = js_str(event.get("event").and_then(|e| e.get("operationId")));
    record(db, format!("hosted-site-active:{}:{operation}", js_str(event.get("agentId"))), "hosted-site-operation", &agent, "hosted-site.active", event)
}

fn payloads(conn: &Connection, sql: &str) -> Result<Vec<Value>> {
    let mut statement = conn.prepare(sql)?;
    let rows: Vec<String> = statement.query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
    rows.iter().map(|t| parse_stored(t)).collect()
}

pub fn pending_events(conn: &Connection) -> Result<Value> {
    let rows = payloads(
        conn,
        "SELECT pending.payload_json
           FROM orchestration_events pending
           LEFT JOIN orchestration_command_receipts marker
             ON marker.command_id = json_extract(pending.payload_json, '$.markerCommandId')
           WHERE pending.aggregate_type = 'hosted-site-terminal'
             AND pending.event_type = 'hosted-site.terminal-pending'
             AND marker.command_id IS NULL
           ORDER BY pending.sequence",
    )?;
    Ok(Value::Array(rows.iter().filter_map(pending_value).collect()))
}

pub fn active_events(conn: &Connection) -> Result<Value> {
    let rows = payloads(
        conn,
        "SELECT payload_json FROM orchestration_events
           WHERE aggregate_type = 'hosted-site-operation' AND event_type = 'hosted-site.active'
           ORDER BY sequence",
    )?;
    Ok(Value::Array(rows.iter().filter_map(active_value).collect()))
}
