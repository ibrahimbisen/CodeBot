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
    chats: Option<&Arc<dyn super::agents::TeamAgentApi>>,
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
        // The id may also be a chat of people that the member is in: they mute that chat the way they mute an agent.
        if !view.listed.contains(&agent_id) && !is_own_group_chat(request, chats, &agent_id).await {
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

/// The id is a chat of people (with `people`) that the caller is one of the people of.
async fn is_own_group_chat(request: &RouteRequest<'_>, chats: Option<&Arc<dyn super::agents::TeamAgentApi>>, id: &str) -> bool {
    let Some(chats) = chats else { return false };
    let caller = super::agents::Caller::of(request.member);
    let Ok(channel) = chats.channels("get", json!(id), &caller).await else { return false };
    !super::channel_people::person_ids(&channel).is_empty() && super::channel_people::reader_since(&channel, &caller.id).is_some()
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
    // The owner's window on the Mac keeps the archive under `owner`; the owner's phone and other computers use the same key.
    let is_owner = request.member.role == codebot_team::auth::TeamRole::Owner;
    let own_id = request.member.id.as_str();
    let store_key = if is_owner { OWNER_PLACEMENTS_KEY } else { own_id };
    if is_owner {
        move_owner_archive(prefs, own_id, store_key).await.map_err(failure_to_http)?;
    }
    let answer = if path == ARCHIVE_READ {
        if !body.is_empty() {
            return Err(HttpError::new(400, "Invalid sidebar archive request."));
        }
        prefs.archive(store_key).await
    } else {
        prefs.set_archive(store_key, Value::Object(body)).await
    };
    let saved = answer.map_err(failure_to_http)?;
    // Each device of the member keeps the same list, so every device hears it (sockets use the member id, not the store key).
    if path == ARCHIVE_SET
        && let Some(events) = events
    {
        let mut event = json!({ "type": "sidebar-archive-changed" });
        merge(&mut event, &saved);
        events(EventTarget::Member { member_id: own_id, capability: ARCHIVE_CAPABILITY }, &event);
    }
    Ok(Some(RouteAnswer::Json(200, saved)))
}

fn failure_to_http(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        other => http(other),
    }
}

/// One time move: an older version saved the owner's archive under the owner's member id. Add those ids to the
/// `owner` list, then empty the old one.
async fn move_owner_archive(prefs: &Arc<dyn TeamMemberPrefs>, old_key: &str, store_key: &str) -> Result<(), ServiceFailure> {
    if old_key == store_key {
        return Ok(());
    }
    let old = prefs.archive(old_key).await?;
    let mut add = Vec::new();
    let mut remove = Vec::new();
    for (list, kind) in [("agents", "agent"), ("channels", "channel")] {
        for id in old.get(list).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            add.push(json!({ "kind": kind, "id": id, "archived": true }));
            remove.push(json!({ "kind": kind, "id": id, "archived": false }));
        }
    }
    if add.is_empty() {
        return Ok(());
    }
    prefs.set_archive(store_key, json!({ "changes": add })).await?;
    prefs.set_archive(old_key, json!({ "changes": remove })).await?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::BoxFuture;
    use std::collections::{BTreeSet, HashMap, HashSet};
    use std::sync::Mutex;

    /// Only the archive is real: a list of agent ids per key.
    #[derive(Default)]
    struct Archive(Mutex<HashMap<String, BTreeSet<String>>>);

    impl TeamMemberPrefs for Archive {
        fn levels(&self, _: &str, _: &HashSet<String>) -> Value {
            unimplemented!()
        }
        fn set_level<'a>(&'a self, _: &'a str, _: &'a str, _: Option<&'a str>) -> BoxFuture<'a, Result<(), ServiceFailure>> {
            unimplemented!()
        }
        fn set_server_level<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> BoxFuture<'a, Result<(), ServiceFailure>> {
            unimplemented!()
        }
        fn pins<'a>(&'a self, _: &'a str, _: &'a HashSet<String>) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            unimplemented!()
        }
        fn set_pins<'a>(&'a self, _: &'a str, _: Value, _: &'a HashSet<String>, _: bool) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            unimplemented!()
        }
        fn placements<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            unimplemented!()
        }
        fn set_placements<'a>(&'a self, _: &'a str, _: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            unimplemented!()
        }
        fn archive<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            Box::pin(async move {
                let ids = self.0.lock().unwrap().get(key).cloned().unwrap_or_default();
                Ok(json!({ "agents": ids, "channels": [], "updatedAt": null }))
            })
        }
        fn set_archive<'a>(&'a self, key: &'a str, body: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            Box::pin(async move {
                let mut all = self.0.lock().unwrap();
                let ids = all.entry(key.to_string()).or_default();
                for change in body["changes"].as_array().unwrap() {
                    let id = change["id"].as_str().unwrap().to_string();
                    if change["archived"] == true {
                        ids.insert(id);
                    } else {
                        ids.remove(&id);
                    }
                }
                Ok(json!({ "agents": ids, "channels": [], "updatedAt": null }))
            })
        }
    }

    #[tokio::test]
    async fn archive_saved_under_the_owner_member_id_moves_to_the_owner_key() {
        let fake = Arc::new(Archive::default());
        let owner_uuid = "6f1c0c1e-0000-4000-8000-000000000001";
        fake.0.lock().unwrap().insert(owner_uuid.into(), ["phone-a".to_string(), "both".to_string()].into());
        fake.0.lock().unwrap().insert("owner".into(), ["mac-a".to_string(), "both".to_string()].into());
        let prefs: Arc<dyn TeamMemberPrefs> = fake.clone();
        move_owner_archive(&prefs, owner_uuid, OWNER_PLACEMENTS_KEY).await.unwrap();
        let all = fake.0.lock().unwrap();
        assert_eq!(all["owner"], BTreeSet::from(["both".to_string(), "mac-a".to_string(), "phone-a".to_string()]));
        assert!(all[owner_uuid].is_empty());
        drop(all);
        // A second run changes nothing, and the owner key is its own key.
        move_owner_archive(&prefs, owner_uuid, OWNER_PLACEMENTS_KEY).await.unwrap();
        move_owner_archive(&prefs, "owner", OWNER_PLACEMENTS_KEY).await.unwrap();
        assert_eq!(fake.0.lock().unwrap()["owner"].len(), 3);
    }
}
