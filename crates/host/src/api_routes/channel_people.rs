//! Group chats on the Team API (plan 020, `group-chat-v1`): the people of a channel, who may read it, typing, and the
//! list of people that a chat can take.
//!
//! A channel with `people` is a chat of people: only they read it. The server owner and the admins do not, unless they
//! are in the list ([`reader_since`]). A person reads from `since` (the first sequence they may read); the host cuts
//! the page, the unread count, the tasks and the attachments there. Every route that reads a channel asks
//! [`reader_since`] with the member of the request, so an older app that does not know `people` gets nothing that the
//! person may not read.
use std::sync::Arc;

use codebot_team::error::HttpError;
use codebot_team::host::string_field;
use codebot_team::store::MemberSummary;
use serde_json::{Map, Value, json};

use super::agent_view::AgentView;
use super::agents::{Caller, TeamAgentApi};
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::text;

/// `GROUP_CHAT_CAPABILITY`.
pub const CAPABILITY: &str = "group-chat-v1";
/// The capabilities these routes serve.
pub const CAPABILITIES: &[&str] = &[CAPABILITY];
pub const VISITING_CAPABILITY: &str = "visiting-agents-v1";
pub const INVITES_CAPABILITY: &str = "chat-email-invites-v1";
pub const INVITATIONS_CAPABILITY: &str = "chat-invitations-v1";
pub const GUESTS_CAPABILITY: &str = "chat-guests-v1";
/// `GROUP_CHAT_ROUTES`.
const SET_PEOPLE: &str = "/v1/channels/people/set";
const TYPING: &str = "/v1/channels/typing";
const PEOPLE: &str = "/v1/team/people";
const INVITES: &str = "/v1/channels/people/invites";
const GUESTS: &str = "/v1/channels/guests";
const INVITATIONS: &str = "/v1/channels/invitations";
pub const VISITING: &str = "/v1/channels/visiting";
const SERVER_GUESTS: &str = "/v1/team/guests";
/// `GROUP_CHAT_PEOPLE_LIST_LIMIT`.
const PEOPLE_LIST_LIMIT: usize = 1_000;
/// `CHANNEL_PEOPLE_LIMIT`.
const PEOPLE_LIMIT: usize = 200;

