//! Who may use which agent of the server, for a client on another computer (`route-agent-access.ts`): each member reads
//! the own levels, and the owner and the admins also read and change the roles. An agent that the caller does not see
//! is not in the answer, and a change of the caller keeps the levels of that agent.
use std::sync::Arc;

use codebot_host_admin::access::{self, Levels, SetFailure};
use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::agent_view::{AgentView, TeamAgents, require_admin, role_name};
use super::{RouteAnswer, RouteRequest, RouteServices, ServiceFailure};
use crate::texts::text;

pub const CAPABILITY: &str = "agent-access-v1";
const READ: &str = "/v1/agent-access";
const SET: &str = "/v1/agent-access/set";

pub async fn route_agent_access(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgents>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || ![READ, SET].contains(&request.path) {
        return Ok(None);
    }
    let unsupported = || HttpError::new(400, text("error.team.agentAccessUnsupported"));
    let agents = agents.filter(|agents| agents.keeps_roles() && request.has(CAPABILITY)).ok_or_else(unsupported)?;
    let existing: Vec<String> = view.agents.iter().filter_map(|agent| agent["id"].as_str().map(str::to_owned)).collect();
    let shown: Vec<String> = existing.iter().filter(|id| !view.hidden.contains(*id)).cloned().collect();
    let body = Value::Object(request.body()?);
    if request.path == SET {
        require_admin(request)?;
        let change = access::parse_change(&body).map_err(|_| HttpError::new(400, "Invalid agent access change."))?;
        let actor = crate::service::audit_name(request.member);
        agents.set_roles(change, shown.clone(), existing, actor).await.map_err(|failure| match failure {
            SetFailure::Stale => HttpError::new(409, text("error.team.agentAccessStale")),
            SetFailure::Failed(failure) => ServiceFailure::Failed(failure.message).into_http(),
        })?;
    }
    let roles = agents.roles().ok_or_else(unsupported)?;
    let mut answer = access::snapshot(&roles, &request.member.id, role_name(request.member.role), &shown);
    // A share of a project gives a level too, so the levels are those that the other routes ask for.
    let levels = shown.iter().map(|id| (id.clone(), view.level(id))).filter(|(_, level)| level != "none");
    answer["mine"] = Value::Object(levels.map(|(id, level)| (id, json!(level))).collect::<Map<_, _>>());
    Ok(Some(RouteAnswer::Json(200, answer)))
}

impl RouteServices {
    /// `agent-access-changed` with the revision of the roles, for the clients with [`CAPABILITY`].
    pub fn access_event(&self) -> Option<Value> {
        let agents = self.agents.get().filter(|agents| agents.keeps_roles())?;
        let revision = match agents.roles()? {
            Levels::Open(state) => state.revision,
            Levels::Closed => 0,
        };
        Some(json!({ "type": "agent-access-changed", "revision": revision }))
    }
}
