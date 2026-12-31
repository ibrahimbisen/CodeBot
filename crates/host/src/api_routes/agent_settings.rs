use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Map, Value};

use super::agent_view::{AgentView, require_admin};
use super::app_calls::TeamAppCalls;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::text;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Members,
    Admins,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Payload {
    AgentId,
    Body,
    Nothing,
}

#[derive(Clone, Copy)]
enum Agent {
    None,
    Visible,
    Listed,
}

struct Route {
    path: &'static str,
    capability: &'static str,
    channel: &'static str,
    access: Access,
    payload: Payload,
    agent: Agent,
    unsupported: &'static str,
}

const AGENT_SETTINGS_UNSUPPORTED: &str = "error.team.agentSettingsUnsupported";

const fn admin_agent(path: &'static str, capability: &'static str, channel: &'static str, payload: Payload) -> Route {
    Route { path, capability, channel, access: Access::Admins, payload, agent: Agent::Visible, unsupported: AGENT_SETTINGS_UNSUPPORTED }
}

const ROUTES: &[Route] = &[
    admin_agent("/v1/admin/agents/settings", "agent-admin-v1", "agent:admin:get-settings", Payload::AgentId),
    admin_agent("/v1/admin/agents/settings/update", "agent-admin-v1", "agent:admin:update-settings", Payload::Body),
    admin_agent("/v1/admin/agents/host-settings", "agent-host-settings-v1", "agent:admin:get-host-settings", Payload::AgentId),
    admin_agent(
        "/v1/admin/agents/host-settings/update",
        "agent-host-settings-v1",
        "agent:admin:update-host-settings",
        Payload::Body,
    ),
    admin_agent("/v1/admin/agents/backup-models", "agent-backup-models-v1", "agent:admin:get-backup-models", Payload::AgentId),
    admin_agent(
        "/v1/admin/agents/backup-models/update",
        "agent-backup-models-v1",
        "agent:admin:update-backup-models",
        Payload::Body,
    ),
    admin_agent("/v1/admin/agents/new-chat", "agent-new-chat-v1", "agent:admin:get-new-chat", Payload::AgentId),
    admin_agent("/v1/admin/agents/new-chat/update", "agent-new-chat-v1", "agent:admin:update-new-chat", Payload::Body),
    admin_agent("/v1/admin/agents/plan-card", "agent-plan-card-v1", "agent:admin:get-plan-card", Payload::AgentId),
    admin_agent("/v1/admin/agents/plan-card/update", "agent-plan-card-v1", "agent:admin:update-plan-card", Payload::Body),
    admin_agent(
        "/v1/admin/agents/builtin-memory",
        "agent-builtin-memory-v1",
        "agent:admin:get-builtin-memory",
        Payload::AgentId,
    ),
    admin_agent(
        "/v1/admin/agents/builtin-memory/update",
        "agent-builtin-memory-v1",
        "agent:admin:update-builtin-memory",
        Payload::Body,
    ),
    Route {
        path: "/v1/admin/agents/instructions",
        capability: "agent-instructions-v1",
        channel: "agent:instructions:read",
        access: Access::Admins,
        payload: Payload::AgentId,
        agent: Agent::Listed,
        unsupported: "error.team.agentInstructionsUnsupported",
    },
    Route {
        path: "/v1/admin/agents/instructions/save",
        capability: "agent-instructions-v1",
        channel: "agent:instructions:save",
        access: Access::Admins,
        payload: Payload::Body,
        agent: Agent::Listed,
        unsupported: "error.team.agentInstructionsUnsupported",
    },
    Route {
        path: "/v1/host/reply-rule",
        capability: "reply-rule-v1",
        channel: "replies:get-rule",
        access: Access::Members,
        payload: Payload::Nothing,
        agent: Agent::None,
        unsupported: "error.project.replyUnsupported",
    },
    Route {
        path: "/v1/admin/host/reply-rule/update",
        capability: "reply-rule-v1",
        channel: "replies:set-rule",
        access: Access::Admins,
        payload: Payload::Body,
        agent: Agent::None,
        unsupported: "error.project.replyUnsupported",
    },
    Route {
        path: "/v1/host/working-style",
        capability: "working-style-v1",
        channel: "replies:get-working-style",
        access: Access::Members,
        payload: Payload::Nothing,
        agent: Agent::None,
        unsupported: "error.project.workingStyleUnsupported",
    },
    Route {
        path: "/v1/admin/host/working-style/update",
        capability: "working-style-v1",
        channel: "replies:set-working-style",
        access: Access::Admins,
        payload: Payload::Body,
        agent: Agent::None,
        unsupported: "error.project.workingStyleUnsupported",
    },
    Route {
        path: "/v1/host/agent-thread-opening",
        capability: "agent-thread-opening-v1",
        channel: "replies:get-thread-opening",
        access: Access::Members,
        payload: Payload::Nothing,
        agent: Agent::None,
        unsupported: "error.project.threadOpeningUnsupported",
    },
    Route {
        path: "/v1/admin/host/agent-thread-opening/update",
        capability: "agent-thread-opening-v1",
        channel: "replies:set-thread-opening",
        access: Access::Admins,
        payload: Payload::Body,
        agent: Agent::None,
        unsupported: "error.project.threadOpeningUnsupported",
    },
];

