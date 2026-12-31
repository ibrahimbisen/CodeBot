//! The routine settings of `route-events.ts`, `route-routine-run-command.ts`, `route-routine-pause-reasons.ts`,
//! `route-routine-run-place.ts` and `route-routines-once.ts`, over the app's channels for the local server.
//!
//! - The events (webhook routines, their secrets, tests, activity and runs) and the shell command of a routine: owners
//!   and admins only, for every owner and agent.
//! - The pause reasons and the run places: each member who sees the agent reads them, without the webhook routines; a
//!   change of a place needs `manage` on the agent.
//! - The routines that run once, as the released routine routes: each member who sees the agent reads them and a change
//!   needs `manage` on it; a member who sees the channel reads and changes those of the channel. An app sends every
//!   routine update here, so a stricter rule would stop the changes of the other routines.
use std::sync::Arc;

use codebot_team::auth::can_administer_server;
use codebot_team::error::HttpError;
use codebot_team::host::string_field;
use serde_json::{Map, Value, json};

use super::agent_view::{AgentView, require_admin};
use super::agents::{Caller, TeamAgentApi, require_listed};
use super::app_calls::TeamAppCalls;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::events::remote::{
    EVENTS_CAPABILITY, ROUTINE_PAUSE_REASONS_CAPABILITY, ROUTINE_RECOVERY_CAPABILITY, ROUTINE_RUN_PLACE_CAPABILITY,
    ROUTINES_ONCE_CAPABILITY, WEBHOOK_AGENT_SECRET_CAPABILITY, WEBHOOK_SENDER_SECRET_CAPABILITY,
    WEBHOOK_TESTS_CAPABILITY, recovery_routes,
};
use crate::texts::text;

/// `ROUTINE_RUN_COMMAND_CAPABILITY`.
const RUN_COMMAND_CAPABILITY: &str = "routine-run-command-v1";
/// `CHANNEL_CHATS_CAPABILITY`.
const CHANNEL_CHATS_CAPABILITY: &str = "channel-chats-v1";
const RUN_COMMAND: &str = "agent:automation-run-command";
const LIST_EVENTS: &str = "events:list-routines";
const SAVE_EVENT: &str = "events:save-routine";
const LIST_RUNS: &str = "events:list-routine-runs";
/// `INPUT_LIMITS.identifier`.
const IDENTIFIER: usize = 128;

/// The names these routes serve, each with the app channels it calls.
const SERVED: &[(&str, &[&str])] = &[
    (
        EVENTS_CAPABILITY,
        &[
            "events:get-status",
            LIST_EVENTS,
            SAVE_EVENT,
            "events:delete-routine",
            "events:test-routine",
            "events:rotate-secret",
            "events:list-activity",
        ],
    ),
    (ROUTINE_RECOVERY_CAPABILITY, &[LIST_EVENTS, SAVE_EVENT, LIST_RUNS]),
    (WEBHOOK_TESTS_CAPABILITY, &["events:send-test-event"]),
    (WEBHOOK_SENDER_SECRET_CAPABILITY, &["events:set-secret"]),
    (WEBHOOK_AGENT_SECRET_CAPABILITY, &["events:give-secret-to-agent"]),
    (RUN_COMMAND_CAPABILITY, &[RUN_COMMAND]),
    (ROUTINE_PAUSE_REASONS_CAPABILITY, &[LIST_EVENTS]),
    (ROUTINE_RUN_PLACE_CAPABILITY, &[LIST_EVENTS, SAVE_EVENT, "agent:update-routine"]),
    (
        ROUTINES_ONCE_CAPABILITY,
        &[
            "agent:list-routines",
            "agent:create-routine",
            "agent:update-routine",
            "agent:channel-routines:list",
            "agent:channel-routines:create",
            "agent:channel-routines:update",
        ],
    ),
];

/// The names whose channels the app answers.
pub fn served(app: &dyn TeamAppCalls) -> Vec<&'static str> {
    SERVED.iter().filter(|(_, channels)| channels.iter().all(|channel| app.has(channel))).map(|(name, _)| *name).collect()
}

