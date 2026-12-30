//! The channel routes of `route-channels.ts`: the list, the page, the commands (as the member), delete, the channel
//! picture (`channel-picture-v1`), and the channel memories and routines. A page fits in one WebRTC frame (fewer
//! messages, only the page's tasks, then cut texts), and a peer gets the first 2,000 units of the instructions (a save
//! of those cut instructions keeps the stored ones). A member sees a channel when one of its
//! agents is visible to them (or it has no agents); an owner or admin sees every channel.
use std::collections::HashSet;
use std::sync::Arc;

use codebot_team::auth::can_administer_server;
use codebot_team::error::HttpError;
use codebot_team::host::string_field;
use codebot_team::server::HttpResponse;
use serde_json::{Map, Value, json};

use super::agent_view::AgentView;
use super::agents::{Caller, TeamAgentApi};
use super::channel_people::reader_since;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::text;

/// The capabilities these routes serve.
pub const CAPABILITIES: &[&str] = &[
    "channel-chats-v1",
    "channel-delete-v1",
    "channel-picture-v1",
    "channel-task-cancel-v1",
    "channel-task-waits-v1",
    "channel-page-tasks-v1",
    "channel-attention-v1",
    "channel-browser-v1",
    "channel-isolation-v1",
];

const CHATS_CAPABILITY: &str = "channel-chats-v1";
const DELETE_CAPABILITY: &str = "channel-delete-v1";
const PICTURE_CAPABILITY: &str = "channel-picture-v1";
const TASK_CANCEL_CAPABILITY: &str = "channel-task-cancel-v1";
const CLOSED_AGENTS: &str = "closedAgentIds";
const IMAGE_ROUTE: &str = "/v1/channels/image";
/// `AVATAR_IMAGE_LIMITS.storedBytes`.
const IMAGE_BYTES_LIMIT: usize = 512 * 1024;
const IMAGE_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp"];

/// The settings routes and the channel they call.
fn settings_channel(path: &str) -> Option<&'static str> {
    Some(match path {
        "/v1/channels/memories" => "agent:channel-memories:list",
        "/v1/channels/memories/create" => "agent:channel-memories:create",
        "/v1/channels/memories/update" => "agent:channel-memories:update",
        "/v1/channels/memories/delete" => "agent:channel-memories:delete",
        "/v1/channels/memories/clear" => "agent:channel-memories:clear",
        "/v1/channels/routines" => "agent:channel-routines:list",
        "/v1/channels/routines/create" => "agent:channel-routines:create",
        "/v1/channels/routines/update" => "agent:channel-routines:update",
        "/v1/channels/routines/delete" => "agent:channel-routines:delete",
        "/v1/channels/routines/test" => "agent:channel-routines:test",
        "/v1/channels/routines/runs" => "agent:channel-routines:runs",
        _ => return None,
    })
}

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

fn members(channel: &Value) -> Vec<String> {
    channel
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|member| member.get("agentId").and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// The one agent whose browser the channel uses (`{ kind: "member", agentId }`).
fn browser_agent(channel: &Value) -> Option<&str> {
    let browser = channel.get("browser").filter(|browser| browser.get("kind").and_then(Value::as_str) == Some("member"))?;
    browser.get("agentId").and_then(Value::as_str)
}

/// `seesChannel(members, hiddenAgentIds)`.
fn sees_channel(channel: &Value, hidden: &HashSet<String>) -> bool {
    sees_channel_by(channel, &|id| hidden.contains(id))
}

pub(crate) fn sees_channel_by(channel: &Value, is_hidden: &dyn Fn(&str) -> bool) -> bool {
    let ids = members(channel);
    if !super::channel_people::person_ids(channel).is_empty() {
        return true;
    }
    ids.is_empty() || ids.iter().any(|id| !is_hidden(id))
}

/// `hiddenAuthor(message, hiddenAgentIds)`.
fn hidden_author(item: &Value, hidden: &HashSet<String>) -> bool {
    let author = item.pointer("/message/author").or_else(|| item.get("author"));
    author.is_some_and(|author| {
        author.get("kind").and_then(Value::as_str) == Some("agent")
            && author.get("id").and_then(Value::as_str).is_some_and(|id| hidden.contains(id))
    })
}

fn is_released_routine(routine: &Value) -> bool {
    routine.pointer("/trigger/schedule/kind").and_then(Value::as_str) != Some("once")
}

fn may_chat(view: &AgentView, agent_id: &str) -> bool {
    !view.hidden.contains(agent_id) && view.require_level(agent_id, "chat").is_ok()
}

fn may_manage(view: &AgentView, agent_id: &str) -> bool {
    !view.hidden.contains(agent_id) && view.require_level(agent_id, "manage").is_ok()
}

fn draft_changes_instructions(body: &Map<String, Value>, stored: &Value) -> bool {
    let instructions = |channel: &Value| channel.get("instructions").and_then(Value::as_str).unwrap_or_default().to_string();
    body.get("draft").is_some_and(|draft| instructions(draft) != instructions(stored))
}

fn has_folders(channel: &Value) -> bool {
    channel.get("folders").and_then(Value::as_array).is_some_and(|folders| !folders.is_empty())
}

struct Channels<'a> {
    agents: &'a Arc<dyn TeamAgentApi>,
    caller: Caller,
}

