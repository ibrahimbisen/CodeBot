//! The per member settings of `route-agent-notification-levels.ts`, `route-sidebar-pins.ts` and
//! `route-sidebar-folders.ts`: each member keeps their own notification levels and pinned chats on the host (by
//! `member.id`); the sidebar folders are the host's one layout. A member does not see, and cannot change, the settings
//! of the agents hidden from them.
use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::agent_view::AgentView;
use super::agents::TeamAgentApi;
use super::app_calls::{EventTarget, TeamEvents, TeamMemberPrefs};
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::text;

/// `AGENT_NOTIFICATION_LEVELS_CAPABILITY`.
pub const LEVELS_CAPABILITY: &str = "agent-notification-levels-v1";
/// `SIDEBAR_PINS_CAPABILITY`.
pub const PINS_CAPABILITY: &str = "sidebar-pins-v1";
/// The places of projects and folders in the sidebar, per member.
pub const PLACEMENTS_CAPABILITY: &str = "sidebar-placements-v1";
/// The archived agents and channels, per member.
pub const ARCHIVE_CAPABILITY: &str = "sidebar-archive-v1";
/// `SIDEBAR_FOLDERS_CAPABILITY`.
pub const FOLDERS_CAPABILITY: &str = "sidebar-folders-v1";

/// The key of the owner in the places file (`OWNER_KEY` of the agent host).
const OWNER_PLACEMENTS_KEY: &str = "owner";
const LEVELS_READ: &str = "/v1/agent-notification-levels";
const LEVELS_SET: &str = "/v1/agent-notification-levels/set";
const LEVELS_SERVER: &str = "/v1/agent-notification-levels/server";
const PINS_READ: &str = "/v1/sidebar-pins";
const PINS_SET: &str = "/v1/sidebar-pins/set";
const PINS_SEED: &str = "/v1/sidebar-pins/seed";
const PLACEMENTS_READ: &str = "/v1/sidebar-placements";
const PLACEMENTS_SET: &str = "/v1/sidebar-placements/set";
const ARCHIVE_READ: &str = "/v1/sidebar-archive";
const ARCHIVE_SET: &str = "/v1/sidebar-archive/set";
const FOLDERS_READ: &str = "/v1/sidebar-folders";
const FOLDERS_ACTIONS: &str = "/v1/sidebar-folders/actions";
/// `SERVER_NOTIFICATION_LEVELS`.
const LEVELS: [&str; 3] = ["all", "needs-me", "nothing"];
const IDENTIFIER_LIMIT: usize = 128;

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

/// `level` of a request: `null` or one of [`LEVELS`].
fn level_of(body: &Map<String, Value>, refusal: &str) -> Result<Option<String>, HttpError> {
    match body.get("level") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(level)) if LEVELS.contains(&level.as_str()) => Ok(Some(level.clone())),
        _ => Err(HttpError::new(400, refusal.to_string())),
    }
}