fn stored_people(channel: &Value) -> &[Value] {
    channel.get("people").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// The member ids of the people of a channel (empty for a channel as before).
pub fn person_ids(channel: &Value) -> Vec<String> {
    stored_people(channel).iter().filter_map(|person| person.get("memberId").and_then(Value::as_str).map(str::to_string)).collect()
}

/// The first sequence that `member_id` may read in the channel (0: all), or `None` when the chat is not theirs.
pub fn reader_since(channel: &Value, member_id: &str) -> Option<i64> {
    let people = stored_people(channel);
    if people.is_empty() {
        return Some(0);
    }
    let person = people.iter().find(|person| person.get("memberId").and_then(Value::as_str) == Some(member_id))?;
    Some(person.get("since").and_then(Value::as_i64).unwrap_or(0).max(0))
}

fn not_found() -> HttpError {
    HttpError::new(404, text("error.backend.channelNotFound"))
}

fn refuse(key: &str) -> HttpError {
    HttpError::new(400, text(key))
}

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

/// The members that a chat can take: enabled members, by id.
fn people_of(members: &[MemberSummary]) -> Vec<Value> {
    members
        .iter()
        .filter(|member| !member.disabled)
        .take(PEOPLE_LIST_LIMIT)
        .map(|member| {
            let name = member.name.clone().filter(|name| !name.trim().is_empty()).unwrap_or_else(|| member.username.clone());
            let mut person = Map::new();
            person.insert("memberId".into(), json!(member.id));
            person.insert("name".into(), json!(super::js_slice(&name, 120)));
            if let Some(url) = member.avatar_url.as_deref().filter(|url| !url.is_empty() && url.encode_utf16().count() <= 2_048) {
                person.insert("avatarUrl".into(), json!(url));
            }
            Value::Object(person)
        })
        .collect()
}

/// Each new person of a list is an enabled member of this server.
pub async fn require_known_people(
    request: &RouteRequest<'_>,
    agents: &Arc<dyn TeamAgentApi>,
    channel_id: &str,
    people: &Value,
) -> Result<(), HttpError> {
    let members = request.members();
    let guests = agents.channels("guest-ids", json!(channel_id), &Caller::of(request.member)).await.unwrap_or(Value::Null);
    let guest = |id: &str| guests.as_array().is_some_and(|ids| ids.iter().any(|guest| guest.as_str() == Some(id)));
    // A person who is already in the chat stays valid: one who left the server must not stop every other change.
    let stored = agents.channels("get", json!(channel_id), &Caller::of(request.member)).await.unwrap_or(Value::Null);
    let stored = person_ids(&stored);
    let known = |id: &str| guest(id) || stored.iter().any(|person| person == id) || members.iter().any(|member| member.id == id && !member.disabled);
    let all = people.as_array().into_iter().flatten().all(|person| person.get("memberId").and_then(Value::as_str).is_some_and(known));
    if all { Ok(()) } else { Err(refuse("error.chat.unknownPerson")) }
}

/// The people of a request body: at most 200, each `{ memberId, since? }`, no duplicate.
fn people_field(body: &Map<String, Value>) -> Result<Value, HttpError> {
    let invalid = || HttpError::new(400, "Provide a valid chat and people list.");
    let items = body.get("people").and_then(Value::as_array).ok_or_else(invalid)?;
    if items.len() > PEOPLE_LIMIT {
        return Err(HttpError::new(
            400,
            crate::texts::text_with("error.chat.peopleLimit", &[("limit", crate::texts::Param::Number(PEOPLE_LIMIT as f64))]),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for person in items {
        let object = person.as_object().ok_or_else(invalid)?;
        let id = object.get("memberId").and_then(Value::as_str).filter(|id| !id.is_empty() && id.encode_utf16().count() <= 128).ok_or_else(invalid)?;
        let since_ok = match object.get("since") {
            None => true,
            Some(Value::String(text)) => text == "start",
            Some(Value::Number(number)) => number.as_i64().is_some_and(|number| number >= 0) && number.as_f64().is_some_and(|number| number.fract() == 0.0),
            Some(_) => false,
        };
        if !since_ok || object.keys().any(|key| key != "memberId" && key != "since") || !seen.insert(id.to_string()) {
            return Err(invalid());
        }
    }
    Ok(Value::Array(items.clone()))
}

/// A chat of agents only (no people) becomes a chat of people only by the owner or an admin: the people then read it
/// and the other members of the server lose it.
pub fn require_manager_for_conversion(admin: bool, stored: &Value) -> Result<(), HttpError> {
    if admin || !person_ids(stored).is_empty() {
        return Ok(());
    }
    Err(HttpError::new(403, text("error.chat.peopleManage")))
}

/// The group chat routes; `None` when no route matches.
pub async fn route_channel_people(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || ![SET_PEOPLE, TYPING, PEOPLE, INVITES, GUESTS, INVITATIONS, SERVER_GUESTS, VISITING].contains(&request.path) {
        return Ok(None);
    }
    let Some(agents) = agents.filter(|_| request.has(CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.chat.serverTooOld")));
    };
    let body = request.body()?;
    if request.path == PEOPLE {
        return Ok(Some(RouteAnswer::Json(200, json!({ "people": people_of(&request.members()) }))));
    }
    if (request.path == GUESTS || request.path == SERVER_GUESTS) && !request.has(GUESTS_CAPABILITY) {
        return Err(HttpError::new(400, text("error.chat.serverTooOld")));
    }
    if request.path == INVITATIONS && !request.has(INVITATIONS_CAPABILITY) {
        return Err(HttpError::new(400, text("error.chat.serverTooOld")));
    }
    if request.path == VISITING && !request.has(VISITING_CAPABILITY) {
        return Err(HttpError::new(400, text("error.chat.serverTooOld")));
    }
    if request.path == SERVER_GUESTS {
        if !codebot_team::auth::can_administer_server(Some(request.member.role)) {
            return Err(HttpError::new(403, text("error.chat.inviteManage")));
        }
        let answer = agents.channels("server-guests", Value::Null, &Caller::of(request.member)).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Json(200, answer)));
    }
    let channel_id = string_field(&body, "channelId", false, 128)?;
    let caller = Caller::of(request.member);
    let admin = codebot_team::auth::can_administer_server(Some(request.member.role));
    let empty = std::collections::HashSet::new();
    let hidden = if admin { &empty } else { &view.hidden };
    let managed = matches!(body.get("action").and_then(Value::as_str), Some("remove" | "make-member"));
    if request.path == GUESTS && admin && managed {
        let answer = agents.channels("guests", Value::Object(body), &caller).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Json(200, answer)));
    }
    let stored = agents.channels("get", json!(channel_id), &caller).await.map_err(http)?;
    if stored.is_null() || reader_since(&stored, &caller.id).is_none() || (!hidden.is_empty() && !super::channels::sees_channel_by(&stored, &|id| hidden.contains(id))) {
        return Err(not_found());
    }
    if request.path == TYPING {
        let typing = body.get("typing").and_then(Value::as_bool).ok_or_else(|| HttpError::new(400, "Provide a valid chat and typing state."))?;
        agents.channels("typing", json!({ "channelId": channel_id, "typing": typing }), &caller).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Json(200, json!({}))));
    }
    if request.path == VISITING {
        let answer = agents.channels("visiting", Value::Object(body), &caller).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Json(200, answer)));
    }
    if request.path == GUESTS || request.path == INVITATIONS {
        if !admin && body.get("action").and_then(Value::as_str) != Some("list") {
            return Err(HttpError::new(403, text("error.chat.inviteManage")));
        }
        let method = if request.path == GUESTS { "guests" } else { "invitations" };
        let answer = agents.channels(method, Value::Object(body), &caller).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Json(200, answer)));
    }
    if request.path == INVITES {
        if !admin {
            return Err(HttpError::new(403, text("error.chat.inviteManage")));
        }
        let answer = agents.channels("invites", Value::Object(body), &caller).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Json(200, answer)));
    }
    let revision = body.get("revision").and_then(Value::as_i64).filter(|revision| *revision >= 0).ok_or_else(|| HttpError::new(400, "Provide a valid chat and people list."))?;
    let people = people_field(&body)?;
    let talk = match body.get("talk") {
        None => None,
        Some(Value::String(talk)) if talk == "agents" || talk == "people" => Some(json!(talk)),
        Some(_) => return Err(HttpError::new(400, "Provide a valid chat and people list.")),
    };
    require_known_people(request, agents, &channel_id, &people).await?;
    require_manager_for_conversion(admin, &stored)?;
    if stored.get("revision").and_then(Value::as_i64).unwrap_or(0) != revision {
        return Err(HttpError::new(409, text("error.chat.peopleStale")));
    }
    let input = json!({ "channelId": channel_id, "revision": revision, "people": people, "talk": talk });
    let changed = agents.channels("set-people", input, &caller).await.map_err(|failure| match failure {
        ServiceFailure::Failed(message) if message == text("error.chat.peopleStale") => HttpError::new(409, message),
        other => http(other),
    })?;
    Ok(Some(RouteAnswer::Json(200, changed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_admin_turns_a_chat_of_agents_into_a_chat_of_people() {
        let agents = json!({ "id": "c", "members": [{ "agentId": "max" }] });
        let people = json!({ "id": "c", "people": [{ "memberId": "a", "since": "start" }] });
        assert_eq!(require_manager_for_conversion(false, &agents).unwrap_err().status, 403);
        assert!(require_manager_for_conversion(true, &agents).is_ok());
        assert!(require_manager_for_conversion(false, &people).is_ok(), "a chat that already has people follows its own rule");
    }

    #[test]
    fn a_chat_of_people_is_read_only_by_its_people_and_from_since() {
        let plain = json!({ "id": "c", "members": [] });
        assert_eq!(reader_since(&plain, "anyone"), Some(0));
        let chat = json!({ "people": [{ "memberId": "a", "since": "start" }, { "memberId": "b", "since": 7 }] });
        assert_eq!(reader_since(&chat, "a"), Some(0));
        assert_eq!(reader_since(&chat, "b"), Some(7));
        assert_eq!(reader_since(&chat, "owner"), None);
        assert_eq!(person_ids(&chat), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn a_person_keeps_their_chat_when_its_agent_is_hidden_from_them() {
        let hidden = |id: &str| id == "max";
        let chat = json!({ "members": [{ "agentId": "max" }], "people": [{ "memberId": "a", "since": "start" }] });
        assert!(super::super::channels::sees_channel_by(&chat, &hidden));
        assert!(!super::super::channels::sees_channel_by(&json!({ "members": [{ "agentId": "max" }] }), &hidden));
    }
}
