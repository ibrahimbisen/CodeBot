//! The skill, marketplace and template channels of `agentAdmin` (agent-admin-handlers.ts, local branches): the input
//! decoders of app-inputs.ts and agent-template-handlers.ts, then the services of their owners. The skills are
//! `SkillMarketplaceService` (CATALOG; `codebot_app_services::SkillService`, not ready until installed), the marketplace
//! install and the templates are the ports of `AgentMarketplaceService` and `AgentTemplateService` (CATALOG-B;
//! `codebot_app_catalog::marketplace`, `templates`).
use codebot_app_catalog::error::ChannelError;
use codebot_app_catalog::{marketplace, templates};
use serde_json::{Map, Value, json};

use super::Prefs;
use super::agents::wait;
use super::fail::{Failure, Outcome};
use super::inputs::{IDENTIFIER_LIMIT, record, require_string};

/// `GITHUB_SKILL_ID_MAX_LENGTH`.
const SKILL_ID_LIMIT: usize = 256;
/// The `link` limit of `agent:admin:read-github-skills`.
const GITHUB_LINK_LIMIT: usize = 2048;

impl From<ChannelError> for Failure {
    fn from(error: ChannelError) -> Self {
        Self { message: error.message, reference: error.reference, invalid: false }
    }
}

/// The error of a decoder of `codebot_app_catalog`.
fn refused(error: ChannelError) -> Failure {
    Failure { invalid: true, ..Failure::from(error) }
}

fn invalid<T>(message: &str) -> Outcome<T> {
    Err(Failure::invalid(message))
}

/// `requireSkillId`.
fn skill_id(input: &Map<String, Value>) -> Outcome<String> {
    require_string(input.get("skillId"), "skillId", SKILL_ID_LIMIT)
}

fn agent_id(input: &Map<String, Value>) -> Outcome<String> {
    require_string(input.get("agentId"), "agentId", IDENTIFIER_LIMIT)
}

/// `parseInstallSkill`.
pub fn install_skill(value: &Value) -> Outcome<Value> {
    let Some(input) = record(value) else { return invalid("Invalid skill installation.") };
    let mut out = Map::new();
    out.insert("agentId".into(), json!(agent_id(input)?));
    out.insert("skillId".into(), json!(skill_id(input)?));
    if let Some(version) = input.get("versionId") {
        out.insert("versionId".into(), json!(require_string(Some(version), "versionId", IDENTIFIER_LIMIT)?));
    }
    if input.get("replaceModified") == Some(&Value::Bool(true)) {
        out.insert("replaceModified".into(), json!(true));
    }
    if input.get("acceptUpdate") == Some(&Value::Bool(true)) {
        out.insert("acceptUpdate".into(), json!(true));
    }
    Ok(Value::Object(out))
}

/// `parseUninstallSkill`.
pub fn uninstall_skill(value: &Value) -> Outcome<Value> {
    let Some(input) = record(value) else { return invalid("Invalid skill removal.") };
    let mut out = Map::new();
    out.insert("agentId".into(), json!(agent_id(input)?));
    out.insert("skillId".into(), json!(skill_id(input)?));
    if input.get("removeModified") == Some(&Value::Bool(true)) {
        out.insert("removeModified".into(), json!(true));
    }
    Ok(Value::Object(out))
}

/// `parseSetEnabledSkill`.
pub fn set_skill_enabled(value: &Value) -> Outcome<Value> {
    let Some(input) = record(value) else { return invalid("Invalid skill enablement.") };
    let enabled = match input.get("enabled") {
        None => return invalid("Invalid skill enablement."),
        Some(Value::Bool(enabled)) => *enabled,
        Some(_) => return invalid("enabled must be a boolean."),
    };
    Ok(json!({ "agentId": agent_id(input)?, "skillId": skill_id(input)?, "enabled": enabled }))
}

/// `requireString(value, "link", 2048)`.
pub fn github_link(value: &Value) -> Outcome<String> {
    require_string(Some(value), "link", GITHUB_LINK_LIMIT)
}

/// `parseInstallMarketplaceAgent`.
pub fn marketplace_installation(value: &Value) -> Outcome<marketplace::contract::Installation> {
    marketplace::contract::parse_installation(Some(value)).map_err(refused)
}