impl Channels<'_> {
    async fn op(&self, op: &str, payload: Value) -> Result<Value, HttpError> {
        self.agents.channels(op, payload, &self.caller).await.map_err(http)
    }

    /// The stored channel, or `None` when the host does not have it.
    async fn stored(&self, channel_id: &str) -> Result<Option<Value>, HttpError> {
        let channel = self.op("get", json!(channel_id)).await?;
        Ok((!channel.is_null()).then_some(channel))
    }

    /// `requireVisibleChannel(channels, channelId, hiddenAgentIds)`. A chat of people is also closed to everyone who is
    /// not one of its people, the owner and the admins included (plan 020).
    async fn require_visible(&self, channel_id: &str, hidden: &HashSet<String>) -> Result<Option<Value>, HttpError> {
        let stored = self.stored(channel_id).await?;
        if let Some(channel) = &stored
            && ((!hidden.is_empty() && !sees_channel(channel, hidden)) || reader_since(channel, &self.caller.id).is_none())
        {
            return Err(HttpError::new(404, text("error.backend.channelNotFound")));
        }
        Ok(stored)
    }

    async fn made_by_caller(&self, channel_id: &str) -> Result<bool, HttpError> {
        Ok(self.op("made", json!(channel_id)).await? == Value::Bool(true))
    }

    async fn require_chat(&self, view: &AgentView, channel: &Value, channel_id: &str) -> Result<(), HttpError> {
        if view.admin || !super::channel_people::person_ids(channel).is_empty() {
            return Ok(());
        }
        let ids = members(channel);
        let allowed = if ids.is_empty() { self.made_by_caller(channel_id).await? } else { ids.iter().any(|id| may_chat(view, id)) };
        if allowed {
            return Ok(());
        }
        Err(HttpError::new(403, text("error.team.agentViewOnly")))
    }

    async fn require_manage(&self, view: &AgentView, channel: &Value, channel_id: &str) -> Result<(), HttpError> {
        if view.admin {
            return Ok(());
        }
        let ids = members(channel);
        let of_people = !super::channel_people::person_ids(channel).is_empty();
        let allowed = if ids.is_empty() {
            of_people || self.made_by_caller(channel_id).await?
        } else {
            ids.iter().all(|id| may_manage(view, id))
        };
        if allowed {
            return Ok(());
        }
        Err(HttpError::new(403, text("error.team.agentManageDenied")))
    }
}

/// `requireVisibleChannel(channels, channelId, hiddenAgentIds)` for another route group (the member's view; an owner
/// or admin sees every channel).
pub async fn require_visible_channel(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
    channel_id: &str,
) -> Result<(), HttpError> {
    visible_channel(request, agents, view, channel_id).await.map(|_| ())
}

async fn visible_channel(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
    channel_id: &str,
) -> Result<Option<Value>, HttpError> {
    let Some(agents) = agents else { return Ok(None) };
    // An owner or admin sees every channel with agents, but not a chat of people that is not theirs.
    let empty = HashSet::new();
    let hidden = if can_administer_server(Some(request.member.role)) { &empty } else { &view.hidden };
    let channels = Channels { agents, caller: Caller::of(request.member) };
    channels.require_visible(channel_id, hidden).await
}

