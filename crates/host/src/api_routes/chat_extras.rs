//! The chat actions of a client on another computer that are not in the other route groups: new chat
//! (`route-context-reset.ts`), compact (`route-context-compact.ts`), delete the history (`route-chat-history.ts`),
//! delete a message (`route-message-delete.ts`), pinned messages (`route-message-pins.ts`), mark unread from a message
//! (`route-conversation-unread-from.ts`), hidden agents (`route-agent-hidden.ts`), open waits (`route-agent-waits.ts`),
//! the side question (`route-side-question.ts`), the trace step details (`route-replies.ts`) and the background
//! processes (`route-background-processes.ts`).
//!
//! Each route calls the local channel that the window of this computer uses. An agent route needs an agent that the
//! member sees and that the host lists, and the access level of the TS route. A message delete needs `manage` access
//! (an owner or admin for a channel): the local channel does not check the author of the message.
use std::sync::Arc;

use codebot_team::auth::can_administer_server;
use codebot_team::error::HttpError;
use codebot_team::host::string_field;
use serde_json::{Map, Value, json};

use super::agent_view::{AgentView, require_admin};
use super::agents::{Caller, TeamAgentApi, require_listed};
use super::app_calls::TeamAppCalls;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::text;

pub const CONTEXT_RESET: &str = "context-reset-v1";
pub const CONTEXT_COMPACT: &str = "context-compact-v1";
pub const CHAT_HISTORY: &str = "chat-history-v1";
pub const MESSAGE_DELETE: &str = "message-delete-v1";
pub const MESSAGE_PINS: &str = "message-pins-v1";
pub const UNREAD_FROM: &str = "conversation-unread-from-v1";
pub const AGENT_HIDDEN: &str = "agent-hidden-v1";
pub const AGENT_HIDDEN_WORK: &str = "agent-hidden-work";
pub const AGENT_WAITS: &str = "agent-waits-v1";
pub const SIDE_QUESTION: &str = "side-question-v1";
pub const SIDE_QUESTION_THREADS: &str = "side-question-threads-v1";
pub const TURN_STEP_DETAILS: &str = "turn-step-details-v1";
pub const BACKGROUND_PROCESSES: &str = "background-processes-v1";
pub const AGENT_CHECKER: &str = "agent-checker-v1";
pub const CHAT_REWIND: &str = "chat-rewind-v1";
pub const BACKGROUND_STOP: &str = "agent-background-stop-v1";

/// `AGENT_WELCOME_CAPABILITY`: `POST /v1/agents` keeps the first message of a new agent out of the chat.
const AGENT_WELCOME: &str = "agent-welcome-v1";

/// The capabilities of the agent channels (served with the chat agents).
pub const AGENT_CAPABILITIES: &[&str] = &[
    AGENT_WELCOME,
    CONTEXT_RESET,
    CONTEXT_COMPACT,
    CHAT_HISTORY,
    MESSAGE_DELETE,
    MESSAGE_PINS,
    UNREAD_FROM,
    AGENT_HIDDEN,
    AGENT_HIDDEN_WORK,
    AGENT_WAITS,
    SIDE_QUESTION,
    SIDE_QUESTION_THREADS,
    AGENT_CHECKER,
    CHAT_REWIND,
    BACKGROUND_STOP,
];

/// `AGENT_WAITS_REQUEST_TEXT_LIMIT`.
const WAIT_TEXT_LIMIT: usize = 2_000;
/// `SIDE_QUESTION_TEXT_LIMIT`.
const SIDE_QUESTION_TEXT_LIMIT: usize = 100_000;
/// `BACKGROUND_PROCESSES_LIMIT`, `BACKGROUND_PROCESS_COMMAND_LIMIT`, `BACKGROUND_PROCESS_PORTS_LIMIT`.
const PROCESSES_LIMIT: usize = 200;
const PROCESS_COMMAND_LIMIT: usize = 500;
const PROCESS_PORTS_LIMIT: usize = 64;
/// The default page of `readTaskAround` for a pinned message of a thread.
const PIN_THREAD_LIMIT: i64 = 50;

/// The capabilities of the app channels: the trace step details and the background processes.
pub fn app_capabilities(app: &dyn TeamAppCalls) -> Vec<&'static str> {
    let mut served = Vec::new();
    if app.has("replies:read-turn-steps") {
        served.push(TURN_STEP_DETAILS);
    }
    if app.has("background-processes:list") && app.has("background-processes:stop") {
        served.push(BACKGROUND_PROCESSES);
    }
    served
}

