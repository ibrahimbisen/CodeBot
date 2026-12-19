//! What a peer may see and use of the host's agents (owner SRV2): `listAgents`, `agentLevel`, `hiddenAgentIds` and
//! `requireAgentLevel` of `team-api-server.ts` / `team-api/request-helpers.ts`. The route groups of agents, channels
//! and workflows read one [`AgentView`] per request.
//!
//! The agents and the access store come from the app ([`TeamAgents`]). Without the access store (`options.agentAccess`
//! absent) every agent is `manage` and none is blocked, as in TS.
use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use codebot_team::auth::{TeamRole, can_administer_server};
use codebot_team::error::HttpError;
use codebot_team::ipc::AGENT_PROVIDERS;
use codebot_team::v4_adapter::ResponseOptions;
use codebot_team::webrtc_adapter::{HttpCodecOptions, team_http_codec};
use serde_json::Value;

use super::RouteRequest;
use crate::texts::text;

/// `AGENT_ACCESS_LEVELS`, in rank order.
pub const LEVELS: [&str; 4] = ["none", "view", "chat", "manage"];
/// `TEAM_SEMANTIC_TAGS_CAPABILITY`.
const SEMANTIC_TAGS: &str = "installed-skills";
/// `TEAM_API_ROUTES.agents.all`.
const AGENTS_ROUTE: &str = "/v1/agents";

/// `agentAccessRank(level)`.
pub fn rank(level: &str) -> usize {
    LEVELS.iter().position(|known| *known == level).unwrap_or(0)
}

/// The agents of the host and who may use them (`options.agents.listAgents`, `options.agentAccess`).
#[async_trait]
pub trait TeamAgents: Send + Sync {
    /// `agents.listAgents()`: the `AgentSummary` JSON of each agent.
    async fn list_agents(&self) -> Vec<Value>;
    /// `options.agentAccess` is installed and the team has a server id.
    fn has_access(&self) -> bool;
    /// `agentAccessLevel(access.levels(serverId), member, agentId)`.
    fn level(&self, member_id: &str, role: &str, agent_id: &str) -> String;
    /// `agentAccess.claimAgents(serverId, agentIds, memberId)`: a failure is logged, as in TS.
    fn claim(&self, _member_id: &str, _agent_ids: &[String]) {}
    fn made(&self, member_id: &str, agent_id: &str) -> bool {
        !self.has_access() || self.level(member_id, "member", agent_id) == "manage"
    }
}

/// `FROZEN_PROVIDERS` of `provider-visibility.ts`: the providers a peer of an older protocol knows.
fn frozen_providers(protocol: i64) -> Option<&'static [&'static str]> {
    const V1: &[&str] = &["codex", "claude", "grok"];
    const V4: &[&str] = &["codex", "claude", "grok", "opencode"];
    const V5: &[&str] = &["codex", "claude", "grok", "opencode", "antigravity", "acp"];
    const V6: &[&str] = &["codex", "claude", "grok", "opencode", "antigravity", "acp", "cursor", "cline"];
    const V7: &[&str] = &["codex", "claude", "grok", "opencode", "antigravity", "acp", "cursor", "cline", "pi", "muse"];
    match protocol.clamp(1, 8) {
        1..=3 => Some(V1),
        4 => Some(V4),
        5 => Some(V5),
        6 => Some(V6),
        7 => Some(V7),
        _ => None,
    }
}

/// `isPeerHiddenProvider(value, protocol)`.
pub fn is_peer_hidden_provider(value: Option<&Value>, protocol: i64) -> bool {
    let Some(provider) = value.and_then(Value::as_str) else { return false };
    frozen_providers(protocol).is_some_and(|known| AGENT_PROVIDERS.contains(&provider) && !known.contains(&provider))
}

/// The agents of one request as the peer sees them.
pub struct AgentView {
    /// `canAdministerServer(member.role)`.
    pub admin: bool,
    /// `listAgents()`.
    pub agents: Vec<Value>,
    /// The ids of `listAgents()` (`listed()`).
    pub listed: HashSet<String>,
    /// `hiddenAgentIds(protocol, capabilities, member)`.
    pub hidden: HashSet<String>,
    member_id: String,
    role: String,
    port: Option<Arc<dyn TeamAgents>>,
}

fn role_name(role: TeamRole) -> &'static str {
    match role {
        TeamRole::Owner => "owner",
        TeamRole::Admin => "admin",
        _ => "member",
    }
}