pub async fn require_usable_channel(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
    channel_id: &str,
) -> Result<(), HttpError> {
    let stored = visible_channel(request, agents, view, channel_id).await?;
    let (Some(agents), Some(channel)) = (agents, stored) else { return Ok(()) };
    Channels { agents, caller: Caller::of(request.member) }.require_chat(view, &channel, channel_id).await
}

pub async fn require_managed_channel(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
    channel_id: &str,
) -> Result<(), HttpError> {
    let stored = visible_channel(request, agents, view, channel_id).await?;
    let (Some(agents), Some(channel)) = (agents, stored) else { return Ok(()) };
    Channels { agents, caller: Caller::of(request.member) }.require_manage(view, &channel, channel_id).await
}

/// `routeChannels`; `None` when no route matches.
pub async fn route_channels(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let method = request.method;
    let path = request.path;
    let list = method == "GET" && path == "/v1/channels";
    let read = method == "POST" && path == "/v1/channels/read";
    let command = method == "POST" && path == "/v1/channels/commands";
    let remove = method == "POST" && path == "/v1/channels/delete";
    let settings = method == "POST" && settings_channel(path).is_some();
    let image = matches!(method, "GET" | "PUT" | "DELETE") && path == IMAGE_ROUTE && request.has(PICTURE_CAPABILITY);
    if !list && !read && !command && !remove && !settings && !image {
        return Ok(None);
    }
    let Some(agents) = agents.filter(|_| request.has(CHATS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.channelsUnsupported")));
    };
    let admin = can_administer_server(Some(request.member.role));
    let empty = HashSet::new();
    let channel_hidden = if admin { &empty } else { &view.hidden };
    let channels = Channels { agents, caller: Caller::of(request.member) };
    if image {
        return route_image(request, &channels, view, channel_hidden).await.map(Some);
    }
    if list {
        let listed = channels.op("list", Value::Null).await?;
        let shown: Vec<Value> = listed
            .as_array()
            .into_iter()
            .flatten()
            .filter(|channel| sees_channel(channel, channel_hidden) && reader_since(channel, &channels.caller.id).is_some())
            .map(|channel| peer_channel(channel.clone()))
            .collect();
        return Ok(Some(RouteAnswer::Json(200, Value::Array(shown))));
    }
    if read {
        let body = request.body()?;
        let channel_id = string_field(&body, "channelId", false, 128)?;
        channels.require_visible(&channel_id, channel_hidden).await?;
        let newest = body.get("beforeSequence").is_none_or(Value::is_null);
        let page = channels.op("read", Value::Object(body)).await?;
        let page = sized_page(request, &channels, &channel_id, page, newest, &view.hidden, channel_hidden).await?;
        return Ok(Some(RouteAnswer::Json(200, page)));
    }
    if remove {
        if !request.has(DELETE_CAPABILITY) {
            return Err(HttpError::new(400, text("error.team.channelDeleteUnsupported")));
        }
        if !admin {
            return Err(HttpError::new(403, text("error.team.membersCannotDeleteChannels")));
        }
        let body = request.body()?;
        let channel_id = string_field(&body, "channelId", false, 128)?;
        channels.require_visible(&channel_id, channel_hidden).await?;
        agents.call("agent:channels:delete", json!(channel_id)).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Empty(204)));
    }
    if settings {
        let body = request.body()?;
        let channel_id = string_field(&body, "channelId", false, 128)?;
        if let Some(stored) = channels.require_visible(&channel_id, channel_hidden).await? {
            match path {
                "/v1/channels/memories" | "/v1/channels/routines" | "/v1/channels/routines/runs" => {}
                _ => channels.require_manage(view, &stored, &channel_id).await?,
            }
        }
        return route_settings(agents, &channels.caller, path, body, &channel_id).await.map(Some);
    }
    let mut body = request.body()?;
    let channel_id = string_field(&body, "channelId", false, 128)?;
    let stored = channels.require_visible(&channel_id, channel_hidden).await?;
    let kind = body.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
    if kind == "archive" && !admin {
        return Err(HttpError::new(403, text("error.team.membersCannotArchiveChannels")));
    }
    if kind == "restore" && !admin {
        return Err(HttpError::new(403, text("error.team.membersCannotRestoreChannels")));
    }
    if kind != "read"
        && let Some(stored) = &stored
    {
        channels.require_chat(view, stored, &channel_id).await?;
    }
    if kind == "cancel" && !request.has(TASK_CANCEL_CAPABILITY) {
        return Err(HttpError::new(400, text("error.team.channelTaskCancelUnsupported")));
    }
    body.remove(CLOSED_AGENTS);
    if let Some(stored) = stored.as_ref().filter(|_| !admin) {
        let of_people = !super::channel_people::person_ids(stored).is_empty();
        let closed: Vec<String> = members(stored)
            .into_iter()
            .filter(|id| view.scoped.contains_key(id) || !may_chat(view, id))
            .collect();
        if of_people || !closed.is_empty() {
            body.insert(CLOSED_AGENTS.into(), json!(closed));
        }
    }
    if kind == "save" {
        let stored_members: HashSet<String> = stored.as_ref().map(members).unwrap_or_default().into_iter().collect();
        let draft_members: Vec<String> = body
            .get("draft")
            .and_then(|draft| draft.get("members"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|member| member.get("agentId").and_then(Value::as_str).map(str::to_string))
            .collect();
        for agent_id in &draft_members {
            if stored_members.contains(agent_id) {
                continue;
            }
            if view.hidden.contains(agent_id) {
                return Err(HttpError::new(404, text("error.team.agentNotFound")));
            }
            view.require_level(agent_id, "chat")?;
            if !admin && stored.as_ref().is_some_and(has_folders) {
                return Err(HttpError::new(403, text("error.team.channelFoldersAddAgent")));
            }
        }
        // The agent whose browser the channel uses: the same rule when the choice changes.
        if let Some(agent_id) = body.get("draft").and_then(browser_agent)
            && stored.as_ref().and_then(browser_agent) != Some(agent_id)
        {
            if view.hidden.contains(agent_id) {
                return Err(HttpError::new(404, text("error.team.agentNotFound")));
            }
            view.require_level(agent_id, "chat")?;
        }
        if let Some(people) = body.get("draft").and_then(|draft| draft.get("people")) {
            super::channel_people::require_known_people(request, agents, &channel_id, people).await?;
            if let Some(stored) = stored.as_ref().filter(|_| people.as_array().is_some_and(|list| !list.is_empty())) {
                super::channel_people::require_manager_for_conversion(admin, stored)?;
            }
        }
        if let Some(stored) = &stored {
            keep_hidden_members(&mut body, stored, &view.hidden);
            keep_long_instructions(&mut body, stored);
            if draft_changes_instructions(&body, stored) {
                channels.require_manage(view, stored, &channel_id).await?;
            }
        }
    }
    let changed = channels.op("command", Value::Object(body)).await?;
    Ok(Some(RouteAnswer::Json(200, peer_channel(changed))))
}