fn unsupported(path: &str) -> Option<(&'static str, &'static str)> {
    Some(match path {
        "/v1/agent-context/clear" => (CONTEXT_RESET, "error.team.contextResetUnsupported"),
        "/v1/agent-context/compact" | "/v1/agent-context/compact-task" => {
            (CONTEXT_COMPACT, "error.team.contextCompactUnsupported")
        }
        "/v1/agent-history/delete" | "/v1/channels/history/delete" => (CHAT_HISTORY, "error.team.historyDeleteUnsupported"),
        "/v1/channels/context/clear" | "/v1/channels/context/compact" => {
            (CHAT_HISTORY, "error.team.channelContextUnsupported")
        }
        "/v1/messages/delete" | "/v1/messages/delete-task" | "/v1/channels/messages/delete" => {
            (MESSAGE_DELETE, "error.team.messageDeleteUnsupported")
        }
        "/v1/message-pins/list" | "/v1/message-pins/set" | "/v1/message-pins/read-thread" => {
            (MESSAGE_PINS, "error.team.messagePinsUnsupported")
        }
        "/v1/conversations/unread-from" => (UNREAD_FROM, "error.team.markUnreadUnsupported"),
        "/v1/hidden-agents" | "/v1/hidden-agents/set" => (AGENT_HIDDEN, "error.team.agentHideUnsupported"),
        "/v1/agent-waits/list" | "/v1/agent-waits/cancel" => (AGENT_WAITS, "error.team.agentWaitsUnsupported"),
        "/v1/side-questions/ask" => (SIDE_QUESTION, "error.team.sideQuestionUnsupported"),
        "/v1/chat-rewind/read" | "/v1/chat-rewind/run" | "/v1/chat-rewind/undo" => {
            (CHAT_REWIND, "error.team.chatRewindUnsupported")
        }
        "/v1/agent-checkers/list" | "/v1/agent-checkers/start" | "/v1/agent-checkers/control" => {
            (AGENT_CHECKER, "error.team.checkerUnsupported")
        }
        "/v1/agent-background/stop" => (BACKGROUND_STOP, "error.team.backgroundProcessesUnsupported"),
        "/v1/agents/turn-step-details" => (TURN_STEP_DETAILS, "error.project.replyUnsupported"),
        "/v1/admin/background-processes/list" | "/v1/admin/background-processes/stop" => {
            (BACKGROUND_PROCESSES, "error.team.backgroundProcessesUnsupported")
        }
        _ => return None,
    })
}

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

fn not_found() -> HttpError {
    HttpError::new(404, text("error.team.agentNotFound"))
}

/// `stringField(body, "agentId")` of an agent that the member sees, that the host lists, at `level` or more.
fn agent_of(body: &Map<String, Value>, view: &AgentView, level: &str) -> Result<String, HttpError> {
    let agent_id = string_field(body, "agentId", false, 128)?;
    if view.hidden.contains(&agent_id) {
        return Err(not_found());
    }
    require_listed(view, &agent_id)?;
    view.require_level(&agent_id, level)?;
    Ok(agent_id)
}

/// `text.slice(0, limit)` of a string field.
fn cut(value: &mut Value, field: &str, limit: usize) {
    if let Some(text) = value.get(field).and_then(Value::as_str) {
        let short = super::js_slice(text, limit);
        value[field] = Value::String(short);
    }
}

/// The refusals of a message deletion keep their status (`runMessageDelete`).
fn delete_refusal(failure: ServiceFailure) -> HttpError {
    let message = match &failure {
        ServiceFailure::Failed(message) | ServiceFailure::Input(message) | ServiceFailure::Conflict(message) => message,
    };
    let refusals = [("error.backend.messageDeleteForbidden", 403), ("error.backend.messageDeleteNotFound", 404), ("error.backend.messageDeleteBusy", 409)];
    match refusals.iter().find(|(key, _)| *message == text(key)) {
        Some((_, status)) => HttpError::new(*status, message.clone()),
        None => http(failure),
    }
}

fn rewind_refusal(failure: ServiceFailure) -> HttpError {
    let message = match &failure {
        ServiceFailure::Failed(message) | ServiceFailure::Input(message) | ServiceFailure::Conflict(message) => message,
    };
    let refusals = [
        ("error.backend.chatRewindForbidden", 403),
        ("error.backend.chatRewindNotFound", 404),
        ("error.backend.chatRewindBusy", 409),
        ("error.backend.chatRewindUndoEnded", 409),
    ];
    match refusals.iter().find(|(key, _)| *message == text(key)) {
        Some((_, status)) => HttpError::new(*status, message.clone()),
        None => http(failure),
    }
}

