//! More chat actions of a client on another computer, after [`super::chat_extras`]: the agent and chat colours
//! (`route-agent-colors.ts`, `route-chat-colors.ts`), the usage limit switch and the next model of a busy agent
//! (`route-agent-usage-limit.ts`, `route-agent-pending-runtime.ts`), the active queues (`route-agent-active-queues.ts`),
//! the file and thread searches (`route-conversation-files.ts`, `route-thread-message-search.ts`), the feedback
//! withdraw (`route-feedback-withdraw.ts`), the skill learning (`route-skill-learning.ts`,
//! `route-skill-suggestion-save.ts`), the compact availability of a channel (`route-chat-history.ts`), the analytics,
//! the model sources and the browser secret answers (`route-agents.ts`), the usage credits (`route-usage-credits.ts`),
//! the speed and fast mode, model steering and agent defaults (`route-agent-admin.ts`), the model visibility and names
//! (`route-model-visibility.ts`), the per chat session settings (`route-agent-session-settings.ts`), the browser
//! profiles and proxies (`route-browser-profiles.ts`, `route-browser-proxies.ts`), and the agent install, update and
//! publish (`route-agent-install.ts`, `route-agent-publish.ts`).
//!
//! Each route checks the access of the TS route, then calls the local channel that the window of this computer uses.
//! A capability is served only when its channels answer here.
use std::collections::HashSet;
use std::sync::Arc;

use codebot_team::auth::{TeamRole, can_administer_server};
use codebot_team::error::HttpError;
use codebot_team::host::{nullable_string, path_identifier, string_field};
use serde_json::{Map, Value, json};

use super::agent_view::{AgentView, is_peer_hidden_provider, require_admin};
use super::agents::{TeamAgentApi, require_listed};
use super::app_calls::TeamAppCalls;
use super::{RouteAnswer, RouteRequest, RouteServices, ServiceFailure};
use crate::texts::text;

pub const AGENT_COLORS: &str = "agent-colors-v1";
pub const CHAT_COLORS: &str = "chat-colors-v1";
pub const USAGE_LIMIT: &str = "agent-usage-limit-v1";
pub const PENDING_RUNTIME: &str = "agent-pending-runtime-v1";
pub const ACTIVE_QUEUES: &str = "agent-active-queues-v1";
pub const FILE_SEARCH: &str = "conversation-file-search-v1";
pub const THREAD_SEARCH: &str = "thread-message-search-v1";
pub const FEEDBACK_WITHDRAW: &str = "feedback-withdraw-v1";
pub const COMPACT_AVAILABILITY: &str = "channel-compact-availability-v1";
pub const AGENT_ANALYTICS: &str = "agent-analytics";
pub const HOST_ANALYTICS: &str = "host-analytics";
/// `GET /v1/agents/<id>/usage` (served by [`super::agents`]).
pub const MODEL_SCOPED_USAGE: &str = "model-scoped-usage";
pub const USAGE_CREDITS: &str = "usage-credits-v1";
pub const MODEL_SOURCE: &str = "provider-model-source-v1";
/// The `operationId` of `POST /v1/agents` (served by [`super::agents`]).
pub const CREATE_OPERATION: &str = "agent-create-operation-v1";
pub const BROWSER_SECRET: &str = "browser-secret-handoff";
pub const BROWSER_SECRET_VAULT: &str = "browser-secret-vault-v1";
pub const VAULT_MEMBER_SAVE: &str = "vault-member-save-v1";
pub const AGENT_SPEED: &str = "agent-speed-v1";
pub const AGENT_FAST_MODE: &str = "agent-fast-mode-v1";
pub const MODEL_STEERING: &str = "model-steering-v1";
pub const MODEL_VISIBILITY_KEPT: &str = "model-visibility-kept-v1";
pub const SKILL_LEARNING: &str = "skill-learning-v1";
pub const SESSION_SETTINGS: &str = "agent-session-settings-v1";
pub const MODEL_VISIBILITY: &str = "model-visibility-v1";
pub const MODEL_NAMES: &str = "model-names-v1";
pub const AGENT_DEFAULTS: &str = "agent-defaults-v1";
pub const BROWSER_PROFILES: &str = "browser-profiles-v1";
pub const BROWSER_PROXIES: &str = "browser-proxies-v1";
pub const AGENT_INSTALL: &str = "agent-install-v1";
pub const AGENT_UPDATE: &str = "agent-update-v1";
pub const AGENT_PUBLISH: &str = "agent-publish-v1";

/// The capabilities that need only the agent channels.
const AGENT_CAPABILITIES: &[&str] = &[
    AGENT_COLORS,
    CHAT_COLORS,
    USAGE_LIMIT,
    PENDING_RUNTIME,
    ACTIVE_QUEUES,
    FILE_SEARCH,
    THREAD_SEARCH,
    FEEDBACK_WITHDRAW,
    COMPACT_AVAILABILITY,
    AGENT_ANALYTICS,
    HOST_ANALYTICS,
    MODEL_SCOPED_USAGE,
    USAGE_CREDITS,
    MODEL_SOURCE,
    CREATE_OPERATION,
    BROWSER_SECRET,
    AGENT_SPEED,
    AGENT_FAST_MODE,
    MODEL_STEERING,
    MODEL_VISIBILITY_KEPT,
    SESSION_SETTINGS,
];

const SESSION_READ: &str = "agent:session-settings:read";
const SESSION_SET: &str = "agent:session-settings:set";
const SESSION_RESET: &str = "agent:session-settings:reset";

/// The capabilities that need app channels too: each one with the channels it calls.
const APP_CAPABILITIES: &[(&str, &[&str])] = &[
    (SKILL_LEARNING, &["host-admin:get-skill-learning", "host-admin:set-skill-learning"]),
    (MODEL_VISIBILITY, &["host-admin:get-model-visibility", "host-admin:set-model-visibility"]),
    (MODEL_NAMES, &["host-admin:get-model-visibility", "host-admin:set-model-name"]),
    (
        AGENT_DEFAULTS,
        &["agent:admin:get-agent-defaults", "agent:admin:update-agent-defaults", "agent:admin:set-agent-default-choice"],
    ),
    (
        BROWSER_PROFILES,
        &[
            "agent:admin:list-browser-profiles",
            "agent:admin:create-browser-profile",
            "agent:admin:edit-browser-profile",
            "agent:admin:clear-browser-data",
            "agent:admin:delete-browser-profile",
            "agent:admin:get-browser-profile",
            "agent:admin:update-browser-profile",
            "agent:admin:list-browser-tab-profiles",
        ],
    ),
    (
        BROWSER_PROXIES,
        &[
            "agent:admin:list-browser-proxies",
            "agent:admin:save-browser-proxy",
            "agent:admin:delete-browser-proxy",
            "agent:admin:set-browser-profile-proxy",
        ],
    ),
    (AGENT_INSTALL, &["agent:admin:add-marketplace-agent", "agent:admin:add-template-agent"]),
    (AGENT_UPDATE, &["agent:admin:add-marketplace-agent"]),
    (
        AGENT_PUBLISH,
        &["agent:admin:preview-template", "agent:admin:publish-template", "agent:admin:unpublish-template"],
    ),
];