/// `keepHiddenMembers(input, channels, hiddenAgentIds)`: a save keeps the members, the lead and the browser agent that
/// the member cannot see (their client shows no lead and no browser).
fn keep_hidden_members(body: &mut Map<String, Value>, stored: &Value, hidden: &HashSet<String>) {
    if hidden.is_empty() {
        return;
    }
    let Some(draft) = body.get_mut("draft").and_then(Value::as_object_mut) else { return };
    let named: HashSet<String> = draft
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|member| member.get("agentId").and_then(Value::as_str).map(str::to_string))
        .collect();
    let kept: Vec<Value> = stored
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|member| {
            member
                .get("agentId")
                .and_then(Value::as_str)
                .is_some_and(|id| hidden.contains(id) && !named.contains(id))
        })
        .cloned()
        .collect();
    if let Some(Value::Array(list)) = draft.get_mut("members") {
        list.extend(kept);
    }
    let stored_lead = stored.get("leadAgentId").and_then(Value::as_str);
    if draft.get("leadAgentId").is_none_or(Value::is_null)
        && let Some(lead) = stored_lead.filter(|lead| hidden.contains(*lead))
    {
        draft.insert("leadAgentId".into(), json!(lead));
    }
    if draft.get("browser").and_then(|browser| browser.get("kind")).and_then(Value::as_str) == Some("none")
        && browser_agent(stored).is_some_and(|agent_id| hidden.contains(agent_id))
    {
        draft.insert("browser".into(), stored["browser"].clone());
    }
}