/// The routes; `None` when no route matches.
pub async fn route_chat_extras(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" {
        return Ok(None);
    }
    let Some((capability, refusal)) = unsupported(path) else { return Ok(None) };
    let refused = || HttpError::new(400, text(refusal));
    if !request.has(capability) {
        return Err(refused());
    }
    if capability == TURN_STEP_DETAILS || capability == BACKGROUND_PROCESSES {
        let Some(app) = app.filter(|app| app_capabilities(app.as_ref()).contains(&capability)) else {
            return Err(refused());
        };
        return route_app(request, app, agents, view).await.map(Some);
    }
    let Some(agents) = agents else { return Err(refused()) };
    let body = request.body()?;
    let caller = Caller::of(request.member);
    let call = |channel: &'static str, payload: Value| async move { agents.call(channel, payload).await.map_err(http) };
    let done = || Ok(Some(RouteAnswer::Json(200, json!({}))));
    match path {
        "/v1/agent-context/clear" => {
            let agent_id = agent_of(&body, view, "chat")?;
            call("agent:clear-context", json!(agent_id)).await?;
            done()
        }
        "/v1/agent-context/compact" => {
            let agent_id = agent_of(&body, view, "chat")?;
            call("agent:compact-context", json!(agent_id)).await?;
            done()
        }
        "/v1/agent-background/stop" => {
            let agent_id = agent_of(&body, view, "manage")?;
            let input = json!({ "agentId": agent_id, "taskIds": body.get("taskIds") });
            call("agent:stop-subagents", input).await?;
            done()
        }
        "/v1/agent-context/compact-task" => {
            let agent_id = agent_of(&body, view, "chat")?;
            let task_id = string_field(&body, "taskId", false, 128)?;
            call("agent:tasks:compact-context", json!({ "agentId": agent_id, "taskId": task_id })).await?;
            done()
        }
        "/v1/agent-history/delete" => {
            let agent_id = agent_of(&body, view, "manage")?;
            call("agent:delete-history", json!(agent_id)).await?;
            done()
        }
        "/v1/messages/delete" | "/v1/messages/delete-task" => {
            // A member deletes their own messages; a member who manages the agent deletes every message.
            let agent_id = agent_of(&body, view, "chat")?;
            let message_id = string_field(&body, "messageId", false, 128)?;
            let delete_any = view.require_level(&agent_id, "manage").is_ok();
            let mut input = json!({ "agentId": agent_id, "messageId": message_id, "deleteAny": delete_any });
            if path == "/v1/messages/delete-task" {
                input["taskId"] = json!(string_field(&body, "taskId", false, 128)?);
            }
            agents.call_as("agent:delete-conversation-message", input, &caller).await.map_err(delete_refusal)?;
            done()
        }
        "/v1/chat-rewind/read" | "/v1/chat-rewind/run" | "/v1/chat-rewind/undo" => {
            let agent_id = agent_of(&body, view, "chat")?;
            let mut input = json!({ "agentId": agent_id, "rewindAny": view.require_level(&agent_id, "manage").is_ok() });
            let (channel, field) = match path {
                "/v1/chat-rewind/read" => ("agent:read-chat-rewind", "messageId"),
                "/v1/chat-rewind/run" => ("agent:rewind-chat", "messageId"),
                _ => ("agent:undo-chat-rewind", "rewindId"),
            };
            if path != "/v1/chat-rewind/read" || body.contains_key(field) {
                input[field] = json!(string_field(&body, field, false, 128)?);
            }
            let answer = agents.call_as(channel, input, &caller).await.map_err(rewind_refusal)?;
            if path == "/v1/chat-rewind/undo" { done() } else { Ok(Some(RouteAnswer::Json(200, answer))) }
        }
        "/v1/channels/context/clear" | "/v1/channels/context/compact" | "/v1/channels/history/delete"
        | "/v1/channels/messages/delete" => {
            let channel_id = string_field(&body, "channelId", false, 128)?;
            if path.starts_with("/v1/channels/context/") {
                super::channels::require_usable_channel(request, Some(agents), view, &channel_id).await?;
            } else {
                super::channels::require_visible_channel(request, Some(agents), view, &channel_id).await?;
            }
            let admin = can_administer_server(Some(request.member.role));
            match path {
                "/v1/channels/context/clear" => {
                    call("agent:channels:clear-context", json!(channel_id)).await?;
                }
                "/v1/channels/context/compact" => {
                    call("agent:channels:compact-context", json!(channel_id)).await?;
                }
                "/v1/channels/history/delete" => {
                    if !admin {
                        return Err(HttpError::new(403, text("error.team.membersCannotDeleteChannelHistory")));
                    }
                    call("agent:channels:delete-history", json!(channel_id)).await?;
                }
                _ => {
                    // A person deletes their own messages; the owner and the admins delete every message.
                    let message_id = string_field(&body, "messageId", false, 128)?;
                    let input = json!({ "channelId": channel_id, "messageId": message_id, "deleteAny": admin });
                    agents.channels("delete-message", input, &caller).await.map_err(delete_refusal)?;
                }
            }
            done()
        }
        "/v1/message-pins/list" => {
            let agent_id = agent_of(&body, view, "chat")?;
            Ok(Some(RouteAnswer::Json(200, call("agent:list-pinned-messages", json!(agent_id)).await?)))
        }
        "/v1/message-pins/set" => {
            let agent_id = agent_of(&body, view, "chat")?;
            let Some(pinned) = body.get("pinned").and_then(Value::as_bool) else {
                return Err(HttpError::new(400, "Invalid pinned."));
            };
            let mut input = json!({
                "agentId": agent_id,
                "messageId": string_field(&body, "messageId", false, 128)?,
                "pinned": pinned,
            });
            if let Some(task_id) = body.get("taskId").and_then(Value::as_str) {
                input["taskId"] = json!(task_id);
            }
            Ok(Some(RouteAnswer::Json(200, call("agent:set-message-pinned", input).await?)))
        }
        "/v1/message-pins/read-thread" => {
            let agent_id = agent_of(&body, view, "chat")?;
            let limit = body.get("limit").and_then(Value::as_i64).unwrap_or(PIN_THREAD_LIMIT).clamp(1, 100);
            let input = json!({
                "agentId": agent_id,
                "taskId": string_field(&body, "taskId", false, 128)?,
                "messageId": string_field(&body, "messageId", false, 128)?,
                "limit": limit,
            });
            let mut part = call("agent:tasks:read-around", input).await?;
            if let Some(conversation) = part.get_mut("conversation").map(Value::take) {
                part["conversation"] = super::markers::conversation_for(conversation, request);
            }
            Ok(Some(RouteAnswer::Json(200, part)))
        }
        "/v1/conversations/unread-from" => {
            let agent_id = agent_of(&body, view, "view")?;
            let from = string_field(&body, "fromMessageId", false, 128)?;
            let input = json!({ "agentId": agent_id, "fromMessageId": from, "exclusions": super::markers::exclusions(request) });
            let state = agents.call_as("agent:mark-conversation-unread", input, &caller).await.map_err(http)?;
            Ok(Some(RouteAnswer::Json(200, state)))
        }
        "/v1/hidden-agents" | "/v1/hidden-agents/set" => {
            let snapshot = if path == "/v1/hidden-agents" {
                call("agent:hidden:list", Value::Null).await?
            } else {
                if !can_administer_server(Some(request.member.role)) {
                    return Err(HttpError::new(403, text("error.team.membersCannotHideAgents")));
                }
                let agent_id = string_field(&body, "agentId", false, 128)?;
                if view.hidden.contains(&agent_id) {
                    return Err(not_found());
                }
                let Some(hidden) = body.get("hidden").and_then(Value::as_bool) else {
                    return Err(HttpError::new(400, "Invalid hidden."));
                };
                call("agent:hidden:set", json!({ "agentId": agent_id, "hidden": hidden })).await?
            };
            let shown: Vec<Value> = snapshot
                .get("agents")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|agent| agent.get("agentId").and_then(Value::as_str).is_none_or(|id| !view.hidden.contains(id)))
                .cloned()
                .collect();
            Ok(Some(RouteAnswer::Json(200, json!({ "agents": shown }))))
        }
        "/v1/agent-waits/list" => {
            let agent_id = agent_of(&body, view, "chat")?;
            let mut snapshot = call("agent:list-waits", json!(agent_id)).await?;
            if let Some(waits) = snapshot.get_mut("waits").and_then(Value::as_array_mut) {
                for wait in waits {
                    cut(wait, "requestText", WAIT_TEXT_LIMIT);
                }
            }
            Ok(Some(RouteAnswer::Json(200, snapshot)))
        }
        "/v1/agent-waits/cancel" => {
            let agent_id = agent_of(&body, view, "chat")?;
            let wait_id = string_field(&body, "waitId", false, 128)?;
            agents
                .call("agent:cancel-wait", json!({ "agentId": agent_id, "waitId": wait_id }))
                .await
                .map_err(|failure| match failure {
                    ServiceFailure::Failed(message) => HttpError::new(409, message),
                    other => http(other),
                })?;
            done()
        }
        "/v1/agent-checkers/list" | "/v1/agent-checkers/start" | "/v1/agent-checkers/control" => {
            let agent_id = agent_of(&body, view, "chat")?;
            let mut input = body.clone();
            input.insert("agentId".into(), json!(agent_id));
            let channel = match path {
                "/v1/agent-checkers/list" => "agent:checker:list",
                "/v1/agent-checkers/start" => "agent:checker:start",
                _ => "agent:checker:control",
            };
            let answer = agents.call_as(channel, Value::Object(input), &caller).await.map_err(http)?;
            Ok(Some(RouteAnswer::Json(200, answer)))
        }
        "/v1/side-questions/ask" => {
            let agent_id = agent_of(&body, view, "chat")?;
            if body.get("taskId").is_some_and(|task| !task.is_null()) && !request.has(SIDE_QUESTION_THREADS) {
                return Err(refused());
            }
            let mut input = body.clone();
            input.insert("agentId".into(), json!(agent_id));
            let answer = agents.call("agent:ask-side-question", Value::Object(input)).await.map_err(|failure| match failure {
                ServiceFailure::Failed(message) if crate::texts::is_fixed_source_text(&message) => {
                    HttpError::new(409, message)
                }
                other => http(other),
            })?;
            let answer = answer.as_str().unwrap_or_default();
            Ok(Some(RouteAnswer::Json(200, json!({ "answer": super::js_slice(answer, SIDE_QUESTION_TEXT_LIMIT) }))))
        }
        _ => Ok(None),
    }
}

