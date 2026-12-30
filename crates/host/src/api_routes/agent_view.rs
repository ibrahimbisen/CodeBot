//! What a peer may see and use of the host's agents (owner SRV2): `listAgents`, `agentLevel`, `hiddenAgentIds` and
//! `requireAgentLevel` of `team-api-server.ts` / `team-api/request-helpers.ts`. The route groups of agents, channels
//! and workflows read one [`AgentView`] per request.
//!
//! The agents and the access store come from the app ([`TeamAgents`]). Without the access store (`options.agentAccess`
//! absent) every agent is `manage` and none is blocked, as in TS.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use codebot_host_admin::access::{Change, Levels, SetFailure};
use codebot_host_admin::project_shares::Scope;
use codebot_team::auth::{TeamRole, can_administer_server};
use codebot_team::error::HttpError;
use codebot_team::ipc::AGENT_PROVIDERS;
use codebot_team::v4_adapter::ResponseOptions;
use codebot_team::webrtc_adapter::{HttpCodecOptions, team_http_codec};
use serde_json::{Map, Value, json};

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
    /// The app keeps the roles of the agents, so `agent-access-v1` is served.
    fn keeps_roles(&self) -> bool {
        false
    }
    /// `agentAccess.levels(serverId)`; `None` without a server id.
    fn roles(&self) -> Option<Levels> {
        None
    }
    /// `agentAccess.set(serverId, change, shown, existing, memberAuditName(member))`.
    async fn set_roles(&self, _: Change, _shown: Vec<String>, _existing: Vec<String>, _actor: Value) -> Result<(), SetFailure> {
        Err(SetFailure::Stale)
    }
    /// `agentAccess.claimAgents(serverId, agentIds, memberId)`: a failure is logged, as in TS.
    fn claim(&self, _member_id: &str, _agent_ids: &[String]) {}
    fn can_claim(&self) -> bool {
        true
    }
    /// Which chats of the agent the member reads (`effectiveAccess`). Only the answer `Scoped` changes what the host
    /// does: the agent is then hidden on every route and event that has no row in the scope rules.
    fn scope(&self, _member_id: &str, _role: &str, _agent_id: &str) -> Scope {
        Scope::Full
    }
    /// The task of a thread of the agent, when the host can tell (the database); `None` for the main chat and for a
    /// thread that it does not know.
    fn task_of_thread(&self, _agent_id: &str, _thread_id: &str) -> Option<String> {
        None
    }
    /// The member reads only some chats of at least one agent, or the share file is damaged: an `error` event without an
    /// agent is not sent to this member (its text can name a chat).
    fn limited(&self, _member_id: &str, _role: &str) -> bool {
        false
    }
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
    /// `hiddenAgentIds(protocol, capabilities, member)`. It holds the agents of a limited member too, except the ones
    /// that the rule row of the request opens.
    pub hidden: HashSet<String>,
    /// The agents of which the member reads only some chats, with the chats. Empty for an admin.
    pub scoped: HashMap<String, Scope>,
    /// The client sent `project-sharing-v1`: it can handle a closed chat.
    pub sharing_capability: bool,
    member_id: String,
    role: String,
    port: Option<Arc<dyn TeamAgents>>,
}

const DEFAULT_ACCOUNT: &str = "default";

fn account_of(choice: &Value) -> String {
    choice["providerAccountId"].as_str().filter(|account| !account.is_empty()).unwrap_or(DEFAULT_ACCOUNT).to_string()
}