/// `routeAgentNotificationLevels`.
pub async fn route_notification_levels(
    request: &RouteRequest<'_>,
    prefs: Option<&Arc<dyn TeamMemberPrefs>>,
    view: &AgentView,
    events: Option<&TeamEvents>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" || ![LEVELS_READ, LEVELS_SET, LEVELS_SERVER].contains(&path) {
        return Ok(None);
    }
    let Some(prefs) = prefs.filter(|_| request.has(LEVELS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.agentNotificationLevelsUnsupported")));
    };
    let body = request.body()?;
    let member_id = request.member.id.as_str();
    if path == LEVELS_SERVER {
        const REFUSAL: &str = "Invalid server notification level request.";
        if body.keys().any(|key| key != "level") {
            return Err(HttpError::new(400, REFUSAL));
        }
        let level = level_of(&body, REFUSAL)?;
        prefs.set_server_level(member_id, level.as_deref()).await.map_err(http)?;
    } else if path == LEVELS_SET {
        const REFUSAL: &str = "Invalid agent notification level request.";
        if let Some(agent_id) = body.get("agentId").and_then(Value::as_str)
            && view.hidden.contains(agent_id)
        {
            return Err(HttpError::new(404, text("error.team.agentNotFound")));
        }
        if body.keys().any(|key| key != "agentId" && key != "level") {
            return Err(HttpError::new(400, REFUSAL));
        }
        let agent_id = body
            .get("agentId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.encode_utf16().count() <= IDENTIFIER_LIMIT)
            .ok_or_else(|| HttpError::new(400, REFUSAL))?
            .to_string();
        let level = level_of(&body, REFUSAL)?;
        if !view.listed.contains(&agent_id) {
            return Err(HttpError::new(404, text("error.team.agentNotFound")));
        }
        prefs.set_level(member_id, &agent_id, level.as_deref()).await.map_err(http)?;
    }
    let snapshot = prefs.levels(member_id, &view.hidden);
    if path != LEVELS_READ
        && let Some(events) = events
    {
        let mut event = json!({ "type": "agent-notification-levels-changed" });
        merge(&mut event, &snapshot);
        events(EventTarget::Member { member_id, capability: LEVELS_CAPABILITY }, &event);
    }
    Ok(Some(RouteAnswer::Json(200, snapshot)))
}

/// `{ type, ...snapshot }`.
fn merge(event: &mut Value, snapshot: &Value) {
    if let (Some(event), Some(snapshot)) = (event.as_object_mut(), snapshot.as_object()) {
        for (key, value) in snapshot {
            event.insert(key.clone(), value.clone());
        }
    }
}

/// `routeSidebarPins`.
pub async fn route_sidebar_pins(
    request: &RouteRequest<'_>,
    prefs: Option<&Arc<dyn TeamMemberPrefs>>,
    view: &AgentView,
    events: Option<&TeamEvents>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" || ![PINS_READ, PINS_SET, PINS_SEED].contains(&path) {
        return Ok(None);
    }
    let Some(prefs) = prefs.filter(|_| request.has(PINS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.sidebarPinsUnsupported")));
    };
    let body = request.body()?;
    let member_id = request.member.id.as_str();
    if path == PINS_READ {
        return Ok(Some(RouteAnswer::Json(200, prefs.pins(member_id, &view.hidden).await.map_err(http)?)));
    }
    let saved = prefs
        .set_pins(member_id, Value::Object(body), &view.hidden, path == PINS_SEED)
        .await
        .map_err(|failure| match failure {
            ServiceFailure::Input(message) => HttpError::new(400, message),
            other => http(other),
        })?;
    if let Some(events) = events {
        let mut event = json!({ "type": "sidebar-pins-changed" });
        merge(&mut event, &saved);
        events(EventTarget::Member { member_id, capability: PINS_CAPABILITY }, &event);
    }
    Ok(Some(RouteAnswer::Json(200, saved)))
}

/// The places of projects and folders that each member keeps (`sidebar-placements-v1`).
pub async fn route_sidebar_placements(
    request: &RouteRequest<'_>,
    prefs: Option<&Arc<dyn TeamMemberPrefs>>,
    events: Option<&TeamEvents>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" || ![PLACEMENTS_READ, PLACEMENTS_SET].contains(&path) {
        return Ok(None);
    }
    let Some(prefs) = prefs.filter(|_| request.has(PLACEMENTS_CAPABILITY)) else {
        return Err(HttpError::new(
            400,
            "This server cannot keep where you put projects and folders. Update CodeBot on the computer that runs it.",
        ));
    };
    let body = request.body()?;
    // The owner's window on the Mac keeps the places under `owner`; the owner's phone and other computers use the same key.
    let is_owner = request.member.role == codebot_team::auth::TeamRole::Owner;
    let member_id = if is_owner { OWNER_PLACEMENTS_KEY } else { request.member.id.as_str() };
    let answer = if path == PLACEMENTS_READ {
        if !body.is_empty() {
            return Err(HttpError::new(400, "Invalid sidebar places request."));
        }
        let mut found = prefs.placements(member_id).await;
        // One time move: places that an older version saved under the owner's member id.
        if is_owner
            && let Ok(current) = &found
            && current.get("updatedAt").is_none_or(Value::is_null)
            && let Ok(old) = prefs.placements(request.member.id.as_str()).await
            && let Some(places) = old.get("placements").filter(|places| places.as_object().is_some_and(|map| !map.is_empty()))
        {
            found = prefs.set_placements(member_id, json!({ "placements": places })).await;
        }
        found
    } else {
        prefs.set_placements(member_id, Value::Object(body)).await
    };
    let saved = answer.map_err(|failure| match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        other => http(other),
    })?;
    // The owner's other devices keep the same places (one `owner` key), so every device of the member must hear it.
    if path == PLACEMENTS_SET
        && let Some(events) = events
    {
        let mut event = json!({ "type": "sidebar-placements-changed" });
        merge(&mut event, &saved);
        events(EventTarget::Member { member_id: request.member.id.as_str(), capability: PLACEMENTS_CAPABILITY }, &event);
    }
    Ok(Some(RouteAnswer::Json(200, saved)))
}

