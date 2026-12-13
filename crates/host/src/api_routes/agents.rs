//! The agent routes a phone or a desktop client uses for chats (`route-agents.ts`, `route-agent-conversation.ts`,
//! `route-agent-queue.ts` (read), `route-files.ts` (attachments), `route-pending-approval.ts`,
//! `route-pending-prompts.ts`, `route-phone-feedback.ts`), over the app's agent channels.
//!
//! The Rust host serves them through the same agent channels as the local window ([`TeamAgentApi::call`] with the
//! IPC payload): the agents and their status, usage and models, the sidebar layout, the conversation and its pages,
//! reads, sending a message (with uploaded attachments), reactions, stop, failure acknowledgement, the queue, prompt
//! and approval answers (also the phone feedback approval), pending approvals and prompts, and message search.
//!
//! Known differences from TS (the owner's phone is the first client): the message sender and the reads are the host
//! owner's (`conversationSender`), not the member's; agent access levels are not checked (every member may chat);
//! peer-hidden providers are not filtered; attachment previews and avatars are not served.
use codebot_team::error::HttpError;
use codebot_team::host::{path_identifier, string_field};
use codebot_team::server::HttpResponse;
use serde_json::{Map, Value, json};
use std::sync::Arc;

use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

/// The capabilities these routes serve (each one only when its route answers here).
pub const CAPABILITIES: &[&str] = &[
    "conversation-unread",
    "pending-approval-v1",
    "pending-prompts-v1",
    "phone-feedback-v1",
];

/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;
/// `INPUT_LIMITS.attachmentName`.
const ATTACHMENT_NAME_LIMIT: usize = 255;
/// `INPUT_LIMITS.mimeType`.
const MIME_TYPE_LIMIT: usize = 255;
/// `ATTACHMENT_LIMITS.fileBytes`.
const ATTACHMENT_BYTES_LIMIT: usize = 100 * 1024 * 1024;

/// The app's agent service for the Team API.
pub trait TeamAgentApi: Send + Sync {
    /// Runs the local agent channel `channel` (`agent:*`) with the IPC `payload`.
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// `prepareImportedAttachments([], [{ name, mimeType, bytes }])`: the draft.
    fn prepare_attachment(&self, name: String, mime_type: String, bytes: Vec<u8>)
    -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `discardDraftAttachment(id)`.
    fn discard_attachment(&self, id: String) -> BoxFuture<'_, Result<(), ServiceFailure>>;
    /// `mailbox.resolveAttachment(id)`: `{ path, mimeType, name }`.
    fn resolve_attachment(&self, id: String) -> BoxFuture<'_, Result<Option<Value>, ServiceFailure>>;
    /// `respondToApproval({ requestId, decision: "accept" }, { owner, phone })` (phone feedback).
    fn accept_with_phone(&self, request_id: Value, owner: bool, phone: Value)
    -> BoxFuture<'_, Result<(), ServiceFailure>>;
}

fn query<'a>(request: &'a RouteRequest<'_>, name: &str) -> Option<&'a str> {
    request.query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

fn page_limit(request: &RouteRequest<'_>) -> Result<i64, HttpError> {
    match query(request, "limit") {
        None => Ok(50),
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) if (1..=100).contains(&value) => Ok(value),
            _ => Err(HttpError::new(400, "The conversation page limit must be between 1 and 100.")),
        },
    }
}

fn page_anchor(request: &RouteRequest<'_>) -> Result<Value, HttpError> {
    let before = query(request, "before").filter(|value| !value.is_empty());
    let around = query(request, "around").filter(|value| !value.is_empty());
    match (before, around) {
        (Some(_), Some(_)) => Err(HttpError::new(400, "Choose one conversation page anchor.")),
        (Some(cursor), None) => Ok(json!({ "type": "before", "cursor": cursor })),
        (None, Some(message_id)) => Ok(json!({ "type": "around", "messageId": message_id })),
        (None, None) => Ok(json!({ "type": "latest" })),
    }
}

fn request_id(value: Option<&Value>) -> Result<Value, HttpError> {
    match value {
        Some(Value::Number(number)) => Ok(Value::Number(number.clone())),
        Some(Value::String(text)) if !text.is_empty() && text.len() <= 128 => Ok(Value::String(text.clone())),
        _ => Err(HttpError::new(400, "requestId is invalid.")),
    }
}

