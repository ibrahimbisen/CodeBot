//! The payload decoders of the admin channels: `parseSidebarFolderAction` / `parseSidebarLayoutAction`
//! (`src/main/ipc/agent-inputs.ts`) and `parseSetAgentHiddenInput` (`packages/contracts/src/ipc-hidden-agents.ts`),
//! with Electron's error texts and checks in the decoders' order.
use super::sidebar_layout::{Action, SECTION_LIMIT, SECTION_NAME_LIMIT};
use crate::error::{AgentError, AgentResult};
use crate::request::{object, require_string};
use codebot_runtime::js_text::utf16_len;
use serde_json::Value;

const IDENTIFIER_LIMIT: usize = 128;

fn invalid(message: &str) -> AgentError {
    AgentError::invalid(message)
}

/// `value === null ? null : (isString(value) ? value : throw message)`, for a key that must be there.
fn nullable_text(value: Option<&Value>, message: &str) -> AgentResult<Option<String>> {
    match value {
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        _ => Err(invalid(message)),
    }
}

/// `parseSidebarFolderAction`: `nest`, a `create` with a parent, or one of [`parse_sidebar_layout_action`].
pub fn parse_sidebar_folder_action(value: &Value) -> AgentResult<Action> {
    let Some(fields) = object(value).filter(|fields| matches!(fields.get("type"), Some(Value::String(_)))) else {
        return Err(invalid("Invalid sidebar layout action."));
    };
    if fields["type"] == "nest" {
        let parent_id = nullable_text(fields.get("parentId"), "Invalid sidebar folder parent.")?;
        let before = nullable_text(fields.get("beforeSectionId"), "Invalid sidebar folder order target.")?;
        let section_id = require_string(fields.get("sectionId"), "sectionId", IDENTIFIER_LIMIT)?;
        let parent_id = match parent_id {
            Some(parent) => Some(require_string(Some(&Value::String(parent)), "parentId", IDENTIFIER_LIMIT)?),
            None => None,
        };
        let before_section_id = match before {
            Some(before) => Some(require_string(Some(&Value::String(before)), "beforeSectionId", IDENTIFIER_LIMIT)?),
            None => None,
        };
        return Ok(Action::Nest { section_id, parent_id, before_section_id });
    }
    let action = parse_sidebar_layout_action(value)?;
    match action {
        Action::Create { name, agent_id, .. } if fields.contains_key("parentId") => {
            let parent_id = require_string(fields.get("parentId"), "parentId", IDENTIFIER_LIMIT)?;
            Ok(Action::Create { name, agent_id, parent_id: Some(parent_id) })
        }
        action => Ok(action),
    }
}

/// `parseSidebarLayoutAction`.
pub fn parse_sidebar_layout_action(value: &Value) -> AgentResult<Action> {
    let Some(fields) = object(value) else {
        return Err(invalid("Invalid sidebar layout action."));
    };
    let Some(Value::String(kind)) = fields.get("type") else {
        return Err(invalid("Invalid sidebar layout action."));
    };
    let id = |field: &str| require_string(fields.get(field), field, IDENTIFIER_LIMIT);
    match kind.as_str() {
        "create" => {
            let name = require_string(fields.get("name"), "name", SECTION_NAME_LIMIT)?;
            let agent_id = if fields.contains_key("agentId") { Some(id("agentId")?) } else { None };
            Ok(Action::Create { name, agent_id, parent_id: None })
        }
        "rename" => {
            let section_id = id("sectionId")?;
            let name = require_string(fields.get("name"), "name", SECTION_NAME_LIMIT)?;
            Ok(Action::Rename { section_id, name })
        }
        "delete" => Ok(Action::Delete { section_id: id("sectionId")? }),
        "move" => {
            let up = match fields.get("direction").and_then(Value::as_str) {
                Some("up") => true,
                Some("down") => false,
                _ => return Err(invalid("Invalid section move direction.")),
            };
            let steps = match fields.get("steps") {
                None => None,
                Some(steps) => {
                    let steps = steps.as_f64().filter(|steps| {
                        steps.fract() == 0.0 && *steps >= 1.0 && *steps <= (SECTION_LIMIT + 2) as f64
                    });
                    Some(steps.ok_or_else(|| invalid("Invalid section move distance."))?)
                }
            };
            Ok(Action::Move { section_id: id("sectionId")?, up, steps })
        }
        "assign" => {
            let section_id = nullable_text(fields.get("sectionId"), "Invalid section assignment.")?;
            Ok(Action::Assign { agent_id: id("agentId")?, section_id })
        }
        "move-agent" => {
            let section_id = nullable_text(fields.get("sectionId"), "Invalid section assignment.")?;
            let before = nullable_text(fields.get("beforeAgentId"), "Invalid agent order target.")?;
            let agent_id = id("agentId")?;
            let before_agent_id = match before {
                Some(before) => Some(require_string(Some(&Value::String(before)), "beforeAgentId", IDENTIFIER_LIMIT)?),
                None => None,
            };
            Ok(Action::MoveAgent { agent_id, section_id, before_agent_id })
        }
        _ => Err(invalid("Unknown sidebar layout action.")),
    }
}