pub fn served(app: &dyn TeamAppCalls) -> Vec<&'static str> {
    let mut served: Vec<&'static str> = Vec::new();
    for route in ROUTES {
        if served.contains(&route.capability) {
            continue;
        }
        if ROUTES.iter().filter(|other| other.capability == route.capability).all(|other| app.has(other.channel)) {
            served.push(route.capability);
        }
    }
    served
}

fn agent_id(body: &Map<String, Value>) -> Result<String, HttpError> {
    match body.get("agentId") {
        Some(Value::String(id)) if !id.is_empty() => Ok(id.clone()),
        _ => Err(HttpError::new(400, "Invalid agentId.".to_string())),
    }
}

fn not_found() -> HttpError {
    HttpError::new(404, text("error.team.agentNotFound"))
}

pub async fn route_agent_settings(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(route) = ROUTES.iter().find(|route| route.path == request.path) else {
        return Ok(None);
    };
    let Some(app) = app.filter(|app| served(app.as_ref()).contains(&route.capability) && request.has(route.capability))
    else {
        return Err(HttpError::new(400, text(route.unsupported)));
    };
    if route.access == Access::Admins {
        require_admin(request)?;
    }
    let body = request.body()?;
    if let Some(Value::String(id)) = body.get("agentId")
        && !matches!(route.agent, Agent::None)
        && view.hidden.contains(id)
    {
        return Err(not_found());
    }
    if matches!(route.agent, Agent::Listed) {
        let id = body.get("agentId").and_then(Value::as_str).unwrap_or_default();
        if !view.listed.contains(id) {
            return Err(not_found());
        }
    }
    let payload = match route.payload {
        Payload::AgentId => Value::String(agent_id(&body)?),
        Payload::Body => Value::Object(body),
        Payload::Nothing => Value::Null,
    };
    let answer = app.call(route.channel, payload).await.map_err(|failure| match failure {
        ServiceFailure::Conflict(message) => HttpError::new(409, message),
        ServiceFailure::Input(message) | ServiceFailure::Failed(message) => HttpError::new(400, message),
    })?;
    Ok(Some(RouteAnswer::Json(200, answer)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::BoxFuture;

    struct App(Vec<&'static str>);

    impl TeamAppCalls for App {
        fn call<'a>(&'a self, _: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            Box::pin(async move { Ok(payload) })
        }
        fn has(&self, channel: &str) -> bool {
            self.0.contains(&channel)
        }
        fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>> {
            Box::pin(async { None })
        }
        fn project_call<'a>(
            &'a self,
            _: &'a str,
            _: Value,
            _: Option<String>,
            _: Option<Value>,
        ) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            Box::pin(async { Ok(Value::Null) })
        }
    }

    #[test]
    fn a_capability_is_served_only_when_the_app_answers_all_of_its_channels() {
        let app = App(vec!["replies:get-rule", "replies:set-rule", "replies:get-working-style"]);
        assert_eq!(served(&app), vec!["reply-rule-v1"]);
        let every: Vec<&'static str> = ROUTES.iter().map(|route| route.channel).collect();
        let all = served(&App(every));
        for capability in [
            "agent-admin-v1",
            "agent-host-settings-v1",
            "agent-backup-models-v1",
            "agent-new-chat-v1",
            "agent-plan-card-v1",
            "agent-builtin-memory-v1",
            "agent-instructions-v1",
            "reply-rule-v1",
            "working-style-v1",
            "agent-thread-opening-v1",
        ] {
            assert!(all.contains(&capability), "{capability}");
        }
    }
}