/// `routeChannelSettings`: the channel memories and routines.
async fn route_settings(
    agents: &Arc<dyn TeamAgentApi>,
    caller: &Caller,
    path: &str,
    body: Map<String, Value>,
    channel_id: &str,
) -> Result<RouteAnswer, HttpError> {
    let channel = settings_channel(path).unwrap_or_default();
    let call = |payload: Value| async move { agents.call(channel, payload).await.map_err(http) };
    let call_as = |payload: Value| async move { agents.call_as(channel, payload, caller).await.map_err(http) };
    let once = |body: &Map<String, Value>| body.get("schedule").and_then(|schedule| schedule.get("kind")).and_then(Value::as_str) == Some("once");
    Ok(match path {
        "/v1/channels/memories" => RouteAnswer::Json(200, call(json!(channel_id)).await?),
        "/v1/channels/memories/create" => RouteAnswer::Json(201, call(Value::Object(body)).await?),
        "/v1/channels/memories/update" => RouteAnswer::Json(200, call(Value::Object(body)).await?),
        "/v1/channels/memories/delete" => {
            call(Value::Object(body)).await?;
            RouteAnswer::Empty(204)
        }
        "/v1/channels/memories/clear" => {
            call(json!(channel_id)).await?;
            RouteAnswer::Empty(204)
        }
        "/v1/channels/routines" => {
            let routines = call(json!(channel_id)).await?;
            let shown = routines.as_array().into_iter().flatten().filter(|routine| is_released_routine(routine)).cloned().collect();
            RouteAnswer::Json(200, Value::Array(shown))
        }
        "/v1/channels/routines/create" => {
            if once(&body) {
                return Err(HttpError::new(400, text("error.backend.routineScheduleInvalid")));
            }
            RouteAnswer::Json(201, call_as(Value::Object(body)).await?)
        }
        "/v1/channels/routines/update" => {
            if once(&body) {
                return Err(HttpError::new(400, text("error.backend.routineScheduleInvalid")));
            }
            let routine_id = body.get("routineId").and_then(Value::as_str).unwrap_or_default().to_string();
            let routines = agents.call("agent:channel-routines:list", json!(channel_id)).await.map_err(http)?;
            let unreleased = routines.as_array().into_iter().flatten().any(|routine| {
                routine.get("id").and_then(Value::as_str) == Some(routine_id.as_str()) && !is_released_routine(routine)
            });
            if unreleased {
                return Err(HttpError::new(404, text("error.backend.routineGone")));
            }
            RouteAnswer::Json(200, call_as(Value::Object(body)).await?)
        }
        "/v1/channels/routines/delete" => {
            call(Value::Object(body)).await?;
            RouteAnswer::Empty(204)
        }
        "/v1/channels/routines/test" => RouteAnswer::Json(201, call(Value::Object(body)).await?),
        _ => RouteAnswer::Json(200, call(Value::Object(body)).await?),
    })
}