/// `AGENT_USAGE_LIMIT_LIST_LIMIT`.
const USAGE_LIMIT_LIST_LIMIT: usize = 500;
/// `AGENT_ACTIVE_QUEUES_LIMIT`, `AGENT_ACTIVE_QUEUE_DELIVERY_LIMIT`.
const ACTIVE_QUEUES_LIMIT: usize = 1_000;
const ACTIVE_QUEUE_DELIVERY_LIMIT: usize = 200;
/// `CONVERSATION_FILE_SEARCH_PAGE_LIMIT`, `THREAD_MESSAGE_SEARCH_PAGE_LIMIT`, the default page.
const SEARCH_PAGE_LIMIT: i64 = 100;
const SEARCH_PAGE_DEFAULT: i64 = 50;
/// `CHAT_COLOR_MEMBERS_LIMIT`.
const CHAT_COLOR_MEMBERS_LIMIT: usize = 100;
/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;
/// `SKILL_LEARNING_MODES`.
const SKILL_LEARNING_MODES: &[&str] = &["automatic", "ask", "off"];
/// `WORKFLOWS_CAPABILITY`, `WORKFLOWS_USAGE_ID`.
const WORKFLOWS_CAPABILITY: &str = "workflows-v1";
const WORKFLOWS_USAGE_ID: &str = "codebot:workflows";
/// `CHANNEL_CHATS_CAPABILITY`.
const CHANNEL_CHATS: &str = "channel-chats-v1";
/// `DEFAULT_PROVIDER_ACCOUNT_ID`.
const DEFAULT_ACCOUNT: &str = "default";
/// `REASONING_EFFORTS`.
const REASONING_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

/// The capabilities these routes serve with the installed services.
pub fn capabilities(services: &RouteServices) -> Vec<&'static str> {
    let mut served = Vec::new();
    let agents = services.chat_agents.get().is_some();
    if agents {
        served.extend_from_slice(AGENT_CAPABILITIES);
        if services.vault.get().is_some() {
            served.extend([BROWSER_SECRET_VAULT, VAULT_MEMBER_SAVE]);
        }
    }
    if let Some(app) = services.app.get() {
        for (capability, channels) in APP_CAPABILITIES {
            let needs_agents = *capability == SKILL_LEARNING || *capability == MODEL_VISIBILITY;
            if (agents || !needs_agents) && channels.iter().all(|channel| app.has(channel)) {
                served.push(capability);
            }
        }
    }
    served
}

/// The capability and the refusal text of a route; `None` when the path is not one of these routes.
fn route_of(method: &str, path: &str) -> Option<(&'static str, &'static str)> {
    if method == "GET" {
        if path == "/v1/analytics" {
            return Some((HOST_ANALYTICS, "error.team.hostAnalyticsUnsupported"));
        }
        let rest = path.strip_prefix("/v1/agents/")?;
        return rest.ends_with("/analytics").then_some((AGENT_ANALYTICS, "error.team.agentAnalyticsUnsupported"));
    }
    if method != "POST" {
        return None;
    }
    Some(match path {
        "/v1/agent-colors" | "/v1/agent-colors/set" => (AGENT_COLORS, "error.team.agentColorsUnsupported"),
        "/v1/chat-colors" | "/v1/chat-colors/set" => (CHAT_COLORS, "error.team.chatColorsUnsupported"),
        "/v1/agent-usage-limit/list" | "/v1/agent-usage-limit/switch" => (USAGE_LIMIT, "error.team.usageLimitUnsupported"),
        "/v1/agent-pending-runtime/update" => (PENDING_RUNTIME, "error.team.providersUnsupported"),
        "/v1/agent-active-queues/list" => (ACTIVE_QUEUES, "error.team.activeQueuesUnsupported"),
        "/v1/conversation-files/search" => (FILE_SEARCH, "error.team.conversationFileSearchUnsupported"),
        "/v1/messages/search-threads" => (THREAD_SEARCH, "error.team.threadMessageSearchUnsupported"),
        "/v1/feedback/withdraw" => (FEEDBACK_WITHDRAW, "error.backend.feedbackWithdrawRemoteUnsupported"),
        "/v1/skill-suggestions/save" | "/v1/admin/host/skill-learning" | "/v1/admin/host/skill-learning/update" => {
            (SKILL_LEARNING, "error.team.skillLearningUnsupported")
        }
        "/v1/channels/context/compact-availability" => (COMPACT_AVAILABILITY, "error.team.channelContextUnsupported"),
        "/v1/usage-credits/list" => (USAGE_CREDITS, "error.team.providersUnsupported"),
        "/v1/providers/model-sources" => (MODEL_SOURCE, "error.team.providerModelSourceUnsupported"),
        "/v1/browser-secrets/respond" => (BROWSER_SECRET, "error.team.secureAuthUnsupported"),
        "/v1/browser-secrets/respond-and-save" => (BROWSER_SECRET_VAULT, "error.team.vaultUnsupported"),
        "/v1/agent-speed/models" | "/v1/agent-speed" | "/v1/agent-speed/update" => {
            (AGENT_SPEED, "error.team.agentSettingsUnsupported")
        }
        "/v1/agent-fast-mode/models" | "/v1/agent-fast-mode" | "/v1/agent-fast-mode/update" => {
            (AGENT_FAST_MODE, "error.team.agentSettingsUnsupported")
        }
        "/v1/model-steering/list" => (MODEL_STEERING, "error.team.modelVisibilityUnsupported"),
        "/v1/model-visibility/kept" => (MODEL_VISIBILITY_KEPT, "error.team.modelVisibilityUnsupported"),
        "/v1/admin/host/model-visibility" | "/v1/admin/host/model-visibility/update" | "/v1/model-visibility/listing" => {
            (MODEL_VISIBILITY, "error.team.modelVisibilityUnsupported")
        }
        "/v1/admin/host/model-names" | "/v1/admin/host/model-names/update" => {
            (MODEL_NAMES, "error.team.modelNamesUnsupported")
        }
        "/v1/admin/agents/session-settings"
        | "/v1/admin/agents/session-settings/set"
        | "/v1/admin/agents/session-settings/reset" => (SESSION_SETTINGS, "error.team.agentSettingsUnsupported"),
        "/v1/admin/agents/defaults" | "/v1/admin/agents/defaults/update" | "/v1/admin/agents/defaults/choice" => {
            (AGENT_DEFAULTS, "error.team.agentSettingsUnsupported")
        }
        "/v1/admin/browser-profiles"
        | "/v1/admin/browser-profiles/create"
        | "/v1/admin/browser-profiles/update"
        | "/v1/admin/browser-profiles/clear"
        | "/v1/admin/browser-profiles/delete"
        | "/v1/admin/agents/browser-profile"
        | "/v1/admin/agents/browser-profile/update"
        | "/v1/browser/tab-profiles" => (BROWSER_PROFILES, "error.team.agentSettingsUnsupported"),
        "/v1/admin/browser-proxies"
        | "/v1/admin/browser-proxies/save"
        | "/v1/admin/browser-proxies/delete"
        | "/v1/admin/browser-profiles/proxy"
        | "/v1/admin/browser-proxies/computer" => (BROWSER_PROXIES, "error.team.agentSettingsUnsupported"),
        "/v1/admin/agents/install-marketplace" | "/v1/admin/agents/install-template" => {
            (AGENT_INSTALL, "error.team.agentInstallUnsupported")
        }
        "/v1/admin/agents/update-marketplace" => (AGENT_UPDATE, "error.team.agentUpdateUnsupported"),
        "/v1/admin/agents/template-preview" | "/v1/admin/agents/template-publish" | "/v1/admin/agents/template-unpublish" => {
            (AGENT_PUBLISH, "error.team.agentPublishUnsupported")
        }
        _ => return None,
    })
}

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