impl AgentView {
    /// Reads the agents once for the request. Without the port there are no agents (`listAgents()` is empty).
    pub async fn new(request: &RouteRequest<'_>, port: Option<&Arc<dyn TeamAgents>>) -> Self {
        let agents = match port {
            Some(port) => port.list_agents().await,
            None => Vec::new(),
        };
        let admin = can_administer_server(Some(request.member.role));
        let listed = agents.iter().filter_map(|agent| agent["id"].as_str().map(str::to_string)).collect();
        let mut view = Self {
            admin,
            agents,
            listed,
            hidden: HashSet::new(),
            member_id: request.member.id.clone(),
            role: role_name(request.member.role).to_string(),
            port: port.cloned(),
        };
        view.hidden = view.hidden_ids(request);
        view
    }

    /// `#hiddenAgentIdsOf(agents, protocol, capabilities, member)`.
    fn hidden_ids(&self, request: &RouteRequest<'_>) -> HashSet<String> {
        let id = |agent: &Value| agent["id"].as_str().unwrap_or_default().to_string();
        let mut hidden: HashSet<String> = self
            .agents
            .iter()
            .filter(|agent| is_peer_hidden_provider(agent.get("provider"), request.protocol))
            .map(id)
            .collect();
        // `#unrepresentableAgentIds`: an agent the peer's codec cannot encode in `GET /v1/agents`.
        let options = HttpCodecOptions {
            agent_create_model: false,
            response: ResponseOptions { preserve_semantic_tags: request.has(SEMANTIC_TAGS), ..ResponseOptions::default() },
        };
        let codec = team_http_codec(Some(request.protocol));
        let shown: Vec<&Value> = self.agents.iter().filter(|agent| !hidden.contains(&id(agent))).collect();
        for agent in shown {
            // A peer without `reasoning-efforts-v1` reads the legacy efforts (`withLegacyReasoningEfforts`, not yet
            // in `codebot_team`; asked of TEAM-PROTO): until then the agent is checked as it is.
            let listed = Value::Array(vec![agent.clone()]);
            if codec.encode_response("GET", AGENTS_ROUTE, 200, &listed, &options).is_err() {
                tracing::warn!(
                    "Team API protocol {} cannot describe agent {}; it is hidden from these clients.",
                    request.protocol,
                    id(agent)
                );
                hidden.insert(id(agent));
            }
        }
        // `#blockedAgentIds(member, agents)`.
        if let Some(port) = &self.port
            && port.has_access()
            && !self.admin
        {
            for agent in &self.agents {
                let agent_id = id(agent);
                if port.level(&self.member_id, &self.role, &agent_id) == "none" {
                    hidden.insert(agent_id);
                }
            }
        }
        hidden
    }

    /// `context.agentLevel(agentId)`: `"manage"` without the access store.
    pub fn level(&self, agent_id: &str) -> String {
        match &self.port {
            Some(port) if port.has_access() => port.level(&self.member_id, &self.role, agent_id),
            _ => "manage".to_string(),
        }
    }

    pub fn made(&self, agent_id: &str) -> bool {
        self.admin || self.port.as_ref().is_none_or(|port| port.made(&self.member_id, agent_id))
    }

    /// `requireAgentLevel(context, agentId, required)`.
    pub fn require_level(&self, agent_id: &str, required: &str) -> Result<(), HttpError> {
        let level = self.level(agent_id);
        if rank(&level) >= rank(required) {
            return Ok(());
        }
        if level == "none" {
            return Err(HttpError::new(404, text("error.team.agentNotFound")));
        }
        let key = if required == "manage" { "error.team.agentManageDenied" } else { "error.team.agentViewOnly" };
        Err(HttpError::new(403, text(key)))
    }
}

/// `requireAdmin(member)`.
pub fn require_admin(request: &RouteRequest<'_>) -> Result<(), HttpError> {
    if can_administer_server(Some(request.member.role)) {
        Ok(())
    } else {
        Err(HttpError::new(403, text("error.team.adminRequired")))
    }
}

impl super::RouteServices {
    /// `agentLevel(member, agentId)` of the server (`HostService.agentVisibleToMembers`): `"manage"` without the access
    /// store.
    pub fn agent_level(&self, member: &codebot_team::store::MemberSummary, agent_id: &str) -> String {
        match self.agents.get() {
            Some(port) if port.has_access() => port.level(&member.id, role_name(member.role), agent_id),
            _ => "manage".to_string(),
        }
    }
}