/// `routeChannelImage`.
async fn route_image(
    request: &RouteRequest<'_>,
    channels: &Channels<'_>,
    view: &AgentView,
    hidden: &HashSet<String>,
) -> Result<RouteAnswer, HttpError> {
    let id = request.query.iter().find(|(key, _)| key == "channelId").map(|(_, value)| value.clone()).unwrap_or_default();
    if id.is_empty() || id.encode_utf16().count() > 128 {
        return Err(HttpError::new(400, "channelId is required."));
    }
    let Some(stored) = channels.require_visible(&id, hidden).await? else {
        return Err(HttpError::new(404, text("error.backend.channelNotFound")));
    };
    if request.method != "GET" {
        channels.require_chat(view, &stored, &id).await?;
    }
    match request.method {
        "GET" => {
            let file = channels.op("image", json!(id)).await?;
            let wanted = request.query.iter().find(|(key, _)| key == "v").map(|(_, value)| value.as_str());
            if file.is_null() || file.get("version").and_then(Value::as_str) != wanted {
                return Err(HttpError::new(404, text("error.team.avatarNotFound")));
            }
            let path = file.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
            let bytes =
                tokio::fs::read(&path).await.map_err(|_| HttpError::new(404, text("error.team.avatarNotFound")))?;
            let mime_type = file.get("mimeType").and_then(Value::as_str).unwrap_or("image/png").to_string();
            let headers = vec![
                ("content-type".to_string(), mime_type),
                ("content-length".to_string(), bytes.len().to_string()),
                ("cache-control".to_string(), "private, max-age=31536000, immutable".to_string()),
                ("x-content-type-options".to_string(), "nosniff".to_string()),
            ];
            Ok(RouteAnswer::Raw(HttpResponse { status: 200, headers, body: bytes, accept: None }))
        }
        "DELETE" => {
            let changed = channels.agents.call("agent:channels:set-image", json!({ "channelId": id, "image": null }));
            Ok(RouteAnswer::Json(200, peer_channel(changed.await.map_err(http)?)))
        }
        _ => {
            let mime_type = request
                .header("content-type")
                .and_then(|value| value.split(';').next())
                .map(str::trim)
                .unwrap_or_default()
                .to_string();
            if !IMAGE_MIME_TYPES.contains(&mime_type.as_str()) {
                return Err(HttpError::new(415, text("error.team.avatarType")));
            }
            let Some(bytes) = request.raw_body().filter(|bytes| bytes.len() <= IMAGE_BYTES_LIMIT) else {
                return Err(HttpError::new(413, text("error.remote.fileTooLarge")));
            };
            use base64::Engine;
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            let input = json!({ "channelId": id, "image": { "mimeType": mime_type, "bytes": { "$bytes": encoded } } });
            let changed = channels.agents.call("agent:channels:set-image", input).await.map_err(|failure| match failure {
                ServiceFailure::Input(_) => HttpError::new(400, text("error.team.logoInvalid")),
                other => http(other),
            })?;
            Ok(RouteAnswer::Json(200, peer_channel(changed)))
        }
    }
}

/// `INPUT_LIMITS.agentDescription`: what a peer's channel form keeps of the instructions.
const INSTRUCTIONS_LIMIT: usize = 2_000;

/// `peerInstructions(text)`: the first 2,000 UTF-16 units (a cut surrogate pair is dropped).
fn peer_instructions(text: &str) -> String {
    super::js_slice(text, INSTRUCTIONS_LIMIT)
}

/// `peerChannel(channel)`: the channel with the instructions a peer's form can hold.
fn peer_channel(mut channel: Value) -> Value {
    let cut = channel.get("instructions").and_then(Value::as_str).map(|text| (text.to_string(), peer_instructions(text)));
    if let Some((text, cut)) = cut
        && cut != text
    {
        channel["instructions"] = Value::String(cut);
    }
    channel
}

/// `keepLongInstructions(input, channels)`: a save whose instructions are the cut ones of the stored channel keeps the
/// stored instructions.
fn keep_long_instructions(body: &mut Map<String, Value>, stored: &Value) {
    let Some(stored) = stored.get("instructions").and_then(Value::as_str) else { return };
    if stored.encode_utf16().count() <= INSTRUCTIONS_LIMIT {
        return;
    }
    let Some(draft) = body.get_mut("draft").and_then(Value::as_object_mut) else { return };
    if draft.get("instructions").and_then(Value::as_str) == Some(peer_instructions(stored).as_str()) {
        draft.insert("instructions".into(), Value::String(stored.to_string()));
    }
}