/// A refusal of the current state as 409 (`BrowserProfileRejectedError`, the install and publish failures).
fn conflict(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        ServiceFailure::Conflict(message) | ServiceFailure::Failed(message) => HttpError::new(409, message),
    }
}

fn not_found() -> HttpError {
    HttpError::new(404, text("error.team.agentNotFound"))
}

fn json_bytes(value: &Value) -> usize {
    codebot_team::js::stringify(value).len()
}

/// `requireVisibleBodyAgent(body, hiddenAgentIds)`.
fn require_visible_body_agent(body: &Map<String, Value>, view: &AgentView) -> Result<(), HttpError> {
    match body.get("agentId").and_then(Value::as_str) {
        Some(id) if view.hidden.contains(id) => Err(not_found()),
        _ => Ok(()),
    }
}

/// `stringField(body, "agentId")` of a listed agent that the member sees.
fn listed_agent(body: &Map<String, Value>, view: &AgentView) -> Result<String, HttpError> {
    let agent_id = string_field(body, "agentId", false, 128)?;
    if view.hidden.contains(&agent_id) {
        return Err(not_found());
    }
    require_listed(view, &agent_id)?;
    Ok(agent_id)
}

fn agent_of<'a>(view: &'a AgentView, agent_id: &str) -> Option<&'a Value> {
    view.agents.iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id))
}

fn is_agent_provider(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|id| codebot_team::ipc::AGENT_PROVIDERS.contains(&id))
}

/// `isAgentModel`.
fn is_agent_model(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|model| {
        let bytes = model.as_bytes();
        !bytes.is_empty()
            && model.encode_utf16().count() <= 160
            && bytes[0].is_ascii_alphanumeric()
            && bytes.iter().all(|c| c.is_ascii_alphanumeric() || b"._:/[],=-".contains(c))
    })
}

fn is_reasoning_effort(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|effort| REASONING_EFFORTS.contains(&effort))
}

/// `limit` of a search body: a number between 1 and the page limit, else the default page.
fn search_limit(body: &Map<String, Value>) -> i64 {
    body.get("limit").and_then(Value::as_f64).map_or(SEARCH_PAGE_DEFAULT, |limit| {
        (limit.clamp(1.0, SEARCH_PAGE_LIMIT as f64)) as i64
    })
}