pub(super) fn role_name(role: TeamRole) -> &'static str {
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
        let scoped = match port {
            Some(port) if !admin => agents
                .iter()
                .filter_map(|agent| agent["id"].as_str())
                .filter_map(|id| {
                    let scope = port.scope(&request.member.id, role_name(request.member.role), id);
                    scope.is_scoped().then(|| (id.to_string(), scope))
                })
                .collect(),
            _ => HashMap::new(),
        };
        let mut view = Self {
            admin,
            agents,
            listed,
            hidden: HashSet::new(),
            scoped,
            sharing_capability: request.has(super::projects::SHARING_CAPABILITY),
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
        // The agents of a limited member are hidden, except the ones that the rule row of the request opens.
        let opened = super::scope_gate::opened(request, &self.scoped);
        hidden.extend(self.scoped.keys().filter(|id| !opened.contains(*id)).cloned());
        hidden
    }

    /// `context.agentLevel(agentId)`: `"manage"` without the access store. A client that cannot handle a closed chat
    /// has no level on an agent of which it reads only some chats.
    pub fn level(&self, agent_id: &str) -> String {
        if !self.sharing_capability && self.scoped.contains_key(agent_id) {
            return "none".to_string();
        }
        match &self.port {
            Some(port) if port.has_access() => port.level(&self.member_id, &self.role, agent_id),
            _ => "manage".to_string(),
        }
    }

    pub fn made(&self, agent_id: &str) -> bool {
        self.admin || self.port.as_ref().is_none_or(|port| port.made(&self.member_id, agent_id))
    }

    pub fn require_account_choice(&self, agent_id: &str, runtime: &Value, also: Option<&Value>) -> Result<(), HttpError> {
        if self.made(agent_id) || runtime.get("providerAccountId").is_none() {
            return Ok(());
        }
        let agent = self.agents.iter().find(|agent| agent["id"].as_str() == Some(agent_id)).unwrap_or(&Value::Null);
        let account = account_of(runtime);
        let known = if runtime["provider"] == agent["provider"] {
            account == account_of(agent) || also.is_some_and(|also| account == account_of(also))
        } else {
            account == DEFAULT_ACCOUNT
        };
        if known { Ok(()) } else { Err(HttpError::new(403, text("error.team.adminRequired"))) }
    }

    pub fn require_update_accounts(&self, agent_id: &str, body: &Map<String, Value>) -> Result<(), HttpError> {
        let agent = self.agents.iter().find(|agent| agent["id"].as_str() == Some(agent_id)).unwrap_or(&Value::Null);
        if let Some(account) = body.get("providerAccountId") {
            let provider = body.get("provider").unwrap_or(&agent["provider"]);
            self.require_account_choice(agent_id, &json!({ "provider": provider, "providerAccountId": account }), None)?;
        }
        let stored = agent["backupModels"].as_array().map(Vec::as_slice).unwrap_or_default();
        let same = |backup: &Value, kept: &Value| kept["provider"] == backup["provider"] && account_of(kept) == account_of(backup);
        for backup in body.get("backupModels").and_then(Value::as_array).into_iter().flatten() {
            if !stored.iter().any(|kept| same(backup, kept)) {
                self.require_account_choice(agent_id, backup, None)?;
            }
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Port(bool);

    #[async_trait]
    impl TeamAgents for Port {
        async fn list_agents(&self) -> Vec<Value> {
            Vec::new()
        }
        fn has_access(&self) -> bool {
            true
        }
        fn level(&self, _: &str, _: &str, _: &str) -> String {
            "manage".into()
        }
        fn made(&self, _: &str, _: &str) -> bool {
            self.0
        }
    }

    fn view(admin: bool, made: bool) -> AgentView {
        AgentView {
            admin,
            agents: vec![json!({ "id": "a", "provider": "codex", "providerAccountId": "first" })],
            listed: HashSet::from(["a".to_string()]),
            hidden: HashSet::new(),
            scoped: HashMap::new(),
            sharing_capability: false,
            member_id: "m".into(),
            role: "member".into(),
            port: Some(Arc::new(Port(made))),
        }
    }

    #[test]
    fn a_member_keeps_the_account_of_an_agent_that_somebody_else_made() {
        let runtime = |provider: &str, account: &str| json!({ "provider": provider, "model": "m", "reasoningEffort": "high", "providerAccountId": account });
        let refused = |view: AgentView, runtime: Value, also: Option<Value>| view.require_account_choice("a", &runtime, also.as_ref()).is_err();
        assert!(refused(view(false, false), runtime("codex", "second"), None));
        assert!(refused(view(false, false), runtime("codex", "default"), None));
        assert!(refused(view(false, false), runtime("claude", "first"), None));
        assert!(!refused(view(false, false), runtime("codex", "first"), None));
        assert!(!refused(view(false, false), runtime("claude", "default"), None));
        assert!(!refused(view(false, false), runtime("codex", "second"), Some(runtime("codex", "second"))));
        assert!(!refused(view(false, false), json!({ "provider": "codex", "model": "m", "reasoningEffort": "high" }), None));
        assert!(!refused(view(false, true), runtime("codex", "second"), None));
        assert!(!refused(view(true, false), runtime("codex", "second"), None));
    }

    #[test]
    fn a_change_of_an_agent_that_somebody_else_made_keeps_its_accounts() {
        let refused = |made: bool, body: Value| {
            let mut view = view(false, made);
            view.agents[0]["backupModels"] = json!([{ "provider": "claude", "model": "m", "providerAccountId": "backup" }]);
            view.require_update_accounts("a", body.as_object().unwrap()).is_err()
        };
        for (body, expected) in [
            (json!({ "name": "New" }), false),
            (json!({ "providerAccountId": "first" }), false),
            (json!({ "providerAccountId": "second" }), true),
            (json!({ "provider": "claude", "providerAccountId": "first" }), true),
            (json!({ "backupModels": [] }), false),
            (json!({ "backupModels": [{ "provider": "claude", "model": "other", "providerAccountId": "backup" }] }), false),
            (json!({ "backupModels": [{ "provider": "claude", "model": "m", "providerAccountId": "second" }] }), true),
            (json!({ "backupModels": [{ "provider": "claude", "model": "m", "providerAccountId": null }] }), false),
        ] {
            assert_eq!(refused(false, body.clone()), expected, "{body}");
            assert!(!refused(true, body.clone()), "{body}");
        }
    }
}
