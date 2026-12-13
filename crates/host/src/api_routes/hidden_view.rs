//! `hiddenAgentView` and `legacyProviderView` of `team-api/provider-visibility.ts`: the answer or event as a peer may
//! see it, without the agents that the member cannot see (`blocked`) or that the peer's protocol cannot describe.
use serde_json::{Map, Value};

use super::agent_view::is_peer_hidden_provider;

/// `isPeerHiddenId(value, protocol, listKey)`.
fn is_peer_hidden_id(value: &Map<String, Value>, protocol: i64, list_key: &str) -> bool {
    let id = value.get("id");
    if matches!(id.and_then(Value::as_str), Some("opencode" | "antigravity")) {
        return is_peer_hidden_provider(id, protocol);
    }
    let status_row = list_key == "providers" && value.get("state").is_some_and(Value::is_string);
    status_row && is_peer_hidden_provider(id, protocol)
}

/// `hiddenAgentView(value, hiddenIds, protocol)` (protocol 1..3 is `legacyProviderView`, the same walk).
pub fn hidden_agent_view(value: &Value, is_hidden: &dyn Fn(&str) -> bool, protocol: i64) -> Value {
    project(value, is_hidden, protocol.clamp(1, 8), "", "")
}

fn hidden_text(value: &Value, is_hidden: &dyn Fn(&str) -> bool) -> bool {
    value.as_str().is_some_and(is_hidden)
}

fn project(value: &Value, is_hidden: &dyn Fn(&str) -> bool, protocol: i64, key: &str, list_key: &str) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .filter(|item| !((key == "agentOrder" || key == "agentIds") && hidden_text(item, is_hidden)))
                .filter_map(|item| {
                    let visible = project(item, is_hidden, protocol, "", key);
                    (!(visible.is_null() && !item.is_null())).then_some(visible)
                })
                .collect(),
        ),
        Value::Object(fields) => {
            let kind = fields.get("kind");
            if is_peer_hidden_provider(fields.get("provider"), protocol)
                || is_peer_hidden_id(fields, protocol, list_key)
                || fields.get("id").is_some_and(|id| hidden_text(id, is_hidden))
                || (kind.and_then(Value::as_str) != Some("agent")
                    && fields.get("agentId").is_some_and(|id| hidden_text(id, is_hidden)))
            {
                return Value::Null;
            }
            if key == "auth" && is_peer_hidden_provider(kind, protocol) {
                return serde_json::json!({ "kind": "unknown" });
            }
            let hidden_status_provider = fields.contains_key("cliVersion")
                && fields
                    .get("auth")
                    .and_then(Value::as_object)
                    .is_some_and(|auth| is_peer_hidden_provider(auth.get("kind"), protocol));
            let mut result = Map::new();
            for (field, child) in fields {
                if (key == "agentAssignments" || key == "agents") && is_hidden(field) {
                    continue;
                }
                if hidden_status_provider && (field == "cliVersion" || field == "message") {
                    result.insert(field.clone(), Value::Null);
                    continue;
                }
                let visible = if (field == "typingAgentId" || field == "leadAgentId") && hidden_text(child, is_hidden) {
                    Value::Null
                } else {
                    project(child, is_hidden, protocol, field, "")
                };
                if visible.is_null()
                    && !child.is_null()
                    && matches!(field.as_str(), "snapshot" | "page" | "approval" | "request")
                {
                    return Value::Null;
                }
                result.insert(field.clone(), visible);
            }
            Value::Object(result)
        }
        other => other.clone(),
    }
}