/// The routes; `None` when no route matches.
pub async fn route_chat_more(
    request: &RouteRequest<'_>,
    services: &RouteServices,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let Some((capability, refusal)) = route_of(request.method, request.path) else { return Ok(None) };
    let refused = || HttpError::new(400, text(refusal));
    if !request.has(capability) || !capabilities(services).contains(&capability) {
        return Err(refused());
    }
    if let Some(agents) = services.chat_agents.get() {
        if let Some(answer) = route_agent_reads(request, agents, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = route_agent_changes(request, agents, view).await? {
            return Ok(Some(answer));
        }
        if let Some(answer) = route_models(request, agents, view).await? {
            return Ok(Some(answer));
        }
    }
    let Some(app) = services.app.get() else { return Err(refused()) };
    route_admin(request, app, view, services.browser.get()).await.map(Some)
}

/// The routes that read: analytics, searches, queues, usage, colours, channel compact availability.
async fn route_agent_reads(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let call = |channel: &'static str, payload: Value| async move { agents.call(channel, payload).await.map_err(http) };
    let query = |name: &str| request.query.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let range = |input: &mut Map<String, Value>| {
        for name in ["startDate", "endDate", "timeZone"] {
            input.insert(name.into(), query(name).map_or(Value::Null, Value::String));
        }
    };
    let answer = match request.path {
        "/v1/analytics" => {
            let mut input = Map::new();
            if let Some(agent_id) = query("agentId") {
                input.insert("agentId".into(), json!(agent_id));
            }
            range(&mut input);
            if !view.admin {
                let shown: Vec<String> = shown_agents(view).into_iter().filter(|id| !view.scoped.contains_key(id)).collect();
                input.insert("agentIds".into(), json!(shown));
            }
            let workflows = view.admin && request.has(WORKFLOWS_CAPABILITY);
            if let Some(agent_id) = query("agentId")
                && !(workflows && agent_id == WORKFLOWS_USAGE_ID)
                && (!view.listed.contains(&agent_id) || (!view.admin && view.hidden.contains(&agent_id)))
            {
                return Err(not_found());
            }
            let mut report = call("host:get-analytics", Value::Object(input)).await?;
            if let Some(fields) = report.as_object_mut() {
                fields.shift_remove("skills");
                if !workflows && let Some(rows) = fields.get_mut("agents").and_then(Value::as_array_mut) {
                    rows.retain(|row| row.get("agentId").and_then(Value::as_str) != Some(WORKFLOWS_USAGE_ID));
                }
            }
            report
        }
        path if request.method == "GET" => {
            let raw = path.strip_prefix("/v1/agents/").and_then(|rest| rest.strip_suffix("/analytics")).unwrap_or_default();
            let agent_id = path_identifier(raw, "agentId")?;
            if view.hidden.contains(&agent_id) {
                return Err(not_found());
            }
            require_listed(view, &agent_id)?;
            let mut input = Map::new();
            input.insert("agentId".into(), json!(agent_id));
            range(&mut input);
            call("agent:get-analytics", Value::Object(input)).await?
        }
        "/v1/agent-colors" => {
            request.body()?;
            colors(&view.agents, view, "avatarColor")
        }
        "/v1/chat-colors" => {
            request.body()?;
            chat_colors(request, &view.agents, view)
        }
        "/v1/agent-usage-limit/list" => {
            request.body()?;
            let snapshot = call("agent:get-runtime-snapshot", Value::Null).await?;
            let protocol = request.protocol;
            let list = |name: &str, keep: &dyn Fn(&Value) -> bool| -> Value {
                let rows = snapshot.get(name).and_then(Value::as_array).cloned().unwrap_or_default();
                Value::Array(rows.into_iter().filter(|row| keep(row)).take(USAGE_LIMIT_LIST_LIMIT).collect())
            };
            let shown = |row: &Value| row.get("agentId").and_then(Value::as_str).is_none_or(|id| !view.hidden.contains(id));
            let known = |row: &Value| !is_peer_hidden_provider(row.get("provider"), protocol);
            json!({
                "usageLimits": list("usageLimits", &shown),
                "usageLimitedModels": list("usageLimitedModels", &known),
                "failedModels": list("failedModels", &known),
            })
        }
        "/v1/agent-active-queues/list" => {
            let body = request.body()?;
            let named: Option<HashSet<String>> = match body.get("agentIds") {
                None => None,
                Some(Value::Array(ids)) if ids.len() <= ACTIVE_QUEUES_LIMIT && ids.iter().all(Value::is_string) => {
                    Some(ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
                }
                Some(_) => return Err(HttpError::new(400, "agentIds is invalid.")),
            };
            let ids: Vec<String> = view
                .agents
                .iter()
                .filter_map(|agent| agent.get("id").and_then(Value::as_str))
                .filter(|id| named.as_ref().is_none_or(|named| named.contains(*id)))
                .filter(|id| !view.hidden.contains(*id) && view.level(id) != "none")
                .take(ACTIVE_QUEUES_LIMIT)
                .map(str::to_string)
                .collect();
            let queues = call("agent:list-active-queues", json!(ids)).await?;
            queues_in_frame(queues.as_array().cloned().unwrap_or_default())
        }
        "/v1/conversation-files/search" => {
            let body = request.body()?;
            let mut input = json!({
                "query": string_field(&body, "query", true, 255)?,
                "limit": search_limit(&body),
            });
            if let Some(cursor) = nullable_string(&body, "cursor", 2_048)? {
                input["cursor"] = json!(cursor);
            }
            only_shown_agents(&mut input, view);
            call("agent:search-conversation-files", input).await?
        }
        "/v1/messages/search-threads" => {
            let body = request.body()?;
            let query = body.get("query").and_then(Value::as_str).unwrap_or_default().to_string();
            if codebot_team::js::js_trim(&query).is_empty() || query.encode_utf16().count() > MESSAGE_TEXT_LIMIT {
                return Err(HttpError::new(400, text("error.team.searchQueryRequired")));
            }
            let mut input = json!({ "query": query, "includeSideThreads": true });
            if let Some(agent_id) = nullable_string(&body, "agentId", 255)? {
                if view.hidden.contains(&agent_id) {
                    return Err(not_found());
                }
                input["agentId"] = json!(agent_id);
            }
            if let Some(cursor) = nullable_string(&body, "cursor", 512)? {
                input["cursor"] = json!(cursor);
            }
            let mut page = search_in_frame(agents, view, input, search_limit(&body)).await?;
            if let Some(results) = page.get_mut("results").and_then(Value::as_array_mut) {
                for result in results.iter_mut().filter_map(Value::as_object_mut) {
                    if result.get("taskId").is_none_or(Value::is_null) {
                        result.insert("taskId".into(), Value::Null);
                    }
                }
            }
            page
        }
        "/v1/channels/context/compact-availability" => {
            if !request.has(CHANNEL_CHATS) {
                return Err(HttpError::new(400, text("error.team.channelContextUnsupported")));
            }
            let body = request.body()?;
            let channel_id = string_field(&body, "channelId", false, 128)?;
            super::channels::require_visible_channel(request, Some(agents), view, &channel_id).await?;
            let state = call("agent:channels:compact-availability", json!(channel_id)).await?;
            json!({ "available": state.get("available").and_then(Value::as_bool).unwrap_or(false) })
        }
        "/v1/usage-credits/list" => {
            request.body()?;
            let usage = call("agent:get-usage", Value::Null).await?;
            let admin = can_administer_server(Some(request.member.role));
            let accounts: Vec<Value> = usage
                .get("limits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|limit| limit.get("accountId").is_none() || admin)
                .filter_map(|limit| {
                    let available = limit.get("creditsAvailable")?;
                    Some(json!({
                        "provider": limit.get("id").cloned().unwrap_or(Value::Null),
                        "accountId": limit.get("accountId").cloned().unwrap_or(json!(DEFAULT_ACCOUNT)),
                        "available": available,
                    }))
                })
                .collect();
            json!({ "accounts": accounts })
        }
        "/v1/providers/model-sources" => {
            request.body()?;
            let status = call("agent:get-status", Value::Null).await?;
            let sources: Vec<Value> = status
                .get("providers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    let source = row.get("modelSource").filter(|source| !source.is_null())?;
                    Some(json!({ "provider": row.get("id").cloned().unwrap_or(Value::Null), "source": source }))
                })
                .collect();
            json!({ "sources": sources })
        }
        _ => return Ok(None),
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}

/// `agentColorsOf(listAgents())` without the hidden agents.
fn colors(agents: &[Value], view: &AgentView, field: &str) -> Value {
    json!({ "agents": color_rows(agents, field, |id| !view.hidden.contains(id)) })
}

pub(crate) fn color_rows(agents: &[Value], field: &str, shown: impl Fn(&str) -> bool) -> Vec<Value> {
    agents
        .iter()
        .filter_map(|agent| {
            let id = agent.get("id").and_then(Value::as_str)?;
            let color = agent.get(field).filter(|color| color.as_str().is_some_and(|color| !color.is_empty()))?;
            shown(id).then(|| json!({ "agentId": id, "color": color }))
        })
        .collect()
}

/// `visibleChatColors(chatColorsOf(listAgents(), members()))`.
fn chat_colors(request: &RouteRequest<'_>, agents: &[Value], view: &AgentView) -> Value {
    let mut snapshot = colors(agents, view, "chatColor");
    let members = request.front.store().lock().list_members().unwrap_or_default();
    let rows: Vec<Value> = members
        .iter()
        .filter_map(|member| {
            let color = member.chat_color.as_deref().filter(|color| !color.is_empty())?;
            Some(json!({ "memberId": member.id, "color": color }))
        })
        .take(CHAT_COLOR_MEMBERS_LIMIT)
        .collect();
    snapshot["members"] = Value::Array(rows);
    snapshot
}

/// `inFrame(queues)`: the queues that fit in one frame (without the host's preview addresses); the others are named
/// in `omitted`.
fn queues_in_frame(queues: Vec<Value>) -> Value {
    let budget = super::threads::BODY_BUDGET;
    let omitted_ids: Vec<Value> = queues.iter().map(|queue| queue.get("agentId").cloned().unwrap_or(Value::Null)).collect();
    let mut bytes = json_bytes(&json!({ "queues": [], "omitted": omitted_ids }));
    let mut kept = Vec::new();
    let mut omitted = Vec::new();
    for queue in queues {
        let agent_id = queue.get("agentId").cloned().unwrap_or(Value::Null);
        let deliveries = queue.get("deliveries").and_then(Value::as_array).cloned().unwrap_or_default();
        if deliveries.len() > ACTIVE_QUEUE_DELIVERY_LIMIT {
            omitted.push(agent_id);
            continue;
        }
        let deliveries: Vec<Value> = deliveries
            .into_iter()
            .map(|mut delivery| {
                if let Some(attachments) = delivery.get_mut("attachments").and_then(Value::as_array_mut) {
                    for attachment in attachments.iter_mut().filter_map(Value::as_object_mut) {
                        attachment.insert("previewUrl".into(), Value::Null);
                    }
                }
                delivery
            })
            .collect();
        let mut wire = Map::new();
        wire.insert("agentId".into(), agent_id.clone());
        if queue.get("welcome") == Some(&Value::Bool(true)) {
            wire.insert("welcome".into(), Value::Bool(true));
        }
        wire.insert("deliveries".into(), Value::Array(deliveries));
        let wire = Value::Object(wire);
        let size = json_bytes(&wire) + 1;
        if bytes + size <= budget {
            bytes += size;
            kept.push(wire);
        } else {
            omitted.push(agent_id);
        }
    }
    json!({ "queues": kept, "omitted": omitted })
}

/// `searchPageWithinFrame(search, limit)`: a smaller page when the page is too large for a frame, then the largest
/// message texts are cut.
/// How many raw pages of 100 hits a limited member's search reads at most.
const LIMITED_SEARCH_RAW_PAGES: usize = 50;

fn shown_agents(view: &AgentView) -> Vec<String> {
    let mut shown: Vec<String> = view.listed.iter().filter(|id| !view.hidden.contains(*id)).cloned().collect();
    shown.sort();
    shown
}

pub(super) fn only_shown_agents(input: &mut Value, view: &AgentView) {
    if !view.admin && !view.hidden.is_empty() {
        input["agentIds"] = json!(shown_agents(view));
    }
}

/// A hit that the member may see: a hit of a limited agent needs its chat in the scope; an agent that is hidden has none.
fn readable_hit(view: &AgentView, hit: &Value) -> bool {
    let agent = hit.get("agentId").and_then(Value::as_str).unwrap_or_default();
    match view.scoped.get(agent) {
        Some(scope) => match hit.get("taskId").and_then(Value::as_str) {
            Some(task) => scope.can_read(&codebot_host_admin::project_shares::Chat::Task(task)),
            None => scope.can_read(&codebot_host_admin::project_shares::Chat::Main),
        },
        None => !view.hidden.contains(agent),
    }
}

/// The search of a member who is limited on an agent. The service pages over every chat; a page that lost hits to the
/// filter, a `total` or a `nextCursor` would tell that hidden chats match. So this reads the raw pages itself, keeps the
/// readable hits, and pages them with its own cursor (`s<number>`: the readable hits already given).
async fn limited_search(agents: &Arc<dyn TeamAgentApi>, input: &Value, view: &AgentView, limit: i64) -> Result<Value, HttpError> {
    let skip = match input.get("cursor").and_then(Value::as_str) {
        None | Some("") => 0,
        Some(cursor) => match cursor.strip_prefix('s').and_then(|number| number.parse::<usize>().ok()) {
            Some(skip) => skip,
            None => return Err(HttpError::new(400, "The search cursor is invalid.")),
        },
    };
    let limit = usize::try_from(limit).unwrap_or(1).max(1);
    let mut raw_input = input.clone();
    raw_input["limit"] = json!(100);
    raw_input.as_object_mut().map(|object| object.remove("cursor"));
    let mut kept: Vec<Value> = Vec::new();
    let mut next: Option<String> = None;
    for _ in 0..LIMITED_SEARCH_RAW_PAGES {
        let mut page_input = raw_input.clone();
        if let Some(cursor) = &next {
            page_input["cursor"] = json!(cursor);
        }
        let page = agents.call("agent:search-conversation-messages", page_input).await.map_err(http)?;
        kept.extend(page.get("results").and_then(Value::as_array).into_iter().flatten().filter(|hit| readable_hit(view, hit)).cloned());
        next = page.get("nextCursor").and_then(Value::as_str).filter(|cursor| !cursor.is_empty()).map(str::to_string);
        if next.is_none() {
            break;
        }
        if kept.len() > skip + limit {
            break;
        }
    }
    let total = kept.len();
    let results: Vec<Value> = kept.into_iter().skip(skip).take(limit).collect();
    let after = skip + results.len();
    Ok(json!({ "results": results, "total": total, "nextCursor": (after < total).then(|| format!("s{after}")) }))
}

pub(super) async fn search_in_frame(agents: &Arc<dyn TeamAgentApi>, view: &AgentView, input: Value, limit: i64) -> Result<Value, HttpError> {
    let budget = super::threads::BODY_BUDGET;
    let limited = !view.scoped.is_empty();
    let search = |limit: i64| {
        let mut input = input.clone();
        input["limit"] = json!(limit);
        if !limited {
            only_shown_agents(&mut input, view);
        }
        async move {
            if limited {
                limited_search(agents, &input, view, limit).await
            } else {
                agents.call("agent:search-conversation-messages", input).await.map_err(http)
            }
        }
    };
    let mut page = search(limit).await?;
    let mut bytes = json_bytes(&page);
    if bytes > budget {
        let mut empty = page.clone();
        empty["results"] = json!([]);
        let mut size = json_bytes(&empty);
        let mut kept = 0;
        for result in page.get("results").and_then(Value::as_array).into_iter().flatten() {
            size += json_bytes(result) + 1;
            if size > budget {
                break;
            }
            kept += 1;
        }
        page = search(kept.max(1)).await?;
        bytes = json_bytes(&page);
    }
    if bytes <= budget {
        return Ok(page);
    }
    if let Some(results) = page.get_mut("results").and_then(Value::as_array_mut) {
        let texts: Vec<String> = results
            .iter()
            .map(|result| result.pointer("/message/text").and_then(Value::as_str).unwrap_or_default().to_string())
            .collect();
        let cut = super::message_cut::text_cut(&texts, bytes - budget);
        for (result, old) in results.iter_mut().zip(texts) {
            if let Some(new_text) = cut(&old)
                && let Some(message) = result.get_mut("message").and_then(Value::as_object_mut)
            {
                message.insert("text".into(), Value::String(new_text));
            }
        }
    }
    Ok(page)
}

/// The routes that change an agent or answer for it: colours, the usage limit switch, the next model, the feedback
/// withdraw, the skill suggestion, the browser secret answers, the session settings.
async fn route_agent_changes(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let call = |channel: &'static str, payload: Value| async move { agents.call(channel, payload).await.map_err(http) };
    let path = request.path;
    let answer = match path {
        "/v1/agent-colors/set" | "/v1/chat-colors/set" => {
            let body = request.body()?;
            require_visible_body_agent(&body, view)?;
            let agent_id = string_field(&body, "agentId", false, 128)?;
            let color = match body.get("color") {
                Some(color @ (Value::Null | Value::String(_))) => color.clone(),
                _ => return Err(HttpError::new(400, "Invalid color.")),
            };
            view.require_level(&agent_id, "manage")?;
            let field = if path == "/v1/agent-colors/set" { "avatarColor" } else { "chatColor" };
            call("agent:update", json!({ "agentId": agent_id, field: color })).await?;
            let listed = call("agent:list", Value::Null).await?;
            let fresh = listed.as_array().cloned().unwrap_or_default();
            if field == "avatarColor" { colors(&fresh, view, field) } else { chat_colors(request, &fresh, view) }
        }
        "/v1/agent-usage-limit/switch" | "/v1/agent-pending-runtime/update" => {
            let body = request.body()?;
            let agent_id = listed_agent(&body, view)?;
            view.require_level(&agent_id, "manage")?;
            let switch = path == "/v1/agent-usage-limit/switch";
            let mut input = Map::new();
            input.insert("agentId".into(), json!(agent_id));
            let provider = body.get("provider");
            if switch || provider.is_some() {
                if !is_agent_provider(provider) || is_peer_hidden_provider(provider, request.protocol) {
                    return Err(HttpError::new(400, "provider is invalid."));
                }
                input.insert("provider".into(), provider.cloned().unwrap_or(Value::Null));
            }
            if switch || body.contains_key("model") {
                if !is_agent_model(body.get("model")) {
                    return Err(HttpError::new(400, "model is invalid."));
                }
                input.insert("model".into(), body["model"].clone());
            }
            if switch || body.contains_key("reasoningEffort") {
                if !is_reasoning_effort(body.get("reasoningEffort")) {
                    return Err(HttpError::new(400, "reasoningEffort is invalid."));
                }
                input.insert("reasoningEffort".into(), body["reasoningEffort"].clone());
            }
            let current = agent_of(view, &agent_id)
                .and_then(|agent| agent.get("providerAccountId"))
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_ACCOUNT)
                .to_string();
            let account = body.get("providerAccountId").and_then(Value::as_str).map(str::to_string);
            if switch {
                let account = account.unwrap_or_else(|| DEFAULT_ACCOUNT.to_string());
                if account != DEFAULT_ACCOUNT && account != current {
                    require_admin(request)?;
                }
                input.insert("providerAccountId".into(), if account == DEFAULT_ACCOUNT { Value::Null } else { json!(account) });
                input.insert("leaveUsageLimit".into(), Value::Bool(true));
            } else if let Some(account) = account {
                let agent_provider = agent_of(view, &agent_id).and_then(|agent| agent.get("provider"));
                let own_sign_in_of_new_provider =
                    account == DEFAULT_ACCOUNT && provider.is_some() && provider != agent_provider;
                if account != current && !own_sign_in_of_new_provider {
                    require_admin(request)?;
                }
                input.insert("providerAccountId".into(), if account == DEFAULT_ACCOUNT { Value::Null } else { json!(account) });
            }
            if input.len() == 1 {
                return Err(HttpError::new(400, "update is empty."));
            }
            call("agent:update", Value::Object(input)).await?;
            json!({})
        }
        "/v1/feedback/withdraw" => {
            let body = request.body()?;
            let field = |name: &str| {
                body.get(name)
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty() && value.encode_utf16().count() <= 128)
                    .map(str::to_string)
                    .ok_or_else(|| HttpError::new(400, text("error.team.requestFailed")))
            };
            let (agent_id, message_id) = (field("agentId")?, field("messageId")?);
            if view.hidden.contains(&agent_id) || !view.listed.contains(&agent_id) {
                return Err(not_found());
            }
            if !matches!(request.member.role, TeamRole::Owner) {
                return Err(HttpError::new(403, text("error.team.ownerRequired")));
            }
            let answer = call("agent:withdraw-feedback", json!({ "agentId": agent_id, "messageId": message_id })).await?;
            json!({ "status": answer.get("status").cloned().unwrap_or(Value::Null) })
        }
        "/v1/skill-suggestions/save" => {
            let body = request.body()?;
            let field = |name: &str| {
                body.get(name)
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty() && value.encode_utf16().count() <= 128)
                    .map(str::to_string)
                    .ok_or_else(|| HttpError::new(400, text("error.team.requestFailed")))
            };
            let (agent_id, message_id) = (field("agentId")?, field("messageId")?);
            if view.hidden.contains(&agent_id) || !view.listed.contains(&agent_id) {
                return Err(not_found());
            }
            view.require_level(&agent_id, "chat")?;
            call("agent:save-skill-suggestion", json!({ "agentId": agent_id, "messageId": message_id })).await?
        }
        "/v1/browser-secrets/respond" | "/v1/browser-secrets/respond-and-save" => {
            let save = path.ends_with("respond-and-save");
            if save && !request.has(BROWSER_SECRET) {
                return Err(HttpError::new(400, text("error.team.secureAuthUnsupported")));
            }
            let mut body = request.body()?;
            body.shift_remove("saveToVault");
            if save {
                body.insert("decision".into(), json!("submit"));
                body.insert("saveToVault".into(), Value::Bool(true));
            }
            if let Some(agent_id) = body.get("agentId").and_then(Value::as_str) {
                if view.hidden.contains(agent_id) || view.level(agent_id) == "none" {
                    return Err(not_found());
                }
                view.require_level(agent_id, "chat")?;
            }
            agents.call("agent:respond-to-browser-secret", Value::Object(body)).await.map_err(conflict)?;
            if !save {
                return Ok(Some(RouteAnswer::Empty(204)));
            }
            json!({})
        }
        "/v1/admin/agents/session-settings"
        | "/v1/admin/agents/session-settings/set"
        | "/v1/admin/agents/session-settings/reset" => {
            require_admin(request)?;
            let body = request.body()?;
            require_visible_body_agent(&body, view)?;
            match path {
                "/v1/admin/agents/session-settings" => {
                    call(SESSION_READ, json!(string_field(&body, "agentId", false, 128)?)).await?
                }
                "/v1/admin/agents/session-settings/set" => call(SESSION_SET, Value::Object(body)).await?,
                _ => call(SESSION_RESET, Value::Object(body)).await?,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}

/// `agentSpeed({ fastMode, ultrafast })` of an agent.
fn agent_speed(agent: Option<&Value>) -> Value {
    match agent.and_then(|agent| agent.get("fastMode")) {
        Some(Value::Bool(true)) if agent.and_then(|agent| agent.get("ultrafast")) == Some(&Value::Bool(true)) => {
            json!("ultrafast")
        }
        Some(Value::Bool(true)) => json!("fast"),
        Some(Value::Bool(false)) => json!("standard"),
        _ => Value::Null,
    }
}

/// The routes over the model list: speed and fast mode, model steering, the model listings.
async fn route_models(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    let models = || async move {
        let listed = agents.call("agent:list-models", Value::Null).await.map_err(http)?;
        Ok::<Vec<Value>, HttpError>(listed.as_array().cloned().unwrap_or_default())
    };
    let pick = |model: &Value, names: &[&str]| -> Value {
        let mut out = Map::new();
        for name in names {
            if let Some(value) = model.get(*name).filter(|value| !value.is_null() && *value != &json!("")) {
                out.insert((*name).to_string(), value.clone());
            }
        }
        Value::Object(out)
    };
    let has_tier = |model: &Value| model.get("fastServiceTier").and_then(Value::as_str).is_some_and(|tier| !tier.is_empty());
    let answer = match path {
        "/v1/agent-speed/models" | "/v1/agent-fast-mode/models" => {
            request.body()?;
            let speed = path == "/v1/agent-speed/models";
            let rows: Vec<Value> = models()
                .await?
                .iter()
                .filter(|model| has_tier(model) && (speed || model.get("provider") != Some(&json!("claude"))))
                .map(|model| {
                    let names: &[&str] = if speed {
                        &["provider", "id", "fastServiceTier", "ultrafastServiceTier"]
                    } else {
                        &["provider", "id", "fastServiceTier"]
                    };
                    pick(model, names)
                })
                .collect();
            json!({ "models": rows })
        }
        "/v1/agent-speed" | "/v1/agent-speed/update" | "/v1/agent-fast-mode" | "/v1/agent-fast-mode/update" => {
            let body = request.body()?;
            require_visible_body_agent(&body, view)?;
            let agent_id = string_field(&body, "agentId", false, 128)?;
            let read = !path.ends_with("/update");
            view.require_level(&agent_id, if read { "view" } else { "manage" })?;
            require_listed(view, &agent_id)?;
            let speed = path.starts_with("/v1/agent-speed");
            let agent = if read {
                agent_of(view, &agent_id).cloned()
            } else {
                let (fast, ultrafast) = if speed {
                    match body.get("speed").and_then(Value::as_str) {
                        Some("standard") => (false, false),
                        Some("fast") => (true, false),
                        Some("ultrafast") => (true, true),
                        _ => return Err(HttpError::new(400, "Invalid speed setting.")),
                    }
                } else {
                    match body.get("fastMode") {
                        Some(Value::Bool(fast)) => (*fast, false),
                        _ => return Err(HttpError::new(400, "Invalid fast mode setting.")),
                    }
                };
                let mut input = json!({ "agentId": agent_id, "fastMode": fast });
                if fast && ultrafast {
                    input["ultrafast"] = Value::Bool(true);
                }
                Some(agents.call("agent:update", input).await.map_err(http)?)
            };
            if speed {
                json!({ "speed": agent_speed(agent.as_ref()) })
            } else {
                json!({ "fastMode": agent.as_ref().and_then(|agent| agent.get("fastMode")).cloned().unwrap_or(Value::Null) })
            }
        }
        "/v1/model-steering/list" => {
            request.body()?;
            let rows: Vec<Value> = models()
                .await?
                .iter()
                .filter(|model| model.get("steersTurns") == Some(&Value::Bool(true)))
                .map(|model| pick(model, &["provider", "id"]))
                .collect();
            json!({ "models": rows })
        }
        "/v1/model-visibility/kept" | "/v1/model-visibility/listing" => {
            let kept = path == "/v1/model-visibility/kept";
            let rows: Vec<Value> = models()
                .await?
                .iter()
                .filter_map(|model| {
                    let listing = model.get("listing").and_then(Value::as_str)?;
                    match (kept, listing) {
                        (true, "kept") => Some(pick(model, &["provider", "id"])),
                        (false, "new" | "older") => Some(json!({
                            "provider": model.get("provider").cloned().unwrap_or(Value::Null),
                            "id": model.get("id").cloned().unwrap_or(Value::Null),
                            "listing": listing,
                        })),
                        _ => None,
                    }
                })
                .collect();
            json!({ "models": rows })
        }
        _ => return Ok(None),
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}

/// `project(profile)`: the agents of a browser profile without the hidden agents.
fn visible_ids(value: &mut Value, field: &str, view: &AgentView) {
    if let Some(ids) = value.get_mut(field).and_then(Value::as_array_mut) {
        ids.retain(|id| id.as_str().is_none_or(|id| !view.hidden.contains(id)));
    }
}

/// `redactText` of the string `field`.
fn redact(value: &mut Value, field: &str) {
    if let Some(text) = value.get(field).and_then(Value::as_str) {
        value[field] = Value::String(codebot_runtime::redaction::redact_text(text));
    }
}

/// `publicationBody`.
fn publication(value: &Value) -> Value {
    json!({
        "templateId": value.get("templateId").cloned().unwrap_or(Value::Null),
        "shareUrl": value.get("shareUrl").cloned().unwrap_or(Value::Null),
        "publishedAt": value.get("publishedAt").cloned().unwrap_or(Value::Null),
    })
}

/// `previewBody(preview)`: the texts redacted, the picture as base64, no host address.
fn preview_body(mut preview: Value) -> Value {
    let Some(fields) = preview.as_object_mut() else { return preview };
    fields.shift_remove("avatarUrl");
    let image = fields.get("avatarImage").cloned().unwrap_or(Value::Null);
    let image = match image.get("bytes").and_then(|bytes| bytes.get("$bytes")).and_then(Value::as_str) {
        Some(data) => json!({ "mimeType": image.get("mimeType").cloned().unwrap_or(Value::Null), "data": data }),
        None => Value::Null,
    };
    fields.insert("avatarImage".into(), image);
    if !fields.contains_key("updatedAt") {
        fields.insert("updatedAt".into(), Value::Null);
    }
    let publication_value = fields.get("publication").filter(|value| !value.is_null()).map(publication);
    fields.insert("publication".into(), publication_value.unwrap_or(Value::Null));
    for name in ["name", "title", "description", "skillsError"] {
        redact(&mut preview, name);
    }
    for (list, names) in [("skills", &["name", "markdown"][..]), ("routines", &["name", "instruction"][..])] {
        if let Some(items) = preview.get_mut(list).and_then(Value::as_array_mut) {
            for item in items {
                for name in names {
                    redact(item, name);
                }
            }
        }
    }
    preview
}

/// The admin routes over the app's channels: agent defaults, browser profiles and proxies, agent install, update and
/// publish, skill learning settings, model visibility and names.
async fn route_admin(
    request: &RouteRequest<'_>,
    app: &Arc<dyn TeamAppCalls>,
    view: &AgentView,
    browser: Option<&Arc<crate::browser_view::BrowserViewGateway>>,
) -> Result<RouteAnswer, HttpError> {
    let path = request.path;
    let call = |channel: &'static str, payload: Value| async move { app.call(channel, payload).await.map_err(conflict) };
    if path == "/v1/browser/tab-profiles" {
        request.body()?;
        let listed = call("agent:admin:list-browser-tab-profiles", Value::Null).await?;
        let hidden: HashSet<String> = match browser.filter(|_| !view.admin) {
            Some(browser) => {
                let mut hidden = super::browser::hidden_tabs(&browser.port().list_tabs().await, view);
                hidden.extend(browser.port().private_tabs().await);
                hidden.into_iter().collect()
            }
            None => HashSet::new(),
        };
        let tabs: Vec<Value> = listed
            .as_array()
            .into_iter()
            .flatten()
            .filter(|tab| tab.get("tabId").and_then(Value::as_str).is_none_or(|id| !hidden.contains(id)))
            .cloned()
            .collect();
        return Ok(RouteAnswer::Json(200, json!({ "tabs": tabs })));
    }
    require_admin(request)?;
    let mut body = request.body()?;
    require_visible_body_agent(&body, view)?;
    let answer = match path {
        "/v1/admin/host/model-visibility"
        | "/v1/admin/host/model-visibility/update"
        | "/v1/admin/host/model-names"
        | "/v1/admin/host/model-names/update" => {
            let call = |channel: &'static str, payload: Value| async move {
                app.call(channel, payload).await.map_err(|failure| match failure {
                    ServiceFailure::Input(message) | ServiceFailure::Failed(message) => HttpError::new(400, message),
                    ServiceFailure::Conflict(message) => HttpError::new(409, message),
                })
            };
            match path {
                "/v1/admin/host/model-visibility" | "/v1/admin/host/model-names" => {
                    call("host-admin:get-model-visibility", body.get("provider").cloned().unwrap_or(Value::Null)).await?
                }
                "/v1/admin/host/model-visibility/update" => {
                    let change = json!({
                        "provider": body.get("provider").cloned().unwrap_or(Value::Null),
                        "shown": body.get("shown").cloned().unwrap_or(Value::Null),
                    });
                    call("host-admin:set-model-visibility", change).await?
                }
                _ => {
                    let change = json!({
                        "provider": body.get("provider").cloned().unwrap_or(Value::Null),
                        "id": body.get("id").cloned().unwrap_or(Value::Null),
                        "name": body.get("name").cloned().unwrap_or(Value::Null),
                    });
                    call("host-admin:set-model-name", change).await?
                }
            }
        }
        "/v1/admin/host/skill-learning" => call("host-admin:get-skill-learning", Value::Null).await?,
        "/v1/admin/host/skill-learning/update" => {
            let mode = body.get("mode").and_then(Value::as_str).filter(|mode| SKILL_LEARNING_MODES.contains(mode));
            let Some(mode) = mode else { return Err(HttpError::new(400, "Skill learning mode is required.")) };
            call("host-admin:set-skill-learning", json!(mode)).await?
        }
        "/v1/admin/agents/defaults" | "/v1/admin/agents/defaults/update" | "/v1/admin/agents/defaults/choice" => {
            let mut overview = match path {
                "/v1/admin/agents/defaults" => call("agent:admin:get-agent-defaults", Value::Null).await?,
                "/v1/admin/agents/defaults/update" => {
                    call("agent:admin:update-agent-defaults", Value::Object(body)).await?
                }
                _ => {
                    let hidden = body.get("agentIds").and_then(Value::as_array).is_some_and(|ids| {
                        ids.iter().filter_map(Value::as_str).any(|id| view.hidden.contains(id))
                    });
                    if hidden {
                        return Err(not_found());
                    }
                    call("agent:admin:set-agent-default-choice", Value::Object(body)).await?
                }
            };
            if let Some(rows) = overview.get_mut("agents").and_then(Value::as_array_mut) {
                rows.retain(|row| row.get("agentId").and_then(Value::as_str).is_none_or(|id| !view.hidden.contains(id)));
            }
            overview
        }
        "/v1/admin/browser-profiles" => {
            let mut list = call("agent:admin:list-browser-profiles", Value::Null).await?;
            if let Some(profiles) = list.get_mut("profiles").and_then(Value::as_array_mut) {
                for profile in profiles {
                    visible_ids(profile, "agentIds", view);
                }
            }
            visible_ids(&mut list, "sharedAgentIds", view);
            list
        }
        "/v1/admin/browser-profiles/create" | "/v1/admin/browser-profiles/update" => {
            let mut profile = if path.ends_with("/create") {
                call("agent:admin:create-browser-profile", body.get("name").cloned().unwrap_or(Value::Null)).await?
            } else {
                call("agent:admin:edit-browser-profile", Value::Object(body)).await?
            };
            visible_ids(&mut profile, "agentIds", view);
            profile
        }
        "/v1/admin/browser-profiles/clear" => {
            call("agent:admin:clear-browser-data", Value::Object(body)).await?;
            json!({})
        }
        "/v1/admin/browser-profiles/delete" => {
            call("agent:admin:delete-browser-profile", body.get("profileId").cloned().unwrap_or(Value::Null)).await?;
            json!({})
        }
        "/v1/admin/agents/browser-profile" => {
            let agent_id = string_field(&body, "agentId", false, 128)?;
            require_listed(view, &agent_id)?;
            call("agent:admin:get-browser-profile", json!(agent_id)).await?
        }
        "/v1/admin/agents/browser-profile/update" => {
            call("agent:admin:update-browser-profile", Value::Object(body)).await?
        }
        "/v1/admin/browser-proxies" => {
            let mut list = call("agent:admin:list-browser-proxies", Value::Null).await?;
            if let Some(computers) = list.get_mut("computers").and_then(Value::as_array_mut) {
                for computer in computers.iter_mut() {
                    let mine = computer.get("memberId").and_then(Value::as_str) == Some(request.member.id.as_str());
                    computer["mine"] = Value::Bool(mine);
                }
            }
            list
        }
        "/v1/admin/browser-proxies/save" => call("agent:admin:save-browser-proxy", Value::Object(body)).await?,
        "/v1/admin/browser-proxies/delete" => {
            call("agent:admin:delete-browser-proxy", Value::Object(body)).await?;
            json!({})
        }
        "/v1/admin/browser-profiles/proxy" => {
            call("agent:admin:set-browser-profile-proxy", Value::Object(body)).await?;
            json!({})
        }
        // `saveOwnComputer(memberId)`: a proxy through the member's own computer needs the browser egress bridge,
        // which this host does not run.
        "/v1/admin/browser-proxies/computer" => return Err(HttpError::new(400, text("error.team.agentSettingsUnsupported"))),
        "/v1/admin/agents/install-marketplace" | "/v1/admin/agents/install-template" | "/v1/admin/agents/update-marketplace" => {
            let added = match path {
                "/v1/admin/agents/install-marketplace" => {
                    let mut input = Map::new();
                    for name in ["listingId", "timezone", "receiptId", "acceptSkillUpdates"] {
                        if let Some(value) = body.get(name) {
                            input.insert(name.into(), value.clone());
                        }
                    }
                    call("agent:admin:add-marketplace-agent", Value::Object(input)).await?
                }
                "/v1/admin/agents/install-template" => call("agent:admin:add-template-agent", Value::Object(body)).await?,
                _ => {
                    if body.get("agentId").is_none_or(Value::is_null) {
                        return Err(HttpError::new(400, text("error.team.agentUpdateTargetRequired")));
                    }
                    body.insert("receiptId".into(), json!(uuid::Uuid::new_v4().to_string()));
                    call("agent:admin:add-marketplace-agent", Value::Object(body)).await?
                }
            };
            json!({ "agentId": added.get("id").cloned().unwrap_or(Value::Null), "name": added.get("name").cloned().unwrap_or(Value::Null) })
        }
        "/v1/admin/agents/template-preview" | "/v1/admin/agents/template-publish" | "/v1/admin/agents/template-unpublish" => {
            let agent_id = string_field(&body, "agentId", false, 128)?;
            let redacted = |failure: ServiceFailure| match conflict(failure) {
                error if error.status == 409 => {
                    HttpError::new(409, codebot_runtime::redaction::redact_text(&error.message))
                }
                error => error,
            };
            match path {
                "/v1/admin/agents/template-preview" => {
                    let preview = app.call("agent:admin:preview-template", json!(agent_id)).await.map_err(redacted)?;
                    preview_body(preview)
                }
                "/v1/admin/agents/template-publish" => {
                    let card = match body.get("card") {
                        Some(Value::String(data)) => json!({ "$bytes": data }),
                        Some(other) => other.clone(),
                        None => Value::Null,
                    };
                    let input = json!({ "agentId": agent_id, "card": card });
                    let published = app.call("agent:admin:publish-template", input).await.map_err(redacted)?;
                    publication(&published)
                }
                _ => {
                    app.call("agent:admin:unpublish-template", json!(agent_id)).await.map_err(redacted)?;
                    json!({})
                }
            }
        }
        _ => return Err(HttpError::new(400, text("error.team.requestFailed"))),
    };
    Ok(RouteAnswer::Json(200, answer))
}
