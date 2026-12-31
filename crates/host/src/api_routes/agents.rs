//! The agent routes a phone or a desktop client uses for chats (`route-agents.ts`, `route-agent-conversation.ts`,
//! `route-agent-queue.ts` (read), `route-files.ts` (attachments), `route-pending-approval.ts`,
//! `route-pending-prompts.ts`, `route-phone-feedback.ts`), over the app's agent channels.
//!
//! The Rust host serves them through the same agent channels as the local window ([`TeamAgentApi::call`] with the
//! IPC payload): the agents and their status, usage and models, the sidebar layout, the conversation and its pages,
//! reads, sending a message (with uploaded attachments), reactions, stop, failure acknowledgement, the queue, prompt
//! and approval answers (also the phone feedback approval), pending approvals and prompts, and message search.
//!
//! Also served: agent creation (`POST /v1/agents`, the creator gets `manage`, a member's agent gets workspace access),
//! duplicate, delete (owner or admin), the agent picture (`PUT|DELETE|GET /v1/agents/<id>/avatar`), the memories
//! (`route-agent-memories.ts`, with the `agent-memories-v1` pages) and the routines (`route-agent-routines.ts`).
//!
//! The sender of a message, a reaction and a prompt answer, and the read state, are those of the member of the
//! request (`memberSender(member)`, `member.id`). The agent access levels are checked as in TS
//! (`requireAgentLevel`, `requireListedAgent`, `requireRequestAgent`).
use codebot_team::auth::{TeamRole, can_administer_server};
use codebot_team::error::HttpError;
use codebot_team::host::{path_identifier, string_field};
use codebot_team::server::HttpResponse;
use serde_json::{Map, Value, json};
use std::sync::Arc;

use super::agent_view::AgentView;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

/// The capabilities these routes serve (each one only when its route answers here).
pub const CAPABILITIES: &[&str] = &[
    "agent-create-model",
    "agent-duplication",
    "agent-memories-v1",
    "any-file-attachments",
    "chat-commands-v1",
    "conversation-pagination",
    "conversation-unread",
    "eml-attachments",
    INSTALLED_SKILLS,
    "media-attachments",
    "message-client-id-v1",
    "mp4-attachments",
    "pending-approval-v1",
    "pending-prompts-v1",
    "phone-feedback-v1",
    "sidebar-layout",
    "svg-attachments",
    "ui-block-preview-edit-v1",
    "zip-attachments",
];

/// `TEAM_SEMANTIC_TAGS_CAPABILITY`: the skills of an agent for the chat tags, and messages with the tags of current apps.
const INSTALLED_SKILLS: &str = "installed-skills";
/// `SKILL_PROBLEMS_CAPABILITY`: the app knows a skill folder that cannot work.
const SKILL_PROBLEMS: &str = "skill-problems-v1";

/// The queue capabilities: `queue-edit-v1` (edit a queued message as the member) and `queue-window-v1` (the queue
/// fits in one frame).
pub const QUEUE_CAPABILITIES: &[&str] = &["queue-edit-v1", "queue-window-v1"];

/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;
/// `INPUT_LIMITS.attachmentName`.
const ATTACHMENT_NAME_LIMIT: usize = 255;
/// `INPUT_LIMITS.mimeType`.
const MIME_TYPE_LIMIT: usize = 255;
/// `ATTACHMENT_LIMITS.fileBytes`.
pub(super) const ATTACHMENT_BYTES_LIMIT: usize = 100 * 1024 * 1024;

/// How many create operations the host keeps (`agent-create-operation-v1`).
const CREATE_OPERATIONS_LIMIT: usize = 256;

/// The agents made for each `operationId` of `POST /v1/agents`, newest last. Kept in memory: a retry after a restart of
/// the host makes a new agent.
#[derive(Default)]
pub struct CreateOperations {
    made: std::sync::Mutex<std::collections::VecDeque<(String, String, Value)>>,
    running: std::sync::Mutex<std::collections::HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>>,
}

impl CreateOperations {
    fn made(&self, operation_id: &str, member_id: &str) -> Option<Value> {
        self.made.lock().unwrap_or_else(std::sync::PoisonError::into_inner).made(operation_id, member_id)
    }

    fn remember(&self, operation_id: String, member_id: &str, agent: &Value) {
        self.made.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remember(operation_id, member_id, agent);
    }

    fn turn(&self, operation_id: &str, member_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (operation_id.to_string(), member_id.to_string());
        Arc::clone(running.entry(key).or_default())
    }

    fn finish(&self, operation_id: &str, member_id: &str, turn: &Arc<tokio::sync::Mutex<()>>) {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (operation_id.to_string(), member_id.to_string());
        if running.get(&key).is_some_and(|current| Arc::ptr_eq(current, turn) && Arc::strong_count(current) <= 2) {
            running.remove(&key);
        }
    }
}

trait MadeAgents {
    fn made(&self, operation_id: &str, member_id: &str) -> Option<Value>;
    fn remember(&mut self, operation_id: String, member_id: &str, agent: &Value);
}

impl MadeAgents for std::collections::VecDeque<(String, String, Value)> {
    fn made(&self, operation_id: &str, member_id: &str) -> Option<Value> {
        self.iter().find(|(id, member, _)| id == operation_id && member == member_id).map(|(_, _, agent)| agent.clone())
    }

    fn remember(&mut self, operation_id: String, member_id: &str, agent: &Value) {
        if self.len() >= CREATE_OPERATIONS_LIMIT {
            self.pop_front();
        }
        self.push_back((operation_id, member_id.to_string(), agent.clone()));
    }
}

/// `decodeAgentCreateOperation(body)`: the `operationId` (a UUID v4), taken out of the create input.
fn create_operation_id(body: &mut Map<String, Value>) -> Result<Option<String>, HttpError> {
    let Some(value) = body.shift_remove("operationId") else { return Ok(None) };
    let id = value.as_str().filter(|id| is_uuid_v4(id)).ok_or_else(|| HttpError::new(400, "Invalid operation id."))?;
    Ok(Some(id.to_string()))
}