/// `CHANNEL_TASK_WAITS_CAPABILITY`, `SETTING_LINK_MARKERS_CAPABILITY`, `CHANNEL_PAGE_TASKS_CAPABILITY` (the seen
/// dependencies of `channel-seen-subtasks-v1` are removed by the route codec for an older peer).
const TASK_WAITS: &str = "channel-task-waits-v1";
const SETTING_LINKS: &str = "setting-link-markers-v1";
const PAGE_TASKS: &str = "channel-page-tasks-v1";
/// `SETTING_LINK_ITEM_TYPE_PREFIX`.
const SETTING_LINK_PREFIX: &str = "setting-link:";

/// `settingLinkEvent(message) !== null`.
fn setting_link(message: &Value) -> bool {
    let field = |name: &str| message.get(name).and_then(Value::as_str);
    field("author") == Some("system")
        && field("source") == Some("system")
        && field("status") == Some("completed")
        && field("itemType").is_some_and(|kind| kind.len() > SETTING_LINK_PREFIX.len() && kind.starts_with(SETTING_LINK_PREFIX))
}

/// `channelPageTasks(tasks, messages)`: the tasks of open runs and the tasks of the page's messages.
fn page_tasks(tasks: &[Value], messages: &[Value]) -> Vec<Value> {
    let finished = |task: &Value| matches!(task.get("state").and_then(Value::as_str), Some("completed" | "cancelled"));
    let open_runs: HashSet<&str> =
        tasks.iter().filter(|task| !finished(task)).filter_map(|task| task.get("rootTaskId").and_then(Value::as_str)).collect();
    let task_ids: HashSet<&str> = messages.iter().filter_map(|item| item.get("taskId").and_then(Value::as_str)).collect();
    let message_ids: HashSet<&str> = messages.iter().filter_map(|item| item.get("id").and_then(Value::as_str)).collect();
    tasks
        .iter()
        .filter(|task| {
            let id = task.get("id").and_then(Value::as_str).unwrap_or_default();
            let request = task.get("requestMessageId").and_then(Value::as_str).unwrap_or_default();
            task.get("rootTaskId").and_then(Value::as_str).is_some_and(|root| open_runs.contains(root))
                || task_ids.contains(id)
                || message_ids.contains(request)
        })
        .cloned()
        .collect()
}

fn json_bytes(value: &Value) -> usize {
    codebot_team::js::stringify(value).len()
}

/// The page of `routeChannels` read: the newest messages that fit in one WebRTC frame (100, then 50, ...), only the
/// tasks of the page when that is needed, the visible waits, and the message texts cut when one message is too large.
pub(crate) async fn guest_sized_page(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    caller: Caller,
    channel_id: &str,
    page: Value,
) -> Result<Value, HttpError> {
    let none = HashSet::new();
    sized_page(request, &Channels { agents, caller }, channel_id, page, false, &none, &none).await
}

