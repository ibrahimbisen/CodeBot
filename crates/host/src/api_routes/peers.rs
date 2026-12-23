use std::sync::Arc;

use codebot_team::error::HttpError;
use codebot_team::auth::TeamRole;
use serde_json::{Value, json};

use super::agent_view::AgentView;
use super::agents::TeamAgentApi;
use super::{RouteAnswer, RouteRequest};
use crate::texts::text;

pub const CAPABILITY: &str = "peer-agents-v1";
const AGENTS: &str = "/v1/peer/agents";
const MESSAGES: &str = "/v1/peer/messages";
const OUTBOX: &str = "/v1/peer/outbox";
const ACKNOWLEDGE: &str = "/v1/peer/ack";
const SETTING: &str = "/v1/admin/host/peer-messages";
const SETTING_UPDATE: &str = "/v1/admin/host/peer-messages/update";
const OTHER_AGENTS: &str = "/v1/admin/host/peer-agents";

fn listed(view: &AgentView, id: &str) -> bool {
    view.listed.contains(id) && !view.hidden.contains(id)
}

pub async fn route_peers(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let channel = match (request.method, request.path) {
        ("GET", AGENTS) => "agent:peer-directory",
        ("POST", MESSAGES) => "agent:peer-receive",
        ("GET", OUTBOX) => "agent:peer-outbox",
        ("POST", ACKNOWLEDGE) => "agent:peer-ack",
        ("POST", SETTING) => "agent:get-peer-messages",
        ("POST", SETTING_UPDATE) => "agent:set-peer-messages",
        ("POST", OTHER_AGENTS) => "agent:list-peer-agents",
        _ => return Ok(None),
    };
    if request.member.role != TeamRole::Owner {
        return Err(HttpError::new(403, text("error.team.peerOwnerOnly")));
    }
    let Some(agents) = agents.filter(|_| request.has(CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.peerMessagesUnsupported")));
    };
    let payload = match request.path {
        AGENTS => Value::Null,
        OUTBOX => {
            let origin = request.query.iter().find(|(key, _)| key == "hostId").map(|(_, value)| value.as_str());
            json!({ "hostId": origin })
        }
        _ => Value::Object(request.body()?),
    };
    if request.path == MESSAGES {
        let recipient = payload.pointer("/message/recipientAgentId").and_then(Value::as_str);
        if recipient.is_some_and(|id| !listed(view, id)) {
            return Ok(Some(RouteAnswer::Json(200, json!({ "status": "refused", "reason": "unknownAgent" }))));
        }
    }
    let mut answer = agents.call(channel, payload).await.map_err(super::ServiceFailure::into_http)?;
    if request.path == AGENTS
        && let Some(found) = answer.get_mut("agents").and_then(Value::as_array_mut)
    {
        found.retain(|agent| agent.get("id").and_then(Value::as_str).is_some_and(|id| listed(view, id)));
    }
    Ok(Some(RouteAnswer::Json(200, answer)))
}