/// A body field copied when present.
fn copy(target: &mut Map<String, Value>, body: &Map<String, Value>, field: &str) {
    if let Some(value) = body.get(field) {
        target.insert(field.to_string(), value.clone());
    }
}

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

/// The agent routes; `None` when no route matches.
pub async fn route_agents(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let Some(agents) = agents else { return Ok(None) };
    let method = request.method;
    let path = request.path;
    let call = |channel: &'static str, payload: Value| async move { agents.call(channel, payload).await.map_err(http) };

    // Collection routes.
    match (method, path) {
        ("GET", "/v1/agents") => return Ok(Some(RouteAnswer::Json(200, call("agent:list", Value::Null).await?))),
        ("GET", "/v1/agents/status") => {
            return Ok(Some(RouteAnswer::Json(200, call("agent:get-status", Value::Null).await?)));
        }
        ("GET", "/v1/agents/usage") => {
            let mut usage = call("agent:get-usage", Value::Null).await?;
            // `limits.filter((limit) => limit.accountId === undefined)`: the account limits stay on this computer.
            if let Some(limits) = usage.get_mut("limits").and_then(Value::as_array_mut) {
                limits.retain(|limit| limit.get("accountId").is_none());
            }
            return Ok(Some(RouteAnswer::Json(200, usage)));
        }
        ("GET", "/v1/agents/models") => {
            return Ok(Some(RouteAnswer::Json(200, call("agent:list-models", Value::Null).await?)));
        }
        ("GET", "/v1/agents/conversation-reads") => {
            return Ok(Some(RouteAnswer::Json(200, call("agent:list-conversation-reads", Value::Null).await?)));
        }
        ("GET", "/v1/sidebar-layout") => {
            return Ok(Some(RouteAnswer::Json(200, call("agent:get-sidebar-layout", Value::Null).await?)));
        }
        ("POST", "/v1/sidebar-layout/actions") => {
            let body = request.body()?;
            return Ok(Some(RouteAnswer::Json(200, call("agent:mutate-sidebar-layout", Value::Object(body)).await?)));
        }
        ("GET", "/v1/messages/search") => {
            let text_query = query(request, "q").unwrap_or_default();
            if text_query.trim().is_empty() || text_query.len() > MESSAGE_TEXT_LIMIT {
                return Err(HttpError::new(400, text("error.team.searchQueryRequired")));
            }
            let mut input = json!({ "query": text_query, "limit": page_limit(request)? });
            if let Some(agent_id) = query(request, "botId") {
                input["agentId"] = json!(agent_id);
            }
            if let Some(cursor) = query(request, "cursor") {
                input["cursor"] = json!(cursor);
            }
            return Ok(Some(RouteAnswer::Json(200, call("agent:search-conversation-messages", input).await?)));
        }
        ("POST", "/v1/prompts/respond") => {
            let body = request.body()?;
            let input = json!({
                "requestId": request_id(body.get("requestId"))?,
                "answers": body.get("answers").cloned().unwrap_or(Value::Null),
            });
            call("agent:respond-to-prompt", input).await?;
            return Ok(Some(RouteAnswer::Empty(204)));
        }
        ("POST", "/v1/approvals/respond") => {
            let body = request.body()?;
            let decision = match body.get("decision").and_then(Value::as_str) {
                Some(decision @ ("accept" | "decline")) => decision.to_string(),
                _ => return Err(HttpError::new(400, "approval decision is invalid.")),
            };
            let input = json!({ "requestId": request_id(body.get("requestId"))?, "decision": decision });
            call("agent:respond-to-approval", input).await?;
            return Ok(Some(RouteAnswer::Empty(204)));
        }
        ("POST", "/v1/browser-takeovers/respond") => {
            let body = request.body()?;
            let decision = match body.get("decision").and_then(Value::as_str) {
                Some(decision @ ("complete" | "cancel")) => decision.to_string(),
                _ => return Err(HttpError::new(400, "browser takeover decision is invalid.")),
            };
            let input = json!({ "requestId": request_id(body.get("requestId"))?, "decision": decision });
            call("agent:respond-to-browser-takeover", input).await?;
            return Ok(Some(RouteAnswer::Empty(204)));
        }
        ("POST", "/v1/agent-approvals/read") => {
            if !request.has("pending-approval-v1") {
                return Err(HttpError::new(400, text("error.team.pendingApprovalUnsupported")));
            }
            let body = request.body()?;
            let agent_id = string_field(&body, "agentId", false, 128)?;
            let input = json!({ "agentId": agent_id, "requestId": request_id(body.get("requestId"))? });
            let approval = call("agent:read-pending-approval", input).await?;
            if approval.is_null() {
                return Err(HttpError::new(409, text("error.backend.approvalInactive")));
            }
            return Ok(Some(RouteAnswer::Json(200, json!({ "approval": approval }))));
        }
        ("POST", "/v1/agent-prompts/list") => {
            if !request.has("pending-prompts-v1") {
                return Err(HttpError::new(400, text("error.team.pendingPromptsUnsupported")));
            }
            let prompts = call("agent:list-pending-prompts", Value::Null).await?;
            return Ok(Some(RouteAnswer::Json(200, json!({ "prompts": prompts }))));
        }
        ("POST", "/v1/agent-approvals/send-phone-feedback") => {
            if !request.has("phone-feedback-v1") {
                return Err(HttpError::new(400, text("error.team.phoneFeedbackUnsupported")));
            }
            let body = request.body()?;
            let id = request_id(body.get("requestId"))?;
            let phone = body.get("phone").cloned().filter(Value::is_object);
            let Some(phone) = phone else { return Err(HttpError::new(400, "phone is invalid.")) };
            let owner = matches!(request.member.role, codebot_team::auth::TeamRole::Owner);
            agents.accept_with_phone(id, owner, phone).await.map_err(http)?;
            return Ok(Some(RouteAnswer::Empty(204)));
        }
        ("POST", "/v1/attachments") => return upload(request, agents).await.map(Some),
        _ => {}
    }

    if let Some(rest) = path.strip_prefix("/v1/attachments/") {
        if rest.is_empty() || rest.contains('/') {
            return Ok(None);
        }
        let id = path_identifier(rest, "attachmentId")?;
        return match method {
            "DELETE" => {
                agents.discard_attachment(id).await.map_err(http)?;
                Ok(Some(RouteAnswer::Empty(204)))
            }
            "GET" => download(agents, id).await.map(Some),
            _ => Ok(None),
        };
    }

    let Some(rest) = path.strip_prefix("/v1/agents/") else { return Ok(None) };
    let (raw_id, action) = rest.split_once('/').unwrap_or((rest, ""));
    if raw_id.is_empty() {
        return Ok(None);
    }
    let agent_id = path_identifier(raw_id, "agentId")?;
    let answer = match (method, action) {
        ("GET", "conversation") => RouteAnswer::Json(200, call("agent:read-conversation", json!(agent_id)).await?),
        ("GET", "conversation-page") => {
            let input = json!({ "agentId": agent_id, "anchor": page_anchor(request)?, "limit": page_limit(request)? });
            RouteAnswer::Json(200, call("agent:read-conversation-page", input).await?)
        }
        ("POST", "conversation/read") => {
            let body = request.body()?;
            let through = body.get("throughMessageId").cloned().unwrap_or(Value::Null);
            let input = json!({ "agentId": agent_id, "throughMessageId": through });
            RouteAnswer::Json(200, call("agent:mark-conversation-read", input).await?)
        }
        ("POST", "conversation/unread") => {
            let body = request.body()?;
            let mut input = Map::new();
            input.insert("agentId".into(), json!(agent_id));
            copy(&mut input, &body, "fromMessageId");
            RouteAnswer::Json(200, call("agent:mark-conversation-unread", Value::Object(input)).await?)
        }
        ("POST", "messages") => {
            let body = request.body()?;
            let message = string_field(&body, "text", true, MESSAGE_TEXT_LIMIT)?;
            let mut input = Map::new();
            input.insert("agentId".into(), json!(agent_id));
            input.insert("text".into(), json!(message));
            input.insert(
                "attachmentDraftIds".into(),
                body.get("attachmentDraftIds").cloned().unwrap_or_else(|| json!([])),
            );
            input.insert("replyToMessageId".into(), body.get("replyToMessageId").cloned().unwrap_or(Value::Null));
            copy(&mut input, &body, "clientMessageId");
            copy(&mut input, &body, "taskId");
            RouteAnswer::Json(202, call("agent:send-message", Value::Object(input)).await?)
        }
        ("POST", "reactions") => {
            let body = request.body()?;
            let mut input = Map::new();
            input.insert("agentId".into(), json!(agent_id));
            input.insert("messageId".into(), json!(string_field(&body, "messageId", false, 128)?));
            input.insert("emoji".into(), body.get("emoji").cloned().unwrap_or(Value::Null));
            call("agent:set-message-reaction", Value::Object(input)).await?;
            RouteAnswer::Empty(204)
        }
        ("POST", "interrupt") => {
            let body = request.body()?;
            let turn_id = string_field(&body, "turnId", false, 128)?;
            call("agent:interrupt", json!({ "agentId": agent_id, "turnId": turn_id })).await?;
            RouteAnswer::Empty(204)
        }
        ("POST", "failures/acknowledge") => {
            let body = request.body()?;
            let turn_id = string_field(&body, "turnId", false, 128)?;
            call("agent:acknowledge-failed-turn", json!({ "agentId": agent_id, "turnId": turn_id })).await?;
            RouteAnswer::Empty(204)
        }
        ("GET", "queue") => RouteAnswer::Json(200, call("agent:list-queue", json!(agent_id)).await?),
        ("GET", "usage") => RouteAnswer::Json(200, call("agent:get-usage", json!(agent_id)).await?),
        ("PATCH", "") => {
            let mut body = request.body()?;
            body.insert("agentId".into(), json!(agent_id));
            RouteAnswer::Json(200, call("agent:update", Value::Object(body)).await?)
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

/// `POST /v1/attachments?name=&mime=`: the body is the file.
async fn upload(request: &RouteRequest<'_>, agents: &Arc<dyn TeamAgentApi>) -> Result<RouteAnswer, HttpError> {
    let name = query(request, "name").map(str::trim).unwrap_or_default().to_string();
    let mime_type = query(request, "mime").unwrap_or("application/octet-stream").to_string();
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.len() > ATTACHMENT_NAME_LIMIT {
        return Err(HttpError::new(400, text("error.team.attachmentNameRequired")));
    }
    if mime_type.len() > MIME_TYPE_LIMIT {
        return Err(HttpError::new(400, "The attachment MIME type is too long."));
    }
    let Some(bytes) = request.raw_body() else {
        return Err(HttpError::new(413, text("error.remote.fileTooLarge")));
    };
    if bytes.len() > ATTACHMENT_BYTES_LIMIT {
        return Err(HttpError::new(413, text("error.remote.fileTooLarge")));
    }
    let draft = agents.prepare_attachment(name, mime_type, bytes.to_vec()).await.map_err(http)?;
    Ok(RouteAnswer::Json(201, draft))
}

/// `GET /v1/attachments/<id>`: the file.
async fn download(agents: &Arc<dyn TeamAgentApi>, id: String) -> Result<RouteAnswer, HttpError> {
    let Some(attachment) = agents.resolve_attachment(id).await.map_err(http)? else {
        return Err(HttpError::new(404, text("error.team.attachmentNotFound")));
    };
    let path = attachment.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
    let mime_type = attachment
        .get("mimeType")
        .and_then(Value::as_str)
        .filter(|mime| !mime.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes =
        tokio::fs::read(&path).await.map_err(|_| HttpError::new(404, text("error.team.attachmentNotFound")))?;
    let file_name = std::path::Path::new(&path).file_name().and_then(|name| name.to_str()).unwrap_or("file");
    let encoded: String = file_name
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    let headers = vec![
        ("cache-control".to_string(), "no-store".to_string()),
        ("x-content-type-options".to_string(), "nosniff".to_string()),
        ("content-type".to_string(), mime_type),
        ("content-length".to_string(), bytes.len().to_string()),
        ("content-disposition".to_string(), format!("attachment; filename*=UTF-8''{encoded}")),
    ];
    Ok(RouteAnswer::Raw(HttpResponse { status: 200, headers, body: bytes, accept: None }))
}