/// The routes over the app's channels (not the agent channels): the trace step details and the background processes.
async fn route_app(
    request: &RouteRequest<'_>,
    app: &Arc<dyn TeamAppCalls>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
) -> Result<RouteAnswer, HttpError> {
    let body = request.body()?;
    let call = |channel: &'static str, payload: Value| async move { app.call(channel, payload).await.map_err(http) };
    match request.path {
        "/v1/agents/turn-step-details" => {
            let agent_id = agent_of(&body, view, "view")?;
            let turn_id = string_field(&body, "turnId", false, 128)?;
            if let Some(agents) = agents
                && !super::agents::may_read(agents, "may-read-turn", json!(turn_id), &Caller::of(request.member)).await?
            {
                return Err(not_found());
            }
            let details = call("replies:read-turn-steps", json!({ "agentId": agent_id, "turnId": turn_id })).await?;
            Ok(RouteAnswer::Json(200, details))
        }
        "/v1/admin/background-processes/list" => {
            require_admin(request)?;
            let listed = call("background-processes:list", Value::Null).await?;
            let processes = listed.get("processes").cloned().unwrap_or(listed);
            let Some(processes) = processes.as_array() else {
                return Ok(RouteAnswer::Json(200, json!({ "processes": null })));
            };
            let shown: Vec<Value> = processes
                .iter()
                .take(PROCESSES_LIMIT)
                .map(|program| {
                    let mut program = program.clone();
                    cut(&mut program, "command", PROCESS_COMMAND_LIMIT);
                    if let Some(ports) = program.get_mut("ports").and_then(Value::as_array_mut) {
                        ports.truncate(PROCESS_PORTS_LIMIT);
                    }
                    if program.get("agentId").and_then(Value::as_str).is_some_and(|id| view.hidden.contains(id)) {
                        program["agentId"] = Value::Null;
                    }
                    program
                })
                .collect();
            Ok(RouteAnswer::Json(200, json!({ "processes": shown })))
        }
        _ => {
            require_admin(request)?;
            let id = string_field(&body, "id", false, 128)?;
            call("background-processes:stop", json!(id)).await?;
            Ok(RouteAnswer::Json(200, json!({})))
        }
    }
}
