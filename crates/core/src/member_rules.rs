use crate::agent_groups::mcp_access::McpAccessStore;
use crate::agent_groups::mcp_owners::McpServerOwnersStore;
use crate::channels::Context;
use crate::prefs::Prefs;
use crate::prefs::fail::Outcome;
use codebot_agent_host::member_rules::{MemberRules, UNKNOWN_OWNER};
use codebot_host_admin::access::{AgentAccessStore, AgentOwner, Levels};
use codebot_team::auth::can_administer_server;
use codebot_team::store::SharedTeamStore;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

struct People {
    active: BTreeSet<String>,
    disabled: BTreeSet<String>,
    claimed: BTreeSet<String>,
}

struct Parts {
    agents: Arc<AgentAccessStore>,
    team: SharedTeamStore,
    mcp_owners: Arc<McpServerOwnersStore>,
    mcp_access: Arc<McpAccessStore>,
}

pub mod departed;

pub struct AppMemberRules {
    context: Context,
    parts: OnceLock<Parts>,
}

impl AppMemberRules {
    pub fn new(context: &Context) -> Self {
        Self { context: context.clone(), parts: OnceLock::new() }
    }

    fn parts(&self) -> &Parts {
        self.parts.get_or_init(|| Parts {
            agents: Arc::clone(crate::channels::host_admin::host_admin(&self.context).access()),
            team: crate::channels::host::host_core(&self.context).team_api().store(),
            mcp_owners: crate::channels::host::team_api_routes::mcp_server_owners(&self.context),
            mcp_access: crate::channels::mcp_servers::mcp_access_store(&self.context),
        })
    }

    fn server_id(&self) -> Option<String> {
        self.parts().team.lock().identity().map(|identity| identity.server_id)
    }

    fn has_members(&self) -> bool {
        let members = self.parts().team.lock().list_members();
        members.map_or(true, |members| members.iter().any(|member| !can_administer_server(Some(member.role))))
    }

    pub fn browser_profile(&self, agent_id: &str) -> Outcome<Value> {
        if self.member_of_agent(agent_id).is_some() {
            return Ok(json!({ "kind": "agent" }));
        }
        Prefs::shared(&self.context).agent_browser_profile_of(agent_id)
    }

    fn people(&self) -> Option<People> {
        self.server_id()?;
        let members = self.parts().team.lock().list_members().ok()?;
        if members.is_empty() {
            return None;
        }
        let Levels::Open(state) = self.parts().agents.levels(&self.server_id()?) else { return None };
        let claimed = state.owners.unwrap_or_default().values().filter_map(Value::as_str).map(str::to_owned).collect();
        let active = members.iter().filter(|member| !member.disabled).map(|member| member.id.clone()).collect();
        let disabled = members.iter().filter(|member| member.disabled).map(|member| member.id.clone()).collect();
        Some(People { active, disabled, claimed })
    }

    pub fn agents_of(&self, member_id: &str) -> Vec<String> {
        let Some(server_id) = self.server_id() else { return Vec::new() };
        let Levels::Open(state) = self.parts().agents.levels(&server_id) else { return Vec::new() };
        let owners = state.owners.unwrap_or_default();
        owners.into_iter().filter(|(_, owner)| owner.as_str() == Some(member_id)).map(|(agent, _)| agent).collect()
    }
}

pub fn member_rules(context: &Context) -> Arc<AppMemberRules> {
    context.shared(AppMemberRules::new)
}

impl MemberRules for AppMemberRules {
    fn member_of_agent(&self, agent_id: &str) -> Option<String> {
        match self.parts().agents.owner(&self.server_id()?, agent_id) {
            AgentOwner::Server => None,
            AgentOwner::Member(owner) => Some(owner).filter(|owner| self.is_member(owner)),
            AgentOwner::Unknown => self.has_members().then(|| format!("{UNKNOWN_OWNER}{agent_id}")),
        }
    }

    fn member_of_mcp_server(&self, mcp_server_id: &str) -> Option<String> {
        self.parts().mcp_owners.owner(mcp_server_id).filter(|owner| self.is_member(owner))
    }

    fn is_member(&self, person_id: &str) -> bool {
        if self.context.services.host().person_can_administer(person_id) {
            return false;
        }
        let members = self.parts().team.lock().list_members().unwrap_or_default();
        !members.iter().any(|member| member.id == person_id && !member.disabled && can_administer_server(Some(member.role)))
    }

    fn is_current_member(&self, person_id: &str) -> bool {
        let Ok(members) = self.parts().team.lock().list_members() else { return true };
        members.iter().any(|member| member.id == person_id && !member.disabled && !can_administer_server(Some(member.role)))
    }

    fn mcp_server_lists_agent(&self, mcp_server_id: &str, agent_id: &str) -> bool {
        let agents = self.parts().mcp_access.get(mcp_server_id).agents;
        agents.is_some_and(|agents| agents.iter().any(|agent| agent == agent_id))
    }

    fn claim_agent(&self, agent_id: &str, member_id: &str) -> Result<(), String> {
        let Some(server_id) = self.server_id() else { return Err("This computer is not a server.".to_owned()) };
        self.parts()
            .agents
            .claim_agents(&server_id, &[agent_id.to_owned()], member_id)
            .map_err(|_| "The owner of the new agent did not save.".to_owned())
    }
}

#[cfg(test)]
mod tests;