/// The capability, the channel and the refusal of a route; `None` when the path is not one of these routes.
fn route_of(path: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let events = "error.backend.eventsUnavailable";
    Some(match path {
        "/v1/admin/events/status" => (EVENTS_CAPABILITY, "events:get-status", events),
        "/v1/admin/events/routines/list" => (EVENTS_CAPABILITY, LIST_EVENTS, events),
        "/v1/admin/events/routines/save" => (EVENTS_CAPABILITY, SAVE_EVENT, events),
        "/v1/admin/events/routines/delete" => (EVENTS_CAPABILITY, "events:delete-routine", events),
        "/v1/admin/events/routines/test" => (EVENTS_CAPABILITY, "events:test-routine", events),
        "/v1/admin/events/routines/rotate-secret" => (EVENTS_CAPABILITY, "events:rotate-secret", events),
        "/v1/admin/events/activity" => (EVENTS_CAPABILITY, "events:list-activity", events),
        recovery_routes::LIST_ROUTINES => (ROUTINE_RECOVERY_CAPABILITY, LIST_EVENTS, events),
        recovery_routes::SAVE_ROUTINE => (ROUTINE_RECOVERY_CAPABILITY, SAVE_EVENT, events),
        recovery_routes::LIST_RUNS => (ROUTINE_RECOVERY_CAPABILITY, LIST_RUNS, events),
        "/v1/admin/events/routines/set-secret" => (WEBHOOK_SENDER_SECRET_CAPABILITY, "events:set-secret", events),
        "/v1/admin/events/routines/give-secret-to-agent" => {
            (WEBHOOK_AGENT_SECRET_CAPABILITY, "events:give-secret-to-agent", events)
        }
        "/v1/admin/webhook-tests/send" => (WEBHOOK_TESTS_CAPABILITY, "events:send-test-event", events),
        "/v1/admin/routines/run-command" => (RUN_COMMAND_CAPABILITY, RUN_COMMAND, "error.team.routineRunCommandUnsupported"),
        "/v1/routine-pause-reasons" => {
            (ROUTINE_PAUSE_REASONS_CAPABILITY, LIST_EVENTS, "error.team.routinePauseReasonsUnsupported")
        }
        "/v1/routine-run-places" | "/v1/routine-run-places/set" => {
            (ROUTINE_RUN_PLACE_CAPABILITY, LIST_EVENTS, "error.team.routineRunPlaceUnsupported")
        }
        "/v1/routines-once/list" => (ROUTINES_ONCE_CAPABILITY, "list", "error.team.routinesOnceUnsupported"),
        "/v1/routines-once/create" => (ROUTINES_ONCE_CAPABILITY, "create", "error.team.routinesOnceUnsupported"),
        "/v1/routines-once/update" => (ROUTINES_ONCE_CAPABILITY, "update", "error.team.routinesOnceUnsupported"),
        _ => return None,
    })
}

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

fn gone() -> HttpError {
    HttpError::new(404, text("error.backend.routineGone"))
}

fn no_agent() -> HttpError {
    HttpError::new(404, text("error.team.agentNotFound"))
}

/// True for a schedule that runs once (`!isReleasedRoutineSchedule(schedule)`).
fn is_once(schedule: Option<&Value>) -> bool {
    schedule.and_then(|schedule| schedule.get("kind")).and_then(Value::as_str) == Some("once")
}

fn runs_once(routine: &Value) -> bool {
    is_once(routine.pointer("/trigger/schedule"))
}

fn is_webhook(routine: &Value) -> bool {
    routine.pointer("/trigger/kind").and_then(Value::as_str) == Some("webhook")
}

fn by_id<'a>(routines: &'a [Value], id: &str) -> Option<&'a Value> {
    routines.iter().find(|routine| routine.get("id").and_then(Value::as_str) == Some(id))
}

/// `stringField(body, "agentId")` of a listed agent that the member sees.
fn seen_agent(body: &Map<String, Value>, view: &AgentView) -> Result<String, HttpError> {
    let agent_id = string_field(body, "agentId", false, IDENTIFIER)?;
    if view.hidden.contains(&agent_id) || view.level(&agent_id) == "none" {
        return Err(no_agent());
    }
    require_listed(view, &agent_id)?;
    Ok(agent_id)
}

/// `{ kind, id }` of the `owner` of a body.
fn owner_of(body: &Map<String, Value>) -> Result<(&str, &str), HttpError> {
    let owner = body.get("owner");
    let field = |name: &str| owner.and_then(|owner| owner.get(name)).and_then(Value::as_str);
    match (field("kind"), field("id")) {
        (Some(kind @ ("agent" | "channel")), Some(id)) => Ok((kind, id)),
        _ => Err(HttpError::new(400, text("error.backend.routineScheduleInvalid"))),
    }
}

