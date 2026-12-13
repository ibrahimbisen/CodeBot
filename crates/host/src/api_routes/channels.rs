//! The channel routes of `route-channels.ts`: the list, the page, the commands (as the member), delete, the channel
//! picture (`channel-picture-v1`), and the channel memories and routines. A member sees a channel when one of its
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
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::text;

/// The capabilities these routes serve.
pub const CAPABILITIES: &[&str] = &["channel-chats-v1", "channel-delete-v1", "channel-picture-v1", "channel-task-cancel-v1"];

const CHATS_CAPABILITY: &str = "channel-chats-v1";
const DELETE_CAPABILITY: &str = "channel-delete-v1";
const PICTURE_CAPABILITY: &str = "channel-picture-v1";
const TASK_CANCEL_CAPABILITY: &str = "channel-task-cancel-v1";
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

/// `seesChannel(members, hiddenAgentIds)`.
fn sees_channel(channel: &Value, hidden: &HashSet<String>) -> bool {
    let ids = members(channel);
    ids.is_empty() || ids.iter().any(|id| !hidden.contains(id))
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

    /// `requireVisibleChannel(channels, channelId, hiddenAgentIds)`.
    async fn require_visible(&self, channel_id: &str, hidden: &HashSet<String>) -> Result<Option<Value>, HttpError> {
        let stored = self.stored(channel_id).await?;
        if let Some(channel) = &stored
            && !hidden.is_empty()
            && !sees_channel(channel, hidden)
        {
            return Err(HttpError::new(404, text("error.backend.channelNotFound")));
        }
        Ok(stored)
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
    let Some(agents) = agents else { return Ok(()) };
    if can_administer_server(Some(request.member.role)) || view.hidden.is_empty() {
        return Ok(());
    }
    let channels = Channels { agents, caller: Caller::of(request.member) };
    channels.require_visible(channel_id, &view.hidden).await.map(|_| ())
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
        return route_image(request, &channels, channel_hidden).await.map(Some);
    }
    if list {
        let listed = channels.op("list", Value::Null).await?;
        let shown: Vec<Value> =
            listed.as_array().into_iter().flatten().filter(|channel| sees_channel(channel, channel_hidden)).cloned().collect();
        return Ok(Some(RouteAnswer::Json(200, Value::Array(shown))));
    }
    if read {
        let body = request.body()?;
        let channel_id = string_field(&body, "channelId", false, 128)?;
        channels.require_visible(&channel_id, channel_hidden).await?;
        let mut page = channels.op("read", Value::Object(body)).await?;
        if let Some(messages) = page.get_mut("messages").and_then(Value::as_array_mut) {
            messages.retain(|item| !hidden_author(item, &view.hidden));
        }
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
        agents.call("agent:channels:delete", json!(channel_id)).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Empty(204)));
    }
    if settings {
        let body = request.body()?;
        let channel_id = string_field(&body, "channelId", false, 128)?;
        channels.require_visible(&channel_id, channel_hidden).await?;
        return route_settings(agents, path, body, &channel_id).await.map(Some);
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
    if kind == "cancel" && !request.has(TASK_CANCEL_CAPABILITY) {
        return Err(HttpError::new(400, text("error.team.channelTaskCancelUnsupported")));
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
        }
        if let Some(stored) = &stored {
            keep_hidden_members(&mut body, stored, &view.hidden);
        }
    }
    let changed = channels.op("command", Value::Object(body)).await?;
    Ok(Some(RouteAnswer::Json(200, changed)))
}

/// `keepHiddenMembers(input, channels, hiddenAgentIds)`: a save keeps the members and the lead that the member cannot
/// see.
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
}

/// `routeChannelSettings`: the channel memories and routines.
async fn route_settings(
    agents: &Arc<dyn TeamAgentApi>,
    path: &str,
    body: Map<String, Value>,
    channel_id: &str,
) -> Result<RouteAnswer, HttpError> {
    let channel = settings_channel(path).unwrap_or_default();
    let call = |payload: Value| async move { agents.call(channel, payload).await.map_err(http) };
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
            RouteAnswer::Json(201, call(Value::Object(body)).await?)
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
            RouteAnswer::Json(200, call(Value::Object(body)).await?)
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
    hidden: &HashSet<String>,
) -> Result<RouteAnswer, HttpError> {
    let id = request.query.iter().find(|(key, _)| key == "channelId").map(|(_, value)| value.clone()).unwrap_or_default();
    if id.is_empty() || id.encode_utf16().count() > 128 {
        return Err(HttpError::new(400, "channelId is required."));
    }
    let Some(_) = channels.require_visible(&id, hidden).await? else {
        return Err(HttpError::new(404, text("error.backend.channelNotFound")));
    };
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
            Ok(RouteAnswer::Json(200, changed.await.map_err(http)?))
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
            Ok(RouteAnswer::Json(200, changed))
        }
    }
}