/// The archived agents and channels that each member keeps (`sidebar-archive-v1`).
pub async fn route_sidebar_archive(
    request: &RouteRequest<'_>,
    prefs: Option<&Arc<dyn TeamMemberPrefs>>,
    events: Option<&TeamEvents>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" || ![ARCHIVE_READ, ARCHIVE_SET].contains(&path) {
        return Ok(None);
    }
    let Some(prefs) = prefs.filter(|_| request.has(ARCHIVE_CAPABILITY)) else {
        return Err(HttpError::new(
            400,
            "This server cannot keep your archived agents and channels. Update CodeBot on the computer that runs it.",
        ));
    };
    let body = request.body()?;
    let member_id = request.member.id.as_str();
    let answer = if path == ARCHIVE_READ {
        if !body.is_empty() {
            return Err(HttpError::new(400, "Invalid sidebar archive request."));
        }
        prefs.archive(member_id).await
    } else {
        prefs.set_archive(member_id, Value::Object(body)).await
    };
    let saved = answer.map_err(|failure| match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        other => http(other),
    })?;
    // Each device of the member keeps the same list, so every device hears it.
    if path == ARCHIVE_SET
        && let Some(events) = events
    {
        let mut event = json!({ "type": "sidebar-archive-changed" });
        merge(&mut event, &saved);
        events(EventTarget::Member { member_id, capability: ARCHIVE_CAPABILITY }, &event);
    }
    Ok(Some(RouteAnswer::Json(200, saved)))
}

/// `routeSidebarFolders`: the host's sidebar layout (`agent:get-sidebar-layout`, `agent:mutate-sidebar-layout`).
pub async fn route_sidebar_folders(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" || ![FOLDERS_READ, FOLDERS_ACTIONS].contains(&path) {
        return Ok(None);
    }
    let Some(agents) = agents.filter(|_| request.has(FOLDERS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.sidebarFoldersUnsupported")));
    };
    let body = request.body()?;
    if path == FOLDERS_READ {
        let layout = agents.call("agent:get-sidebar-layout", Value::Null).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Json(200, layout)));
    }
    for field in ["agentId", "beforeAgentId"] {
        if let Some(agent_id) = body.get(field).and_then(Value::as_str)
            && view.hidden.contains(agent_id)
        {
            return Err(HttpError::new(404, text("error.team.agentNotFound")));
        }
    }
    let layout = agents.call("agent:mutate-sidebar-layout", Value::Object(body)).await.map_err(|failure| match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        other => http(other),
    })?;
    Ok(Some(RouteAnswer::Json(200, layout)))
}