/// `isUuidV4`: `/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i`.
fn is_uuid_v4(text: &str) -> bool {
    let bytes = text.as_bytes();
    let hex = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_hexdigit);
    bytes.len() == 36
        && [8, 13, 18, 23].iter().all(|&index| bytes[index] == b'-')
        && hex(0..8)
        && hex(9..13)
        && bytes[14] == b'4'
        && hex(15..18)
        && matches!(bytes[19].to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b')
        && hex(20..23)
        && hex(24..36)
}

const WEBRTC_SESSION_HEADER: &str = "X-CodeBot-WebRTC-Session";

/// The member of a request, as the agent service needs it.
#[derive(Debug, Clone)]
pub struct Caller {
    pub id: String,
    /// `member.name`.
    pub name: Option<String>,
    /// `memberSender(member)`.
    pub sender: Option<Value>,
    pub role: TeamRole,
    /// The request comes from a session that shares its Chrome (`fromChrome`).
    pub from_chrome: bool,
    pub other_device: bool,
}

impl Caller {
    pub fn of(member: &codebot_team::store::MemberSummary) -> Self {
        Self { id: member.id.clone(), name: member.name.clone(), sender: member_sender(member), role: member.role, from_chrome: false, other_device: false }
    }

    /// The caller of a request: its member, and whether the session shares its Chrome.
    pub fn of_request(request: &super::RouteRequest<'_>) -> Self {
        Self {
            from_chrome: request.from_chrome(),
            other_device: request.header(WEBRTC_SESSION_HEADER).is_some(),
            ..Self::of(request.member)
        }
    }

    pub fn owner(&self) -> bool {
        matches!(self.role, TeamRole::Owner)
    }

    pub fn privileged(&self) -> bool {
        !matches!(self.role, TeamRole::Member)
    }
}

/// `memberSender(member)`: `conversationMessageSender(member.id, member.name?.trim() || member.email || member.username)`.
pub fn member_sender(member: &codebot_team::store::MemberSummary) -> Option<Value> {
    let name = member
        .name
        .as_deref()
        .map(codebot_team::js::js_trim)
        .filter(|name| !name.is_empty())
        .or(member.email.as_deref().filter(|email| !email.is_empty()))
        .unwrap_or(&member.username);
    if member.id.is_empty() || member.id.encode_utf16().count() > 128 {
        return None;
    }
    Some(json!({ "id": member.id, "name": super::js_slice(name, 120) }))
}

/// Where a stored file was sent (`mailbox.attachmentOwners(id)`); both lists are empty for a draft, a file with no chat and
/// an unknown id.
#[derive(Debug, Clone, Default)]
pub struct AttachmentOwners {
    /// The agents whose chats have the file.
    pub agents: Vec<String>,
    /// The channels whose messages have the file.
    pub channels: Vec<String>,
    /// The chats that have the file: `(agent, task)`; no task is the main chat. A chat that the host cannot name is not
    /// here, so the file stays closed for a member who reads only some chats.
    pub chats: Vec<(String, Option<String>)>,
}

/// The app's agent service for the Team API.
pub trait TeamAgentApi: Send + Sync {
    /// Runs the local agent channel `channel` (`agent:*`) with the IPC `payload`.
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// Runs `channel` for `caller`: the channels that have a sender or a reader use the member's.
    fn call_as<'a>(
        &'a self,
        channel: &'a str,
        payload: Value,
        caller: &'a Caller,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// The channel service for `caller`: `list` (the member's channels), `get` (a stored channel, or null), `read`
    /// (`{ channelId, beforeSequence? }`: a page of 100 messages), `extent` (`{ channelId, before }`:
    /// `olderExtent`), `command` (a channel command as the member) and `image` (the picture file
    /// `{ path, mimeType, version }` of a channel, or null).
    fn channels<'a>(
        &'a self,
        op: &'a str,
        payload: Value,
        caller: &'a Caller,
    ) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// `agents.agentIdForRequest(requestId)`.
    fn agent_for_request(&self, request_id: Value) -> BoxFuture<'_, Option<String>>;
    /// `prepareImportedAttachments([], [{ name, mimeType, bytes }])`: the draft.
    fn prepare_attachment(&self, name: String, mime_type: String, bytes: Vec<u8>)
    -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `discardDraftAttachment(id)`.
    fn discard_attachment(&self, id: String) -> BoxFuture<'_, Result<(), ServiceFailure>>;
    /// `agents.resolveAvatar(agentId)`: `{ path, mimeType, version }` of the uploaded picture.
    fn resolve_avatar(&self, agent_id: String) -> BoxFuture<'_, Option<Value>>;
    /// `mailbox.resolveAttachment(id)`: `{ path, mimeType, name }`.
    fn resolve_attachment(&self, id: String) -> BoxFuture<'_, Result<Option<Value>, ServiceFailure>>;
    /// `mailbox.attachmentOwners(id)`. Without an answer of the service the file is not served.
    fn attachment_owners(&self, _id: String) -> BoxFuture<'_, Result<AttachmentOwners, ServiceFailure>> {
        Box::pin(async { Err(ServiceFailure::Failed("The owners of the file are not known.".into())) })
    }
    /// The channel messages `(channelId, messageId)` that hold the file, whoever sent them (the group chat gate reads them).
    fn attachment_channel_messages(&self, _id: String) -> BoxFuture<'_, Result<Vec<(String, String)>, ServiceFailure>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// `attachmentPreviews.file(id, { path, mimeType })`: the bytes and the type of the small copy of a stored picture.
    fn preview_image(&self, _path: String, _mime_type: String) -> BoxFuture<'_, Option<(Vec<u8>, String)>> {
        Box::pin(async { None })
    }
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

const OWN_ACTIONS: &[&str] = &["conversation/read", "conversation/unread"];
const CHAT_ACTIONS: &[&str] = &[
    "messages",
    "reactions",
    "interrupt",
    "failures/acknowledge",
    "queue/edit",
    "queue/cancel",
    "queue/steer",
    "queue/update",
    "queue/reorder",
];

