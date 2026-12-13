use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Value, json};

use super::agent_view::{AgentView, require_admin};
use super::app_calls::TeamAppCalls;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::text;

pub const CAPABILITY: &str = "slash-commands-v1";
pub const CHANNELS: [&str; 3] = ["slash-commands:list", "slash-commands:list-sessions", "slash-commands:resume-session"];

fn channel(path: &str) -> Option<&'static str> {
    match path {
        "/v1/slash-commands/list" => Some(CHANNELS[0]),
        "/v1/slash-commands/sessions" => Some(CHANNELS[1]),
        "/v1/slash-commands/resume" => Some(CHANNELS[2]),
        _ => None,
    }
}

pub fn served(app: &dyn TeamAppCalls) -> bool {
    CHANNELS.iter().all(|channel| app.has(channel))
}

fn agent_of(input: &Value) -> Option<&str> {
    input.get("agentId").and_then(Value::as_str)
}

pub async fn route_slash_commands(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(channel) = channel(request.path) else {
        return Ok(None);
    };
    let Some(app) = app.filter(|app| served(app.as_ref()) && request.has(CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.slash.serverUnsupported")));
    };
    require_admin(request)?;
    let body = request.body()?;
    let input = body.get("input").cloned().unwrap_or(Value::Null);
    if agent_of(&input).is_some_and(|agent| view.hidden.contains(agent)) {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    let payload = if channel == CHANNELS[1] {
        match agent_of(&input) {
            Some(agent) if input.as_object().is_some_and(|object| object.len() == 1) => json!(agent),
            _ => return Err(HttpError::new(400, "Invalid slash command request.".to_string())),
        }
    } else {
        input
    };
    let answer = app.call(channel, payload).await.map_err(|failure| match failure {
        ServiceFailure::Input(message) | ServiceFailure::Failed(message) | ServiceFailure::Conflict(message) => {
            HttpError::new(400, message)
        }
    })?;
    Ok(Some(RouteAnswer::Json(200, answer)))
}
