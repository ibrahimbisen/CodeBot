//! The user's MCP servers in a Claude chat: their questions (`#requestElicitationEffect`), the ones that did not start
//! (`#reportFailedMcpServers`), and Claude's marks of servers that need a sign-in (`clearClaudeNeedsAuthMarks`).
use super::query::Query;
use super::{Inner, codebot_tools, new_uuid};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const STATUS_WITHIN: Duration = Duration::from_secs(2);
const NEEDS_AUTH_FILE: &str = "mcp-needs-auth-cache.json";

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// The values that an MCP answer can have: a text, a number, a switch or a list of texts.
fn plain_content(content: Option<&Value>) -> Value {
    let plain = |value: &Value| match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) => true,
        Value::Array(items) => items.iter().all(Value::is_string),
        _ => false,
    };
    let content = content.and_then(Value::as_object).into_iter().flatten();
    Value::Object(content.filter(|(_, value)| plain(value)).map(|(key, value)| (key.clone(), value.clone())).collect())
}

/// The answer of the person at the app to the question of a server.
pub(crate) async fn elicit(inner: &Arc<Inner>, thread_id: &str, turn_id: Option<&str>, control_id: &str, request: &Value) -> Value {
    let field = |key: &str| request.get(key).cloned().unwrap_or(Value::Null);
    let params = json!({
        "threadId": thread_id,
        "turnId": turn_id.map_or_else(new_uuid, str::to_string),
        "serverName": field("mcp_server_name"),
        "mode": text(request, "mode").unwrap_or("form"),
        "message": field("message"),
        "requestedSchema": field("requested_schema"),
        "url": field("url"),
        "elicitationId": field("elicitation_id"),
    });
    let answer = codebot_tools::ask_app(inner, control_id, "mcpServer/elicitation/request", params).await.unwrap_or(Value::Null);
    match text(&answer, "action") {
        Some("accept") => json!({"action": "accept", "content": plain_content(answer.get("content"))}),
        Some("decline") => json!({"action": "decline"}),
        _ => json!({"action": "cancel"}),
    }
}

/// Tells the app the servers that `system/init` lists as failed, each with the reason that Claude gives.
pub(crate) fn report_failed(inner: &Inner, query: &Arc<Query>, init: &Value) {
    let servers = init.get("mcp_servers").and_then(Value::as_array).into_iter().flatten();
    let failed: Vec<String> = servers
        .filter(|server| text(server, "status") == Some("failed"))
        .filter_map(|server| text(server, "name").filter(|name| !name.is_empty()).map(str::to_string))
        .collect();
    if failed.is_empty() {
        return;
    }
    let (emitter, query) = (inner.emitter.clone(), query.clone());
    tokio::spawn(async move {
        let status = query.control(json!({"subtype": "mcp_status"}), STATUS_WITHIN).await.unwrap_or(Value::Null);
        let rows = status.get("mcpServers").and_then(Value::as_array).cloned().unwrap_or_default();
        for name in failed {
            let row = rows.iter().find(|row| text(row, "name") == Some(name.as_str()));
            let error = row.and_then(|row| text(row, "error")).unwrap_or_default();
            emitter.notify("mcpServer/startupStatus/updated", json!({"name": name, "status": "failed", "error": error}));
        }
    });
}

/// Claude leaves out a server for some time after it asked for a sign-in. The app has the sign-in of its own servers now.
pub(crate) fn clear_needs_auth_marks(config_directory: &Path, servers: &[(String, Value)]) {
    let remote = |name: &str| servers.iter().any(|(known, server)| known == name && text(server, "url").is_some());
    let file = config_directory.join(NEEDS_AUTH_FILE);
    let marks = std::fs::read(&file).ok().and_then(|marks| serde_json::from_slice::<Map<String, Value>>(&marks).ok());
    let Some(mut marks) = marks else { return };
    let before = marks.len();
    marks.retain(|name, mark| !(remote(name) && mark.get("timestamp").is_some_and(Value::is_number)));
    if marks.len() < before
        && let Err(error) = std::fs::write(&file, Value::Object(marks).to_string())
    {
        tracing::warn!(%error, "Claude can leave out an MCP server that was just signed in.");
    }
}
