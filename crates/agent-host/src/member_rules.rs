use crate::host::AgentHost;
use crate::tools::env::{Res, ToolEnv};
use codebot_runtime::tools::ToolError;
use serde_json::Value;
use std::sync::Arc;

pub const UNKNOWN_OWNER: &str = "unknown-owner:";

const SIGNED_OUT_PERSON: &str = "local";
const PERSON_AT_THIS_APP: &str = "local-user:";

pub fn is_person_at_this_app(person_id: &str) -> bool {
    person_id == SIGNED_OUT_PERSON || person_id.starts_with(PERSON_AT_THIS_APP)
}

pub trait MemberRules: Send + Sync {
    fn member_of_agent(&self, agent_id: &str) -> Option<String>;
    fn member_of_mcp_server(&self, mcp_server_id: &str) -> Option<String>;
    fn is_member(&self, person_id: &str) -> bool;
    fn is_current_member(&self, person_id: &str) -> bool {
        self.is_member(person_id)
    }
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
        !is_person_at_this_app(person_id) && self.member_rules().is_some_and(|rules| rules.is_member(person_id))
    }

    pub fn is_current_member(&self, person_id: &str) -> bool {
        if person_id.starts_with(UNKNOWN_OWNER) {
            return true;
        }
        self.is_member(person_id) && self.member_rules().is_some_and(|rules| rules.is_current_member(person_id))
    }

    pub fn has_smaller_rights(&self, person_id: &str) -> bool {
        if is_person_at_this_app(person_id) {
            return false;
        }
        if let Some(agent_id) = person_id.strip_prefix(UNKNOWN_OWNER) {
            return self.member_of_agent(agent_id).is_some();
        }
        match self.member_rules() {
            Some(rules) => rules.is_member(person_id),
            None => {
                let host = self.services().host();
                host.channel_person_is_remote(person_id) && !host.person_can_administer(person_id)
            }
        }
    }

    pub fn claim_agent_for_member(&self, agent_id: &str, member_id: &str) -> Result<(), String> {
        self.member_rules().map_or(Ok(()), |rules| rules.claim_agent(agent_id, member_id))
    }
}

pub(crate) fn member_behind_turn(host: &Arc<AgentHost>, env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Option<String>> {
    if let Some(member) = host.member_of_agent(agent_id) {
        return Ok(Some(member));
    }
    Ok(members_who_limit_turn(host, env, agent_id, turn_id)?.into_iter().next())
}

pub(crate) fn members_behind_turn(host: &Arc<AgentHost>, env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    let mut people = people_behind_turn(host, env, agent_id, turn_id)?;
    people.retain(|person| host.is_member(person));
    Ok(people)
}

pub(crate) fn members_who_limit_turn(host: &Arc<AgentHost>, env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    let mut people = people_behind_deliveries(host, env, &env.asking_deliveries(agent_id, turn_id)?)?;
    people.retain(|person| host.is_member(person));
    Ok(people)
}

pub(crate) fn people_behind_turn(host: &Arc<AgentHost>, env: &dyn ToolEnv, agent_id: &str, turn_id: &str) -> Res<Vec<String>> {
    people_behind_deliveries(host, env, &env.origin_deliveries(agent_id, turn_id)?)
}

pub(crate) fn people_behind_deliveries(host: &Arc<AgentHost>, env: &dyn ToolEnv, deliveries: &[Value]) -> Res<Vec<String>> {
    let mut found: Vec<String> = Vec::new();
    for context in deliveries {
        let text = |path: &str| context.pointer(path).and_then(Value::as_str).unwrap_or_default();
        let sender_agent = Some(text("/delivery/sender/agentId")).filter(|_| text("/delivery/sender/kind") == "agent");
        let mut people = if text("/delivery/sender/kind") == "routine" {
            env.requester_ids(text("/delivery/messageId"))?
        } else {
            people_behind_message(host, env, text("/delivery/messageId"), sender_agent)?
        };
        if people.is_empty() {
            people = crate::channels::askers::askers(host, text("/delivery/id")).map_err(|error| ToolError::Failed(error.message))?;
        }
        for person in people {
            if !found.contains(&person) {
                found.push(person);
            }
        }
    }
    Ok(found)
}

fn people_behind_message(host: &Arc<AgentHost>, env: &dyn ToolEnv, message_id: &str, sender_agent: Option<&str>) -> Res<Vec<String>> {
    if let Some(agent_id) = sender_agent {
        let mut people = env.requester_ids(message_id)?;
        people.extend(host.member_of_agent(agent_id));
        return Ok(people);
    }
    let sender = env.sender_member(message_id)?;
    Ok(sender.as_ref().and_then(|member| member.get("id")).and_then(Value::as_str).map(str::to_string).into_iter().collect())
}

pub(crate) fn sent_by(host: &Arc<AgentHost>, env: &dyn ToolEnv, message_id: &str, person_id: &str) -> bool {
    let sent = people_behind_message(host, env, message_id, None).unwrap_or_default();
    sent.iter().any(|person| person == person_id) || env.requester_ids(message_id).is_ok_and(|people| people.iter().any(|person| person == person_id))
}