async fn list(app: &Arc<dyn TeamAppCalls>, channel: &str, payload: Value) -> Result<Vec<Value>, HttpError> {
    match app.call(channel, payload).await.map_err(http)? {
        Value::Array(routines) => Ok(routines),
        _ => Ok(Vec::new()),
    }
}

/// The routes; `None` when no route matches.
pub async fn route_routines(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let Some((capability, channel, refusal)) = route_of(request.path).filter(|_| request.method == "POST") else {
        return Ok(None);
    };
    let Some(app) = app.filter(|app| request.has(capability) && served(app.as_ref()).contains(&capability)) else {
        return Err(HttpError::new(400, text(refusal)));
    };
    let answer = match capability {
        RUN_COMMAND_CAPABILITY => {
            require_admin(request)?;
            let body = request.body()?;
            let agent_id = seen_agent(&body, view)?;
            let routine_id = string_field(&body, "routineId", false, IDENTIFIER)?;
            let command =
                app.call(channel, json!({ "agentId": agent_id, "routineId": routine_id })).await.map_err(|failure| {
                    let (ServiceFailure::Input(message) | ServiceFailure::Failed(message) | ServiceFailure::Conflict(message)) =
                        failure;
                    HttpError::new(409, message)
                })?;
            RouteAnswer::Json(200, json!({ "command": command }))
        }
        ROUTINE_PAUSE_REASONS_CAPABILITY | ROUTINE_RUN_PLACE_CAPABILITY => run_settings(request, app, view).await?,
        ROUTINES_ONCE_CAPABILITY => once(request, app, agents, view, channel).await?,
        _ => {
            require_admin(request)?;
            events(app, view, channel, request.body()?).await?
        }
    };
    Ok(Some(answer))
}

/// `routeEvents` after its role check: an event channel with the body of the request.
async fn events(
    app: &Arc<dyn TeamAppCalls>,
    view: &AgentView,
    channel: &str,
    body: Map<String, Value>,
) -> Result<RouteAnswer, HttpError> {
    if channel == "events:get-status" {
        return Ok(RouteAnswer::Json(200, app.call(channel, Value::Null).await.map_err(http)?));
    }
    let (kind, owner_id) = owner_of(&body).map_err(|_| HttpError::new(400, text("error.backend.webhookSettingsInvalid")))?;
    if kind == "agent" && view.hidden.contains(owner_id) {
        return Err(no_agent());
    }
    let owner = json!({ "owner": { "kind": kind, "id": owner_id } });
    if channel == LIST_EVENTS {
        let mut routines = list(app, channel, owner).await?;
        routines.retain(|routine| !runs_once(routine));
        return Ok(RouteAnswer::Json(200, Value::Array(routines)));
    }
    if channel == SAVE_EVENT {
        if is_once(body.get("trigger").and_then(|trigger| trigger.get("schedule"))) {
            return Err(HttpError::new(400, text("error.backend.routineScheduleInvalid")));
        }
        if let Some(id) = body.get("id").and_then(Value::as_str) {
            let saved = list(app, LIST_EVENTS, owner).await?;
            if by_id(&saved, id).is_some_and(runs_once) {
                return Err(gone());
            }
        }
    }
    let answer = app.call(channel, Value::Object(body)).await.map_err(http)?;
    Ok(RouteAnswer::Json(200, if answer.is_null() { json!({}) } else { answer }))
}