/// `SetAgentHiddenInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAgentHidden {
    pub agent_id: String,
    pub hidden: bool,
}

/// `parseSetAgentHiddenInput`: only `agentId` (an identifier) and `hidden` (a boolean).
pub fn parse_set_agent_hidden(value: &Value) -> AgentResult<SetAgentHidden> {
    let refused = || invalid("Invalid hidden agent request.");
    let fields = object(value).ok_or_else(refused)?;
    if fields.keys().any(|key| key != "agentId" && key != "hidden") {
        return Err(refused());
    }
    let agent_id =
        fields.get("agentId").and_then(Value::as_str).filter(|id| !id.is_empty() && utf16_len(id) <= IDENTIFIER_LIMIT);
    match (agent_id, fields.get("hidden").and_then(Value::as_bool)) {
        (Some(agent_id), Some(hidden)) => Ok(SetAgentHidden { agent_id: agent_id.to_string(), hidden }),
        _ => Err(refused()),
    }
}

/// `SERVER_NOTIFICATION_LEVELS`.
const SERVER_NOTIFICATION_LEVELS: [&str; 3] = ["all", "needs-me", "nothing"];

/// `SetAgentNotificationLevelInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAgentNotificationLevel {
    pub agent_id: String,
    pub level: Option<String>,
    /// The end of a timed mute (ms since 1970). Only with the level `nothing`.
    pub until: Option<u64>,
}