async fn sized_page(
    request: &RouteRequest<'_>,
    channels: &Channels<'_>,
    channel_id: &str,
    mut newest: Value,
    newest_page: bool,
    hidden: &HashSet<String>,
    channel_hidden: &HashSet<String>,
) -> Result<Value, HttpError> {
    let budget = super::threads::BODY_BUDGET;
    let fields = newest.as_object_mut().map(std::mem::take).unwrap_or_default();
    let mut base_fields = fields.clone();
    for key in ["olderCount", "oldestAt", "waits"] {
        base_fields.remove(key);
    }
    let messages: Vec<Value> = fields.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let tasks: Vec<Value> = fields.get("tasks").and_then(Value::as_array).cloned().unwrap_or_default();
    let had_older = !fields.get("olderCursor").is_none_or(Value::is_null);
    let waits = if request.has(TASK_WAITS) && newest_page {
        visible_waits(channels, fields.get("waits").and_then(Value::as_array).cloned().unwrap_or_default(), hidden, channel_hidden)
            .await?
    } else {
        Vec::new()
    };
    let setting_links = request.has(SETTING_LINKS);
    let page_tasks_only = request.has(PAGE_TASKS);
    let with_waits = |mut page: Map<String, Value>| {
        let task_ids: HashSet<&str> = page
            .get("tasks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|task| task.get("id").and_then(Value::as_str))
            .collect();
        let kept: Vec<Value> = waits
            .iter()
            .filter(|wait| wait.get("taskId").and_then(Value::as_str).is_some_and(|id| task_ids.contains(id)))
            .cloned()
            .collect();
        if !kept.is_empty() {
            page.insert("waits".into(), Value::Array(kept));
        }
        Value::Object(page)
    };
    let mut limit = 100usize;
    loop {
        let start = messages.len().saturating_sub(limit);
        let window = &messages[start..];
        let has_older = had_older || messages.len() > limit;
        let older_cursor = if has_older { window.first().and_then(|item| item.get("sequence")).cloned() } else { None };
        let shown: Vec<Value> = window
            .iter()
            .filter(|item| {
                !hidden_author(item, hidden)
                    && (setting_links || !item.get("message").is_some_and(setting_link))
            })
            .cloned()
            .collect();
        let mut base = base_fields.clone();
        let base_tasks = if page_tasks_only { page_tasks(&tasks, &shown) } else { tasks.clone() };
        base.insert("tasks".into(), Value::Array(base_tasks.clone()));
        base.insert("olderCursor".into(), older_cursor.clone().unwrap_or(Value::Null));
        if let Some(channel) = base.get("channel").cloned() {
            base.insert("channel".into(), peer_channel(channel));
        }
        base.insert("messages".into(), Value::Array(shown.clone()));
        let mut extent: Option<Value> = None;
        let mut sized = async |value: Value| -> Result<(Value, usize), HttpError> {
            let mut page = value;
            if let Some(cursor) = older_cursor.as_ref().and_then(Value::as_i64) {
                if extent.is_none() {
                    extent = Some(channels.op("extent", json!({ "channelId": channel_id, "before": cursor })).await?);
                }
                if let (Some(page), Some(Value::Object(extent))) = (page.as_object_mut(), extent.as_ref()) {
                    for (key, value) in extent {
                        page.insert(key.clone(), value.clone());
                    }
                }
            }
            let bytes = json_bytes(&page);
            Ok((page, bytes))
        };
        let mut body = with_waits(base.clone());
        let mut bytes = json_bytes(&body);
        if bytes <= budget {
            (body, bytes) = sized(body).await?;
        }
        if bytes > budget {
            let mut trimmed = base.clone();
            trimmed.insert("tasks".into(), Value::Array(page_tasks(&base_tasks, &shown)));
            body = with_waits(trimmed);
            bytes = json_bytes(&body);
            if bytes <= budget || limit == 1 {
                (body, bytes) = sized(body).await?;
            }
        }
        if bytes <= budget {
            return Ok(body);
        }
        if limit == 1 {
            let excess = bytes - budget;
            if let Some(items) = body.get_mut("messages").and_then(Value::as_array_mut) {
                let texts: Vec<String> = items
                    .iter()
                    .map(|item| item.pointer("/message/text").and_then(Value::as_str).unwrap_or_default().to_string())
                    .collect();
                let cut = super::message_cut::text_cut(&texts, excess);
                for (item, text) in items.iter_mut().zip(texts) {
                    if let Some(new_text) = cut(&text)
                        && let Some(message) = item.get_mut("message").and_then(Value::as_object_mut)
                    {
                        message.insert("text".into(), Value::String(new_text));
                    }
                }
            }
            return Ok(body);
        }
        limit /= 2;
    }
}

/// `visibleWaits(channels, waits, hiddenAgentIds, channelHiddenAgentIds)`.
async fn visible_waits(
    channels: &Channels<'_>,
    waits: Vec<Value>,
    hidden: &HashSet<String>,
    channel_hidden: &HashSet<String>,
) -> Result<Vec<Value>, HttpError> {
    let mut kept = Vec::new();
    for wait in waits {
        if wait.get("agentId").and_then(Value::as_str).is_some_and(|id| hidden.contains(id)) {
            continue;
        }
        if wait.get("reason").and_then(Value::as_str) == Some("agent-busy") {
            let other = wait.get("channelId").and_then(Value::as_str).unwrap_or_default().to_string();
            let visible = channels
                .stored(&other)
                .await?
                .is_none_or(|channel| sees_channel(&channel, channel_hidden) && reader_since(&channel, &channels.caller.id).is_some());
            if !visible {
                continue;
            }
        }
        kept.push(wait);
    }
    Ok(kept)
}
