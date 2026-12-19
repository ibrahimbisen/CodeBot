use crate::host::AgentHost;
use crate::tools::env::{Res, ToolEnv};
use serde_json::Value;
use std::sync::Arc;

pub trait MemberRules: Send + Sync {
    fn member_of_agent(&self, agent_id: &str) -> Option<String>;
    fn member_of_mcp_server(&self, mcp_server_id: &str) -> Option<String>;
    fn is_member(&self, person_id: &str) -> bool;
    fn mcp_server_lists_agent(&self, mcp_server_id: &str, agent_id: &str) -> bool;
    fn claim_agent(&self, agent_id: &str, member_id: &str) -> Result<(), String>;
}

impl AgentHost {
    pub fn member_of_agent(&self, agent_id: &str) -> Option<String> {
        self.member_rules().and_then(|rules| rules.member_of_agent(agent_id))
    }

    pub fn member_of_mcp_server(&self, mcp_server_id: &str) -> Option<String> {
        self.member_rules().and_then(|rules| rules.member_of_mcp_server(mcp_server_id))
    }

    pub fn is_member(&self, person_id: &str) -> bool {
        self.member_rules().is_some_and(|rules| rules.is_member(person_id))
    }

    pub fn claim_agent_for_member(&self, agent_id: &str, member_id: &str) -> Result<(), String> {
        self.member_rules().map_or(Ok(()), |rules| rules.claim_agent(agent_id, member_id))
    }
}

pub(crate) fn member_behind_turn(host: &Arc<AgentHost>, env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Option<String>> {
    if let Some(member) = host.member_of_agent(agent_id) {
        return Ok(Some(member));
    }
    for context in env.find_deliveries_by_turn(agent_id, turn_id)? {
        let text = |path: &str| context.pointer(path).and_then(Value::as_str).unwrap_or_default();
        let message_id = text("/delivery/messageId");
        if text("/delivery/sender/kind") == "agent" {
            if let Some(member) = host.member_of_agent(text("/delivery/sender/agentId")) {
                return Ok(Some(member));
            }
            if let Some(member) = env.requester_ids(message_id)?.into_iter().find(|id| host.is_member(id)) {
                return Ok(Some(member));
            }
            continue;
        }
        let sender = env.sender_member(message_id)?;
        let person = sender.as_ref().and_then(|member| member.get("id")).and_then(Value::as_str);
        if let Some(person) = person.filter(|person| host.is_member(person)) {
            return Ok(Some(person.to_string()));
        }
    }
    Ok(None)
}