/// `parseSetAgentNotificationLevelInput`: `agentId` (an identifier), `level` (`null` or a server level) and, for the
/// level `nothing`, `until` (a time in the future that the app chooses, in ms, as a whole number).
pub fn parse_set_agent_notification_level(value: &Value) -> AgentResult<SetAgentNotificationLevel> {
    let refused = || invalid("Invalid agent notification level request.");
    let fields = object(value).ok_or_else(refused)?;
    if fields.keys().any(|key| key != "agentId" && key != "level" && key != "until") {
        return Err(refused());
    }
    let agent_id = fields
        .get("agentId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && utf16_len(id) <= IDENTIFIER_LIMIT)
        .ok_or_else(refused)?;
    let level = match fields.get("level") {
        Some(Value::Null) => None,
        Some(Value::String(level)) if SERVER_NOTIFICATION_LEVELS.contains(&level.as_str()) => Some(level.clone()),
        _ => return Err(refused()),
    };
    let until = match fields.get("until") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64().filter(|at| *at > 0 && level.as_deref() == Some("nothing")).ok_or_else(refused)?),
    };
    Ok(SetAgentNotificationLevel { agent_id: agent_id.to_string(), level, until })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(result: AgentResult<impl std::fmt::Debug>) -> String {
        result.unwrap_err().message
    }

    #[test]
    fn sidebar_actions() {
        assert_eq!(message(parse_sidebar_folder_action(&json!({ "type": 1 }))), "Invalid sidebar layout action.");
        assert_eq!(message(parse_sidebar_folder_action(&json!({ "type": "x" }))), "Unknown sidebar layout action.");
        assert_eq!(
            parse_sidebar_folder_action(&json!({ "type": "create", "name": "Team", "parentId": "s1" })).unwrap(),
            Action::Create { name: "Team".into(), agent_id: None, parent_id: Some("s1".into()) }
        );
        assert_eq!(
            message(parse_sidebar_folder_action(&json!({ "type": "create", "name": "Team", "parentId": null }))),
            "parentId is required."
        );
        assert_eq!(
            message(parse_sidebar_folder_action(&json!({ "type": "nest", "sectionId": "s", "parentId": 3 }))),
            "Invalid sidebar folder parent."
        );
        assert_eq!(
            message(parse_sidebar_folder_action(&json!({ "type": "nest", "sectionId": "s", "parentId": null }))),
            "Invalid sidebar folder order target.",
            "beforeSectionId must be there (null or a text)"
        );
        assert_eq!(
            message(parse_sidebar_layout_action(&json!({ "type": "move", "sectionId": "s", "direction": "up", "steps": 1.5 }))),
            "Invalid section move distance."
        );
        assert_eq!(
            message(parse_sidebar_layout_action(&json!({ "type": "assign", "agentId": "a" }))),
            "Invalid section assignment."
        );
        assert_eq!(
            parse_sidebar_layout_action(&json!({ "type": "assign", "agentId": "a", "sectionId": "" })).unwrap(),
            Action::Assign { agent_id: "a".into(), section_id: Some(String::new()) }
        );
    }

    #[test]
    fn notification_level_requests() {
        assert_eq!(
            parse_set_agent_notification_level(&json!({ "agentId": "a", "level": null })).unwrap(),
            SetAgentNotificationLevel { agent_id: "a".into(), level: None, until: None }
        );
        let timed = json!({ "agentId": "a", "level": "nothing", "until": 1_800_000_000_000_u64 });
        assert_eq!(parse_set_agent_notification_level(&timed).unwrap().until, Some(1_800_000_000_000));
        // An end time belongs to the mute only.
        for bad in [
            json!({ "agentId": "a", "level": "needs-me", "until": 5 }),
            json!({ "agentId": "a", "level": null, "until": 5 }),
            json!({ "agentId": "a", "level": "nothing", "until": 0 }),
            json!({ "agentId": "a", "level": "nothing", "until": 1.5 }),
            json!({ "agentId": "a", "level": "nothing", "until": "soon" }),
        ] {
            assert_eq!(message(parse_set_agent_notification_level(&bad)), "Invalid agent notification level request.");
        }
        assert_eq!(
            parse_set_agent_notification_level(&json!({ "agentId": "a", "level": "needs-me" })).unwrap().level.as_deref(),
            Some("needs-me")
        );
        for bad in [json!({ "agentId": "a" }), json!({ "agentId": "a", "level": "some" }), json!({ "agentId": 1, "level": null })] {
            assert_eq!(message(parse_set_agent_notification_level(&bad)), "Invalid agent notification level request.");
        }
    }

    #[test]
    fn hidden_requests() {
        assert_eq!(
            parse_set_agent_hidden(&json!({ "agentId": "a", "hidden": true })).unwrap(),
            SetAgentHidden { agent_id: "a".into(), hidden: true }
        );
        for bad in [json!({ "agentId": "a", "hidden": 1 }), json!({ "agentId": "", "hidden": true }), json!({ "agentId": "a", "hidden": true, "x": 0 })] {
            assert_eq!(message(parse_set_agent_hidden(&bad)), "Invalid hidden agent request.");
        }
    }
}