/// `parseInstallAgentTemplate`.
pub fn template_installation(value: &Value) -> Outcome<templates::contract::Installation> {
    templates::contract::parse_installation(Some(value)).map_err(refused)
}

/// `parsePublishAgentTemplate`.
pub fn template_publication(value: &Value) -> Outcome<templates::contract::Publication> {
    templates::contract::parse_publication(Some(value)).map_err(refused)
}

/// `addedAgent({ agent })`.
fn added_agent(result: &Value) -> Value {
    json!({ "id": result["agent"]["id"], "name": result["agent"]["name"] })
}

impl Prefs {
    /// `skills.listInstalled(agentId)`.
    pub(super) fn list_agent_skills(&self, agent_id: &str) -> Outcome<Value> {
        Ok(Value::Array(wait(self.services.skills().list_installed(agent_id))?))
    }

    /// `skills.install(input)`.
    pub(super) fn install_agent_skill(&self, input: Value) -> Outcome<Value> {
        Ok(wait(self.services.skills().install(input))?)
    }

    /// `skills.uninstall(input)`.
    pub(super) fn uninstall_agent_skill(&self, input: Value) -> Outcome<Value> {
        wait(self.services.skills().uninstall_input(input))?;
        Ok(Value::Null)
    }

    /// `skills.setEnabled(input)`.
    pub(super) fn set_agent_skill_enabled(&self, input: Value) -> Outcome<Value> {
        Ok(wait(self.services.skills().set_enabled(input))?)
    }

    /// `skills.readGithub(link)`.
    pub(super) fn read_github_skills(&self, link: &str) -> Outcome<Value> {
        Ok(wait(self.services.skills().read_github(link))?)
    }

    /// `addedAgent(await marketplaceAgents.install(input))`.
    pub(super) fn add_marketplace_agent(&self, input: &marketplace::contract::Installation) -> Outcome<Value> {
        Ok(added_agent(&wait(marketplace::install(&self.services, input))?))
    }

    /// `addedAgent(await agentTemplates.install(input))`.
    pub(super) fn add_template_agent(&self, input: &templates::contract::Installation) -> Outcome<Value> {
        Ok(added_agent(&wait(templates::install(&self.services, input))?))
    }

    /// `agentTemplates.preview(agentId)`.
    pub(super) fn preview_agent_template(&self, agent_id: &str) -> Outcome<Value> {
        Ok(wait(templates::preview(&self.services, agent_id))?)
    }

    /// `agentTemplates.publish(input)`.
    pub(super) fn publish_agent_template(&self, input: &templates::contract::Publication) -> Outcome<Value> {
        Ok(wait(templates::publish(&self.services, input))?)
    }

    /// `agentTemplates.unpublish(agentId)`.
    pub(super) fn unpublish_agent_template(&self, agent_id: &str) -> Outcome<Value> {
        wait(templates::unpublish(&self.services, agent_id))?;
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skill_inputs_decode_as_in_app_inputs() {
        assert_eq!(
            install_skill(&json!({ "agentId": "a1", "skillId": "s", "replaceModified": 1, "x": 1 })).unwrap(),
            json!({ "agentId": "a1", "skillId": "s" })
        );
        assert_eq!(
            install_skill(&json!({ "agentId": "a1", "skillId": "s", "versionId": "v", "replaceModified": true }))
                .unwrap(),
            json!({ "agentId": "a1", "skillId": "s", "versionId": "v", "replaceModified": true })
        );
        assert_eq!(
            install_skill(&json!({ "agentId": "a1", "skillId": " " })).unwrap_err().message,
            "skillId is required."
        );
        assert_eq!(install_skill(&json!([])).unwrap_err().message, "Invalid skill installation.");
        assert_eq!(uninstall_skill(&json!(null)).unwrap_err().message, "Invalid skill removal.");
        assert_eq!(
            set_skill_enabled(&json!({ "agentId": "a1", "skillId": "s", "enabled": "yes" })).unwrap_err().message,
            "enabled must be a boolean."
        );
        assert_eq!(set_skill_enabled(&json!({ "skillId": "s" })).unwrap_err().message, "Invalid skill enablement.");
        assert_eq!(github_link(&json!("x".repeat(2049))).unwrap_err().message, "link is too long.");
    }
}