/// `routeRoutinePauseReasons` and `routeRoutineRunPlace`.
async fn run_settings(
    request: &RouteRequest<'_>,
    app: &Arc<dyn TeamAppCalls>,
    view: &AgentView,
) -> Result<RouteAnswer, HttpError> {
    let body = request.body()?;
    let agent_id = seen_agent(&body, view)?;
    let owner = json!({ "kind": "agent", "id": agent_id });
    let change = request.path == "/v1/routine-run-places/set";
    if change {
        view.require_level(&agent_id, "manage")?;
    }
    let mut routines = list(app, LIST_EVENTS, json!({ "owner": owner })).await?;
    // A webhook routine is only for an owner or admin; a routine that runs once has its own routes.
    let admin = can_administer_server(Some(request.member.role));
    routines.retain(|routine| if is_webhook(routine) { admin } else { !runs_once(routine) });
    let place = |routine: &Value| routine.get("runIn").cloned().unwrap_or_else(|| json!("chat"));
    if request.path == "/v1/routine-pause-reasons" {
        let reasons: Vec<Value> = routines
            .iter()
            .filter_map(|routine| {
                let scheduled_for = routine.pointer("/pausedByRun/scheduledFor")?;
                Some(json!({ "routineId": routine["id"], "scheduledFor": scheduled_for }))
            })
            .collect();
        return Ok(RouteAnswer::Json(200, json!({ "routines": reasons })));
    }
    if !change {
        let places: Vec<Value> =
            routines.iter().map(|routine| json!({ "routineId": routine["id"], "runIn": place(routine) })).collect();
        return Ok(RouteAnswer::Json(200, json!({ "routines": places })));
    }
    let routine_id = string_field(&body, "routineId", false, IDENTIFIER)?;
    let run_in = if body.get("runIn").and_then(Value::as_str) == Some("thread") { "thread" } else { "chat" };
    let current = by_id(&routines, &routine_id).ok_or_else(gone)?;
    if place(current) != run_in {
        if is_webhook(current) {
            let mut input = Map::new();
            for key in ["id", "name", "instruction", "active", "timezone", "limitPolicy", "missedPolicy"] {
                if let Some(value) = current.get(key) {
                    input.insert(key.into(), value.clone());
                }
            }
            let trigger = &current["trigger"];
            input.insert("owner".into(), owner);
            input.insert("runIn".into(), json!(run_in));
            input.insert(
                "trigger".into(),
                json!({ "kind": "webhook", "eventType": trigger["eventType"], "filters": trigger["filters"] }),
            );
            app.call(SAVE_EVENT, Value::Object(input)).await.map_err(http)?;
        } else {
            let input = json!({ "agentId": agent_id, "routineId": routine_id, "runIn": run_in });
            app.call("agent:update-routine", input).await.map_err(http)?;
        }
    }
    Ok(RouteAnswer::Json(200, json!({ "routineId": routine_id, "runIn": run_in })))
}

/// `routeRoutinesOnce`: `action` is `list`, `create` or `update`.
async fn once(
    request: &RouteRequest<'_>,
    app: &Arc<dyn TeamAppCalls>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
    action: &str,
) -> Result<RouteAnswer, HttpError> {
    let body = request.body()?;
    let (kind, owner_id) = owner_of(&body)?;
    let owner_id = owner_id.to_string();
    let agent = kind == "agent";
    if agent {
        if view.hidden.contains(&owner_id) || view.level(&owner_id) == "none" {
            return Err(no_agent());
        }
        require_listed(view, &owner_id)?;
        if action != "list" {
            view.require_level(&owner_id, "manage")?;
        }
    } else {
        if agents.is_none() || !request.has(CHANNEL_CHATS_CAPABILITY) {
            return Err(HttpError::new(400, text("error.team.channelsUnsupported")));
        }
        if action == "list" {
            super::channels::require_visible_channel(request, agents, view, &owner_id).await?;
        } else {
            super::channels::require_managed_channel(request, agents, view, &owner_id).await?;
        }
    }
    let channel = match (agent, action) {
        (true, "list") => "agent:list-routines",
        (true, "create") => "agent:create-routine",
        (true, _) => "agent:update-routine",
        (false, "list") => "agent:channel-routines:list",
        (false, "create") => "agent:channel-routines:create",
        (false, _) => "agent:channel-routines:update",
    };
    if action == "list" {
        let mut routines = list(app, channel, json!(owner_id)).await?;
        routines.retain(runs_once);
        return Ok(RouteAnswer::Json(200, json!({ "routines": routines })));
    }
    let routine_id = body.get("id").cloned();
    let mut input: Map<String, Value> = body.into_iter().filter(|(key, _)| key != "owner" && key != "id").collect();
    input.insert(if agent { "agentId" } else { "channelId" }.into(), json!(owner_id));
    if action == "create" {
        if !is_once(input.get("schedule")) {
            return Err(HttpError::new(400, text("error.backend.routineScheduleInvalid")));
        }
    } else {
        input.insert("routineId".into(), routine_id.unwrap_or(Value::Null));
    }
    let input = Value::Object(input);
    let routine = match agents {
        Some(agents) => agents.call_as(channel, input, &Caller::of(request.member)).await,
        None => app.call(channel, input).await,
    }
    .map_err(http)?;
    Ok(RouteAnswer::Json(if action == "create" { 201 } else { 200 }, json!({ "routine": routine })))
}