/// `agentWriteLevel(action)`.
pub fn agent_write_level(action: &str) -> &'static str {
    if OWN_ACTIONS.contains(&action) {
        "view"
    } else if CHAT_ACTIONS.contains(&action) {
        "chat"
    } else {
        "manage"
    }
}

/// `requireListedAgent(agents, agentId)`.
pub fn require_listed(view: &AgentView, agent_id: &str) -> Result<(), HttpError> {
    if view.listed.contains(agent_id) {
        Ok(())
    } else {
        Err(HttpError::new(404, text("error.team.agentNotFound")))
    }
}

/// `requireVisible(id)`.
fn require_visible(view: &AgentView, id: Option<&str>) -> Result<(), HttpError> {
    match id {
        Some(id) if view.hidden.contains(id) => Err(HttpError::new(404, text("error.team.agentNotFound"))),
        _ => Ok(()),
    }
}

/// `requireRequestAgent(agents.agentIdForRequest(requestId))`.
async fn require_request_agent(
    agents: &Arc<dyn TeamAgentApi>,
    view: &AgentView,
    request_id: &Value,
    caller: &Caller,
) -> Result<(), HttpError> {
    let Some(agent_id) = agents.agent_for_request(request_id.clone()).await else { return Ok(()) };
    if !may_read(agents, "may-read-request", request_id.clone(), caller).await? {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    if view.level(&agent_id) == "none" {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    view.require_level(&agent_id, "chat")
}

pub(crate) fn hide_account_emails(status: &mut Value) {
    let hide = |holder: &mut Value| {
        if let Some(email) = holder.get_mut("email") {
            *email = Value::Null;
        }
    };
    if let Some(auth) = status.get_mut("auth") {
        hide(auth);
    }
    for provider in status.get_mut("providers").and_then(Value::as_array_mut).into_iter().flatten() {
        hide(provider);
        if let Some(fields) = provider.as_object_mut() {
            fields.remove("accounts");
            fields.remove("accountPool");
            fields.remove("accountUse");
        }
    }
}

/// The agent routes; `None` when no route matches.
pub async fn route_agents(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
    routes: &super::RouteServices,
) -> Result<Option<RouteAnswer>, HttpError> {
    let Some(agents) = agents else { return Ok(None) };
    let method = request.method;
    let path = request.path;
    let caller = Caller::of_request(request);
    let caller = &caller;
    let call = |channel: &'static str, payload: Value| async move { agents.call(channel, payload).await.map_err(http) };
    let call_as =
        |channel: &'static str, payload: Value| async move { agents.call_as(channel, payload, caller).await.map_err(http) };

    // Collection routes.
    match (method, path) {
        ("GET", "/v1/agents") => return Ok(Some(RouteAnswer::Json(200, call("agent:list", Value::Null).await?))),
        ("GET", "/v1/agents/status") => {
            let mut status = call("agent:get-status", Value::Null).await?;
            if !codebot_team::auth::can_administer_server(Some(request.member.role)) {
                hide_account_emails(&mut status);
            }
            return Ok(Some(RouteAnswer::Json(200, status)));
        }
        ("GET", "/v1/agents/usage") => {
            let mut usage = call("agent:get-usage", Value::Null).await?;
            // `limits.filter((limit) => limit.accountId === undefined)`: the account limits stay on this computer.
            let admin = codebot_team::auth::can_administer_server(Some(request.member.role));
            if let Some(limits) = usage.get_mut("limits").and_then(Value::as_array_mut) {
                limits.retain(|limit| admin && limit.get("accountId").is_none());
            }
            return Ok(Some(RouteAnswer::Json(200, usage)));
        }
        ("GET", "/v1/agents/models") => {
            return Ok(Some(RouteAnswer::Json(200, call("agent:list-models", Value::Null).await?)));
        }
        ("GET", "/v1/agents/conversation-reads") => {
            return Ok(Some(RouteAnswer::Json(200, call_as("agent:list-conversation-reads", json!({ "exclusions": super::markers::exclusions(request) })).await?)));
        }
        ("GET", "/v1/sidebar-layout") => {
            return Ok(Some(RouteAnswer::Json(200, call("agent:get-sidebar-layout", Value::Null).await?)));
        }
        ("POST", "/v1/sidebar-layout/actions") => {
            let body = request.body()?;
            require_visible(view, body.get("agentId").and_then(Value::as_str))?;
            require_visible(view, body.get("beforeAgentId").and_then(Value::as_str))?;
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
            if !view.scoped.is_empty() {
                let limit = input["limit"].as_i64().unwrap_or(50);
                return Ok(Some(RouteAnswer::Json(200, super::chat_more::search_in_frame(agents, view, input, limit).await?)));
            }
            super::chat_more::only_shown_agents(&mut input, view);
            return Ok(Some(RouteAnswer::Json(200, call("agent:search-conversation-messages", input).await?)));
        }
        ("POST", "/v1/prompts/respond") => {
            let body = request.body()?;
            let id = request_id(body.get("requestId"))?;
            require_request_agent(agents, view, &id, caller).await?;
            let input = json!({ "requestId": id, "answers": body.get("answers").cloned().unwrap_or(Value::Null) });
            call_as("agent:respond-to-prompt", input).await?;
            return Ok(Some(RouteAnswer::Empty(204)));
        }
        ("POST", "/v1/approvals/respond") => {
            let body = request.body()?;
            let decision = match body.get("decision").and_then(Value::as_str) {
                Some(decision @ ("accept" | "decline")) => decision.to_string(),
                _ => return Err(HttpError::new(400, "approval decision is invalid.")),
            };
            let id = request_id(body.get("requestId"))?;
            require_request_agent(agents, view, &id, caller).await?;
            if decision == "accept" && !view.admin {
                let agent = agents.agent_for_request(id.clone()).await;
                if agent.is_some_and(|agent| !view.made(&agent)) {
                    return Err(HttpError::new(403, text("error.team.approvalNotForMembers")));
                }
            }
            let input = json!({ "requestId": id, "decision": decision });
            call_as("agent:respond-to-approval", input).await?;
            return Ok(Some(RouteAnswer::Empty(204)));
        }
        ("POST", "/v1/browser-takeovers/respond") => {
            let body = request.body()?;
            let decision = match body.get("decision").and_then(Value::as_str) {
                Some(decision @ ("complete" | "cancel")) => decision.to_string(),
                _ => return Err(HttpError::new(400, "browser takeover decision is invalid.")),
            };
            let id = request_id(body.get("requestId"))?;
            require_request_agent(agents, view, &id, caller).await?;
            let input = json!({ "requestId": id, "decision": decision });
            call_as("agent:respond-to-browser-takeover", input).await?;
            return Ok(Some(RouteAnswer::Empty(204)));
        }
        ("POST", "/v1/agent-approvals/read") => {
            if !request.has("pending-approval-v1") {
                return Err(HttpError::new(400, text("error.team.pendingApprovalUnsupported")));
            }
            let body = request.body()?;
            let agent_id = string_field(&body, "agentId", false, 128)?;
            if view.hidden.contains(&agent_id) {
                return Err(HttpError::new(404, text("error.team.agentNotFound")));
            }
            require_listed(view, &agent_id)?;
            view.require_level(&agent_id, "chat")?;
            let input = json!({ "agentId": agent_id, "requestId": request_id(body.get("requestId"))? });
            let approval = call("agent:read-pending-approval", input).await?;
            let thread = approval.get("threadId").cloned().unwrap_or(Value::Null);
            if approval.is_null() || !may_read(agents, "may-read-thread", thread, caller).await? {
                return Err(HttpError::new(409, text("error.backend.approvalInactive")));
            }
            return Ok(Some(RouteAnswer::Json(200, json!({ "approval": approval }))));
        }
        ("POST", "/v1/agent-prompts/list") => {
            if !request.has("pending-prompts-v1") {
                return Err(HttpError::new(400, text("error.team.pendingPromptsUnsupported")));
            }
            let prompts = call("agent:list-pending-prompts", Value::Null).await?;
            let mut shown: Vec<Value> = Vec::new();
            for prompt in prompts.as_array().into_iter().flatten() {
                let sees_agent = prompt.get("agentId").and_then(Value::as_str).is_some_and(|agent_id| {
                    view.listed.contains(agent_id)
                        && !view.hidden.contains(agent_id)
                        && super::agent_view::rank(&view.level(agent_id)) > 0
                });
                let thread = prompt.get("threadId").cloned().unwrap_or(Value::Null);
                if sees_agent && may_read(agents, "may-read-thread", thread, caller).await? {
                    shown.push(prompt.clone());
                }
            }
            return Ok(Some(RouteAnswer::Json(200, json!({ "prompts": shown }))));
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
            require_request_agent(agents, view, &id, caller).await?;
            agents.accept_with_phone(id, owner, phone).await.map_err(http)?;
            return Ok(Some(RouteAnswer::Empty(204)));
        }
        ("POST", "/v1/attachments") => return upload(request, agents).await.map(Some),
        ("POST", "/v1/agents") => {
            let mut body = request.body()?;
            let operation = create_operation_id(&mut body)?;
            let operations = &routes.create_operations;
            let turn = operation.as_ref().map(|id| operations.turn(id, &caller.id));
            let running = match &turn {
                Some(turn) => Some(turn.lock().await),
                None => None,
            };
            let result = match operation.as_ref().and_then(|id| operations.made(id, &caller.id)) {
                Some(agent) => Ok(agent),
                None => {
                    let welcome = request.has("agent-welcome-v1");
                    let input = json!({ "input": Value::Object(body), "welcome": welcome });
                    let created = call_as("agent:create", input).await;
                    if let Ok(agent) = &created {
                        if let Some(agent_id) = agent.get("id").and_then(Value::as_str) {
                            routes.claim_agents(&caller.id, &[agent_id.to_string()]);
                        }
                        if let Some(id) = &operation {
                            operations.remember(id.clone(), &caller.id, agent);
                        }
                    }
                    created
                }
            };
            drop(running);
            if let (Some(id), Some(turn)) = (&operation, &turn) {
                operations.finish(id, &caller.id, turn);
            }
            return Ok(Some(RouteAnswer::Json(201, result?)));
        }
        ("POST", MEMORIES_PAGE_ROUTE | MEMORY_SELECTION_PAGE_ROUTE | MEMORY_INCLUSION_ROUTE)
            if request.has(MEMORIES_CAPABILITY) =>
        {
            return memory_page(request, agents, view).await.map(Some);
        }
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
            "GET" => download(request, agents, view, id).await.map(Some),
            _ => Ok(None),
        };
    }

    let Some(rest) = path.strip_prefix("/v1/agents/") else { return Ok(None) };
    let (raw_id, action) = rest.split_once('/').unwrap_or((rest, ""));
    if raw_id.is_empty() {
        return Ok(None);
    }
    let agent_id = path_identifier(raw_id, "agentId")?;
    let known = matches!(
        (method, action),
        ("GET", "conversation" | "conversation-page" | "queue" | "skills" | "usage")
            | ("POST", "conversation/read" | "conversation/unread" | "messages" | "reactions" | "interrupt")
            | ("POST", "queue/edit" | "queue/cancel" | "queue/steer" | "queue/update" | "queue/reorder")
            | ("POST", "failures/acknowledge" | "duplicate")
            | ("PATCH" | "DELETE", "")
            | ("GET" | "PUT" | "DELETE", "avatar")
            | ("GET" | "POST" | "DELETE", "memories")
            | ("GET" | "POST", "routines")
    ) || memory_target(method, action).is_some()
        || routine_target(method, action).is_some();
    if !known {
        return Ok(None);
    }
    if method != "GET" && !(method == "DELETE" && action.is_empty()) {
        view.require_level(&agent_id, agent_write_level(action))?;
    }
    if let Some(answer) = agent_admin(request, agents, routes, caller, &agent_id, action).await? {
        return Ok(Some(answer));
    }
    let answer = match (method, action) {
        ("GET", "conversation") => {
            require_listed(view, &agent_id)?;
            let conversation = call_as("agent:read-conversation", json!(agent_id)).await?;
            RouteAnswer::Json(200, super::markers::conversation_for(conversation, request))
        }
        ("GET", "conversation-page") => {
            require_listed(view, &agent_id)?;
            let exclusions = super::markers::exclusions(request);
            let input = json!({ "agentId": agent_id, "anchor": page_anchor(request)?, "limit": page_limit(request)?, "exclusions": exclusions });
            RouteAnswer::Json(200, call_as("agent:read-conversation-page", input).await?)
        }
        ("POST", "conversation/read") => {
            let body = request.body()?;
            require_listed(view, &agent_id)?;
            let through = body.get("throughMessageId").cloned().unwrap_or(Value::Null);
            let input = json!({ "agentId": agent_id, "throughMessageId": through, "exclusions": super::markers::exclusions(request) });
            RouteAnswer::Json(200, call_as("agent:mark-conversation-read", input).await?)
        }
        ("POST", "conversation/unread") => {
            let body = request.body()?;
            require_listed(view, &agent_id)?;
            let mut input = Map::new();
            input.insert("agentId".into(), json!(agent_id));
            copy(&mut input, &body, "fromMessageId");
            input.insert("exclusions".into(), super::markers::exclusions(request));
            RouteAnswer::Json(200, call_as("agent:mark-conversation-unread", Value::Object(input)).await?)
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
            copy(&mut input, &body, "timezone");
            copy(&mut input, &body, "busyMessageMode");
            RouteAnswer::Json(202, call_as("agent:send-message", Value::Object(input)).await?)
        }
        ("POST", "reactions") => {
            let body = request.body()?;
            let mut input = Map::new();
            input.insert("agentId".into(), json!(agent_id));
            input.insert("messageId".into(), json!(string_field(&body, "messageId", false, 128)?));
            input.insert("emoji".into(), body.get("emoji").cloned().unwrap_or(Value::Null));
            require_listed(view, &agent_id)?;
            call_as("agent:set-message-reaction", Value::Object(input)).await?;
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
        ("GET", "queue") => {
            let snapshot = call("agent:list-queue", json!(agent_id)).await?;
            RouteAnswer::Json(200, queue_snapshot(request, snapshot))
        }
        ("POST", "queue/edit") => {
            if request.protocol < 3 || !request.has("queue-edit-v1") {
                return Err(HttpError::new(400, text("error.team.queueEditUnsupported")));
            }
            let mut body = request.body()?;
            body.insert("agentId".into(), json!(agent_id));
            let snapshot = call_as("agent:edit-queued-message", Value::Object(body)).await?;
            RouteAnswer::Json(200, queue_snapshot(request, snapshot))
        }
        ("POST", "queue/cancel") => {
            let body = request.body()?;
            let delivery_id = string_field(&body, "deliveryId", false, 128)?;
            call("agent:cancel-queued-message", json!({ "agentId": agent_id, "deliveryId": delivery_id })).await?;
            RouteAnswer::Empty(204)
        }
        ("POST", "queue/steer") => {
            let body = request.body()?;
            require_listed(view, &agent_id)?;
            let input = json!({
                "agentId": agent_id,
                "deliveryId": string_field(&body, "deliveryId", false, 128)?,
                "expectedTurnId": string_field(&body, "expectedTurnId", false, 128)?,
            });
            agents
                .call_as("agent:steer-queued-message", input, caller)
                .await
                .map_err(ServiceFailure::into_http_unhandled)?;
            RouteAnswer::Empty(204)
        }
        ("POST", "queue/update") => {
            let body = request.body()?;
            let mut input = Map::new();
            input.insert("agentId".into(), json!(agent_id));
            input.insert("deliveryId".into(), json!(string_field(&body, "deliveryId", false, 128)?));
            input.insert("text".into(), json!(string_field(&body, "text", true, MESSAGE_TEXT_LIMIT)?));
            input.insert("keepAttachmentIds".into(), body.get("keepAttachmentIds").cloned().unwrap_or_else(|| json!([])));
            input.insert("attachmentDraftIds".into(), body.get("attachmentDraftIds").cloned().unwrap_or_else(|| json!([])));
            call_as("agent:update-queued-message", Value::Object(input)).await?;
            RouteAnswer::Empty(204)
        }
        ("POST", "queue/reorder") => {
            let body = request.body()?;
            let ids = body.get("deliveryIds").cloned().unwrap_or_else(|| json!([]));
            call("agent:reorder-queue", json!({ "agentId": agent_id, "deliveryIds": ids })).await?;
            RouteAnswer::Empty(204)
        }
        ("GET", "usage") => RouteAnswer::Json(200, call("agent:get-usage", json!(agent_id)).await?),
        ("GET", "skills") => {
            require_listed(view, &agent_id)?;
            let mut skills = call("agent:list-installed-skills", json!(agent_id)).await?;
            if let Some(skills) = skills.as_array_mut().filter(|_| !request.has(SKILL_PROBLEMS)) {
                skills.retain(|skill| skill.get("problem").is_none_or(Value::is_null));
            }
            RouteAnswer::Json(200, skills)
        }
        ("PATCH", "") => {
            let mut body = request.body()?;
            if body.get("access").and_then(Value::as_str) == Some("full")
                && !can_administer_server(Some(request.member.role))
            {
                return Err(HttpError::new(403, text("error.host.borrowMemberFullAccess")));
            }
            if body.get("computerUse") == Some(&json!(true)) && !can_administer_server(Some(request.member.role)) {
                return Err(HttpError::new(403, text("error.team.computerUseNotForMembers")));
            }
            view.require_update_accounts(&agent_id, &body)?;
            body.insert("agentId".into(), json!(agent_id));
            RouteAnswer::Json(200, call("agent:update", Value::Object(body)).await?)
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

/// The queue for the peer: `queueWindow(value)` for a v7 peer with `queue-window-v1`.
fn queue_snapshot(request: &RouteRequest<'_>, snapshot: Value) -> Value {
    if request.protocol >= 7 && request.has("queue-window-v1") {
        super::threads::queue_window(snapshot)
    } else {
        snapshot
    }
}

/// `POST /v1/attachments?name=&mime=`: the body is the file.
pub(crate) async fn upload(request: &RouteRequest<'_>, agents: &Arc<dyn TeamAgentApi>) -> Result<RouteAnswer, HttpError> {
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

pub(crate) async fn may_read(agents: &Arc<dyn TeamAgentApi>, op: &str, subject: Value, caller: &Caller) -> Result<bool, HttpError> {
    let answer = agents.channels(op, subject, caller).await.map_err(http)?;
    Ok(answer != Value::Bool(false))
}

/// A file in a message of a chat of people is the chat's: only its people get it, and only from the moment they joined.
/// An admin who is not in the chat gets nothing.
pub(crate) async fn require_chat_attachment(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    id: &str,
) -> Result<(), HttpError> {
    let caller = Caller::of(request.member);
    for (channel_id, message_id) in agents.attachment_channel_messages(id.to_string()).await.map_err(http)? {
        let channel = agents.channels("get", json!(channel_id), &caller).await.map_err(http)?;
        if channel.get("people").and_then(Value::as_array).is_none_or(Vec::is_empty) {
            continue;
        }
        let Some(since) = super::channel_people::reader_since(&channel, &caller.id) else {
            return Err(HttpError::new(404, text("error.team.attachmentNotFound")));
        };
        if since > 0 {
            let messages = agents.channels("message-authors", json!(channel_id), &caller).await.map_err(http)?;
            let sequence = messages
                .as_array()
                .into_iter()
                .flatten()
                .find(|message| message.get("id").and_then(Value::as_str) == Some(message_id.as_str()))
                .and_then(|message| message.get("sequence").and_then(Value::as_i64));
            if sequence.is_none_or(|sequence| sequence < since) {
                return Err(HttpError::new(404, text("error.team.attachmentNotFound")));
            }
        }
    }
    Ok(())
}

/// `requireVisibleAttachment`: a file that belongs only to chats that the member cannot see answers as a file that does
/// not exist. A draft, and a file with no agent and no channel, stays open.
async fn require_visible_attachment(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    view: &AgentView,
    id: &str,
) -> Result<(), HttpError> {
    require_chat_attachment(request, agents, id).await?;
    if view.admin || view.hidden.is_empty() {
        return Ok(());
    }
    let owners = agents.attachment_owners(id.to_string()).await.map_err(http)?;
    if owners.agents.is_empty() && owners.channels.is_empty() || owners.agents.iter().any(|id| !view.hidden.contains(id)) {
        return Ok(());
    }
    for (agent, task) in &owners.chats {
        let Some(scope) = view.scoped.get(agent) else { continue };
        let chat = match task {
            Some(task) => codebot_host_admin::project_shares::Chat::Task(task),
            None => codebot_host_admin::project_shares::Chat::Main,
        };
        if scope.can_read(&chat) {
            return Ok(());
        }
    }
    for channel_id in &owners.channels {
        if super::channels::require_visible_channel(request, Some(agents), view, channel_id).await.is_ok() {
            return Ok(());
        }
    }
    Err(HttpError::new(404, text("error.team.attachmentNotFound")))
}

/// `GET /v1/attachments/<id>`: the file.
async fn download(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    view: &AgentView,
    id: String,
) -> Result<RouteAnswer, HttpError> {
    require_visible_attachment(request, agents, view, &id).await?;
    let Some(attachment) = agents.resolve_attachment(id).await.map_err(http)? else {
        return Err(HttpError::new(404, text("error.team.attachmentNotFound")));
    };
    file_answer(&attachment).await
}

pub(crate) async fn file_answer(attachment: &Value) -> Result<RouteAnswer, HttpError> {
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
    let headers = file_headers(&mime_type, bytes.len(), file_name);
    Ok(RouteAnswer::Raw(HttpResponse { status: 200, headers, body: bytes, accept: None }))
}

/// The headers of a file that the client saves: a browser does not run it.
pub(super) fn file_headers(mime_type: &str, size: usize, file_name: &str) -> Vec<(String, String)> {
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
    vec![
        ("cache-control".to_string(), "no-store".to_string()),
        ("x-content-type-options".to_string(), "nosniff".to_string()),
        ("content-type".to_string(), mime_type.to_string()),
        ("content-length".to_string(), size.to_string()),
        ("content-disposition".to_string(), format!("attachment; filename*=UTF-8''{encoded}")),
    ]
}

/// `AGENT_MEMORIES_CAPABILITY` and its routes.
const MEMORIES_CAPABILITY: &str = "agent-memories-v1";
const MEMORIES_PAGE_ROUTE: &str = "/v1/agent-memories/page";
const MEMORY_SELECTION_PAGE_ROUTE: &str = "/v1/agent-memories/selection";
const MEMORY_INCLUSION_ROUTE: &str = "/v1/agent-memories/inclusion";
/// `AGENT_MEMORIES_PAGE_SIZE`.
const MEMORIES_PAGE_SIZE: usize = 256;
/// `INPUT_LIMITS.agentMemoryText`.
const MEMORY_TEXT_LIMIT: usize = 500;
/// `AVATAR_IMAGE_LIMITS.storedBytes`.
const AVATAR_BYTES_LIMIT: usize = 512 * 1024;
/// `AVATAR_MIME_TYPES`.
const AVATAR_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp"];

/// `memories/<memoryId>` with PATCH or DELETE.
fn memory_target<'a>(method: &str, action: &'a str) -> Option<&'a str> {
    let id = action.strip_prefix("memories/").filter(|id| !id.is_empty() && !id.contains('/'))?;
    matches!(method, "PATCH" | "DELETE").then_some(id)
}

/// `^routines/([^/]+)(?:/(test|runs))?$` with its method.
fn routine_target<'a>(method: &str, action: &'a str) -> Option<(&'a str, &'a str)> {
    let rest = action.strip_prefix("routines/")?;
    let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if id.is_empty() {
        return None;
    }
    match (method, tail) {
        ("PATCH" | "DELETE", "") | ("POST", "test") | ("GET", "runs") => Some((id, tail)),
        _ => None,
    }
}

/// `releasedMemory(memory)`: the memory without `site`.
fn released_memory(mut memory: Value) -> Value {
    if let Some(fields) = memory.as_object_mut() {
        fields.remove("site");
    }
    memory
}

/// `isReleasedRoutineSchedule(routine.trigger.schedule)`: every schedule but a one-time one.
fn is_released_routine(routine: &Value) -> bool {
    routine.pointer("/trigger/schedule/kind").and_then(Value::as_str) != Some("once")
}

/// `requireReleasedSchedule(input.schedule)`.
fn require_released_schedule(body: &Map<String, Value>) -> Result<(), HttpError> {
    match body.get("schedule") {
        Some(schedule) if schedule.get("kind").and_then(Value::as_str) == Some("once") => {
            Err(HttpError::new(400, text("error.backend.routineScheduleInvalid")))
        }
        _ => Ok(()),
    }
}

/// The refusals of `deleteAgent` that answer 409 (`DELETE_REFUSALS`).
fn delete_refusal(failure: ServiceFailure) -> HttpError {
    let refusals = ["error.agent.stopBeforeDelete", "error.agent.deletionBusy", "error.agent.deleteWhenFolderFree"];
    match &failure {
        ServiceFailure::Failed(message) if refusals.iter().any(|key| text(key) == *message) => {
            HttpError::new(409, message.clone())
        }
        _ => http(failure),
    }
}

/// The agent administration of `route-agents.ts` (duplicate, delete, picture), `route-agent-memories.ts` and
/// `route-agent-routines.ts`; `None` for the chat actions.
async fn agent_admin(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    routes: &super::RouteServices,
    caller: &Caller,
    agent_id: &str,
    action: &str,
) -> Result<Option<RouteAnswer>, HttpError> {
    let method = request.method;
    let call = |channel: &'static str, payload: Value| async move { agents.call(channel, payload).await.map_err(http) };
    let answer = match (method, action) {
        ("POST", "duplicate") => {
            let mut input = json!(agent_id);
            if let Some(operation_id) = create_operation_id(&mut request.body()?)? {
                input = json!({ "agentId": agent_id, "operationId": operation_id });
            }
            let duplicated = agents.call_as("agent:duplicate", input, caller).await.map_err(http)?;
            if let Some(copy_id) = duplicated.pointer("/agent/id").and_then(Value::as_str) {
                routes.claim_agents(&caller.id, &[copy_id.to_string()]);
            }
            RouteAnswer::Json(201, duplicated)
        }
        ("DELETE", "") => {
            if !can_administer_server(Some(request.member.role)) {
                return Err(HttpError::new(403, text("error.team.membersCannotDeleteAgents")));
            }
            agents.call("agent:delete", json!(agent_id)).await.map_err(delete_refusal)?;
            RouteAnswer::Empty(204)
        }
        ("PUT", "avatar") => {
            let mime_type = request
                .header("content-type")
                .and_then(|value| value.split(';').next())
                .map(str::trim)
                .unwrap_or_default()
                .to_string();
            if !AVATAR_MIME_TYPES.contains(&mime_type.as_str()) {
                return Err(HttpError::new(415, text("error.team.avatarType")));
            }
            let Some(bytes) = request.raw_body().filter(|bytes| bytes.len() <= AVATAR_BYTES_LIMIT) else {
                return Err(HttpError::new(413, text("error.remote.fileTooLarge")));
            };
            use base64::Engine;
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            let input = json!({ "agentId": agent_id, "image": { "mimeType": mime_type, "bytes": { "$bytes": encoded } } });
            RouteAnswer::Json(200, call("agent:set-avatar", input).await?)
        }
        ("DELETE", "avatar") => {
            RouteAnswer::Json(200, call("agent:set-avatar", json!({ "agentId": agent_id, "image": null })).await?)
        }
        ("GET", "avatar") => {
            // The picture of another person's agent goes only to the people of its chat.
            let avatar = if agent_id.starts_with("visiting:") {
                let file = agents.channels("visiting-picture", json!({ "agentId": agent_id }), caller).await.map_err(http)?;
                Some(file).filter(Value::is_object)
            } else {
                agents.resolve_avatar(agent_id.to_string()).await
            };
            let wanted = query(request, "v");
            let Some(avatar) = avatar.filter(|avatar| avatar.get("version").and_then(Value::as_str) == wanted) else {
                return Err(HttpError::new(404, text("error.team.avatarNotFound")));
            };
            let path = avatar.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
            let bytes =
                tokio::fs::read(&path).await.map_err(|_| HttpError::new(404, text("error.team.avatarNotFound")))?;
            let mime_type = avatar.get("mimeType").and_then(Value::as_str).unwrap_or("image/png").to_string();
            let headers = vec![
                ("content-type".to_string(), mime_type),
                ("content-length".to_string(), bytes.len().to_string()),
                ("cache-control".to_string(), "private, max-age=31536000, immutable".to_string()),
                ("x-content-type-options".to_string(), "nosniff".to_string()),
            ];
            RouteAnswer::Raw(HttpResponse { status: 200, headers, body: bytes, accept: None })
        }
        ("GET", "memories") => {
            let memories = call("agent:list-memories", json!(agent_id)).await?;
            let list = memories.as_array().cloned().unwrap_or_default().into_iter().map(released_memory).collect();
            RouteAnswer::Json(200, Value::Array(list))
        }
        ("POST", "memories") => {
            let body = request.body()?;
            let memory_text = string_field(&body, "text", false, MEMORY_TEXT_LIMIT)?;
            let memory = call("agent:create-memory", json!({ "agentId": agent_id, "text": memory_text })).await?;
            RouteAnswer::Json(201, released_memory(memory))
        }
        ("DELETE", "memories") => {
            call("agent:clear-memories", json!(agent_id)).await?;
            RouteAnswer::Empty(204)
        }
        ("GET", "routines") => {
            let routines = call("agent:list-routines", json!(agent_id)).await?;
            let list = routines.as_array().cloned().unwrap_or_default().into_iter().filter(is_released_routine).collect();
            RouteAnswer::Json(200, Value::Array(list))
        }
        ("POST", "routines") => {
            let mut body = request.body()?;
            body.insert("agentId".into(), json!(agent_id));
            require_released_schedule(&body)?;
            RouteAnswer::Json(201, agents.call_as("agent:create-routine", Value::Object(body), caller).await.map_err(http)?)
        }
        _ => {
            if let Some(memory_id) = memory_target(method, action) {
                let memory_id = path_identifier(memory_id, "memoryId")?;
                if method == "PATCH" {
                    let body = request.body()?;
                    let memory_text = string_field(&body, "text", false, MEMORY_TEXT_LIMIT)?;
                    let input = json!({ "agentId": agent_id, "memoryId": memory_id, "text": memory_text });
                    return Ok(Some(RouteAnswer::Json(200, released_memory(call("agent:update-memory", input).await?))));
                }
                call("agent:delete-memory", json!({ "agentId": agent_id, "memoryId": memory_id })).await?;
                return Ok(Some(RouteAnswer::Empty(204)));
            }
            let Some((routine_id, tail)) = routine_target(method, action) else { return Ok(None) };
            let routine_id = path_identifier(routine_id, "routineId")?;
            match (method, tail) {
                ("PATCH", "") => {
                    let mut body = request.body()?;
                    let routines = call("agent:list-routines", json!(agent_id)).await?;
                    let unreleased = routines.as_array().into_iter().flatten().any(|routine| {
                        routine.get("id").and_then(Value::as_str) == Some(routine_id.as_str()) && !is_released_routine(routine)
                    });
                    if unreleased {
                        return Err(HttpError::new(404, text("error.backend.routineGone")));
                    }
                    body.insert("agentId".into(), json!(agent_id));
                    body.insert("routineId".into(), json!(routine_id));
                    require_released_schedule(&body)?;
                    RouteAnswer::Json(200, agents.call_as("agent:update-routine", Value::Object(body), caller).await.map_err(http)?)
                }
                ("DELETE", "") => {
                    call("agent:delete-routine", json!({ "agentId": agent_id, "routineId": routine_id })).await?;
                    RouteAnswer::Empty(204)
                }
                ("POST", "test") => RouteAnswer::Json(
                    201,
                    call("agent:test-routine", json!({ "agentId": agent_id, "routineId": routine_id })).await?,
                ),
                _ => {
                    let limit = match query(request, "limit") {
                        None => json!(50),
                        Some(raw) => raw.parse::<f64>().map_or(Value::Null, |limit| json!(limit)),
                    };
                    let input = json!({ "agentId": agent_id, "routineId": routine_id, "limit": limit });
                    RouteAnswer::Json(200, call("agent:list-routine-runs", input).await?)
                }
            }
        }
    };
    Ok(Some(answer))
}

/// `routeAgentMemoryPage`: the memories, the selections and the inclusion change of one agent, by pages.
async fn memory_page(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    view: &AgentView,
) -> Result<RouteAnswer, HttpError> {
    let body = request.body()?;
    let agent_id = string_field(&body, "agentId", false, 128)?;
    if view.hidden.contains(&agent_id) || !view.listed.contains(&agent_id) {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    let call = |channel: &'static str, payload: Value| async move { agents.call(channel, payload).await.map_err(http) };
    if request.path == MEMORY_INCLUSION_ROUTE {
        view.require_level(&agent_id, "manage")?;
        agents
            .call("agent:set-memory-inclusion", Value::Object(body))
            .await
            .map_err(|failure| match failure {
                ServiceFailure::Input(message) | ServiceFailure::Failed(message) | ServiceFailure::Conflict(message) => {
                    HttpError::new(400, message)
                }
            })?;
        return Ok(RouteAnswer::Json(200, json!({})));
    }
    let after = match body.get("after") {
        Some(Value::Null) | None => None,
        Some(_) => Some(string_field(&body, "after", false, 128)?),
    };
    let after_ok = |id: &str| after.as_deref().is_none_or(|after| id > after);
    if request.path == MEMORY_SELECTION_PAGE_ROUTE {
        let state = call("agent:get-memory-selection", json!(agent_id)).await?;
        let mut remaining: Vec<Value> = state
            .get("selections")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|entry| entry.get("memoryId").and_then(Value::as_str).is_some_and(after_ok))
            .cloned()
            .collect();
        remaining.sort_by(|left, right| {
            left.get("memoryId").and_then(Value::as_str).cmp(&right.get("memoryId").and_then(Value::as_str))
        });
        let selections: Vec<Value> = remaining.iter().take(MEMORIES_PAGE_SIZE).cloned().collect();
        let next = if remaining.len() > selections.len() {
            selections.last().and_then(|entry| entry.get("memoryId")).cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        return Ok(RouteAnswer::Json(
            200,
            json!({
                "agentId": agent_id,
                "selections": selections,
                "usedBytes": state.get("usedBytes").cloned().unwrap_or(Value::Null),
                "budgetBytes": state.get("budgetBytes").cloned().unwrap_or(Value::Null),
                "nextCursor": next,
            }),
        ));
    }
    let memories = call("agent:list-memories", json!(agent_id)).await?;
    let mut remaining: Vec<Value> = memories
        .as_array()
        .into_iter()
        .flatten()
        .filter(|memory| memory.get("id").and_then(Value::as_str).is_some_and(after_ok))
        .cloned()
        .collect();
    remaining.sort_by(|left, right| left.get("id").and_then(Value::as_str).cmp(&right.get("id").and_then(Value::as_str)));
    let page: Vec<Value> = remaining.iter().take(MEMORIES_PAGE_SIZE).cloned().map(released_memory).collect();
    let next = if remaining.len() > page.len() {
        page.last().and_then(|memory| memory.get("id")).cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    Ok(RouteAnswer::Json(200, json!({ "memories": page, "nextCursor": next })))
}
