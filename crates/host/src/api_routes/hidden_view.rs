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

/// The fields of an event whose objects have an `id` that is not the id of an agent. The agent of such an object, if
/// any, is in its `agentId`. An `id` in any other place is read as the id of an agent. The browser lists are not here:
/// their objects name the agent in `ownerAgentId`, and they have their own filter (`hidden_tabs_for`).
const FIELDS_WITH_OTHER_IDS: &[&str] = &[
    "backgroundProcesses",
    "compaction",
    "deliveries",
    "latestMessages",
    "limits",
    "messages",
    "providers",
    "questions",
    "references",
    "sections",
    "tasks",
    "work",
];

struct Rules<'a> {
    is_hidden: &'a dyn Fn(&str) -> bool,
    protocol: i64,
    /// Any `id` can be the id of an agent. Only right when `is_hidden` says no for an id that is not an agent.
    any_id: bool,
}

/// `hiddenAgentView(value, hiddenIds, protocol)` (protocol 1..3 is `legacyProviderView`, the same walk).
pub fn hidden_agent_view(value: &Value, is_hidden: &dyn Fn(&str) -> bool, protocol: i64) -> Value {
    project(value, &Rules { is_hidden, protocol: protocol.clamp(1, 8), any_id: true }, "", "", false)
}

/// The live event as a member sees it. `is_hidden` says yes for each id that is not an agent of the member, so it is
/// asked only about the id of an agent.
pub fn hidden_agent_event(event: &Value, is_hidden: &dyn Fn(&str) -> bool) -> Value {
    project(event, &Rules { is_hidden, protocol: 8, any_id: false }, "", "", false)
}

fn hidden_text(value: &Value, is_hidden: &dyn Fn(&str) -> bool) -> bool {
    value.as_str().is_some_and(is_hidden)
}

/// `other_ids`: the value is inside one of `FIELDS_WITH_OTHER_IDS`.
fn project(value: &Value, rules: &Rules<'_>, key: &str, list_key: &str, other_ids: bool) -> Value {
    let Rules { is_hidden, protocol, any_id } = *rules;
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .filter(|item| !((key == "agentOrder" || key == "agentIds") && hidden_text(item, is_hidden)))
                .filter_map(|item| {
                    let visible = project(item, rules, "", key, other_ids);
                    (!(visible.is_null() && !item.is_null())).then_some(visible)
                })
                .collect(),
        ),
        Value::Object(fields) => {
            let kind = fields.get("kind");
            let channel_pin = list_key == "items" && kind.and_then(Value::as_str) == Some("channel");
            let id_of_an_agent = any_id || !(other_ids || channel_pin);
            if is_peer_hidden_provider(fields.get("provider"), protocol)
                || is_peer_hidden_id(fields, protocol, list_key)
                || (id_of_an_agent && fields.get("id").is_some_and(|id| hidden_text(id, is_hidden)))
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
                    project(child, rules, field, "", other_ids || FIELDS_WITH_OTHER_IDS.contains(&field.as_str()))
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


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const AGENT_KEYS: &[&str] = &["agentId", "agentOrder", "agentAssignments"];

    /// The ids in the places of an agent.
    fn agents_of(value: &Value, key: &str, found: &mut Vec<String>) {
        match value {
            Value::Array(items) => {
                for item in items {
                    if key == "agents" || AGENT_KEYS.contains(&key) {
                        found.extend(item.as_str().or_else(|| item["id"].as_str()).map(str::to_string));
                    }
                    agents_of(item, "", found);
                }
            }
            Value::Object(fields) => {
                if key == "agentAssignments" {
                    found.extend(fields.keys().cloned());
                }
                for (field, child) in fields {
                    if AGENT_KEYS.contains(&field.as_str()) {
                        found.extend(child.as_str().map(str::to_string));
                    }
                    agents_of(child, field, found);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn a_member_who_sees_the_agents_gets_each_recorded_event_whole() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../team/tests/fixtures/adapter-events-current.json");
        let recorded: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("the events")).expect("JSON");
        let mut count = 0;
        for sample in recorded["samples"].as_array().expect("the samples") {
            let event = &sample["c"];
            let kind = event["type"].as_str().unwrap_or_default();
            // The team events and the browser states have their own way to a member.
            if kind.starts_with("team-") || matches!(kind, "browser-changed" | "browser-control-changed") {
                continue;
            }
            let mut agents = Vec::new();
            agents_of(event, "", &mut agents);
            let visible = hidden_agent_event(event, &|id| !agents.iter().any(|agent| agent == id));
            assert_eq!(&visible, event, "{kind}");
            if !agents.is_empty() && event.get("agents").is_none() && kind != "sidebar-layout-changed" {
                let nothing = hidden_agent_event(event, &|_| true);
                if kind == "runtime-snapshot" {
                    assert_eq!(nothing["snapshot"]["agents"], json!([]), "{kind}");
                    assert_eq!(nothing["snapshot"]["work"], json!([]), "{kind}");
                } else {
                    assert!(nothing.is_null(), "{kind}: {nothing}");
                }
            }
            count += 1;
        }
        assert!(count > 25, "{count}");
    }

    #[test]
    fn an_id_in_an_unknown_place_is_hidden() {
        let event = json!({ "type": "new", "rows": [{ "id": "a1" }, { "id": "x" }], "row": { "id": "x" } });
        let visible = hidden_agent_event(&event, &|id| id != "a1");
        assert_eq!(visible, json!({ "type": "new", "rows": [{ "id": "a1" }], "row": null }));
    }

    #[test]
    fn a_pin_of_an_agent_goes_only_to_a_member_who_sees_the_agent() {
        let pin = |kind: &str, id: &str| json!({ "kind": kind, "id": id });
        let event = json!({ "type": "sidebar-pins-changed", "updatedAt": null,
            "items": [pin("agent", "a1"), pin("agent", "secret"), pin("channel", "c1")] });
        let visible = hidden_agent_event(&event, &|id| id != "a1");
        assert_eq!(visible["items"], json!([pin("agent", "a1"), pin("channel", "c1")]));
    }
}
