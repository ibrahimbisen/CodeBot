use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use codebot_team::auth::TeamRole;
use codebot_team::error::HttpError;
use codebot_team::host::{path_identifier, string_field};
use codebot_team::server::HttpResponse;
use codebot_team::store::MemberSummary;
use serde_json::{Map, Value, json};

use crate::api_routes::agents::{Caller, TeamAgentApi};
use crate::api_routes::channel_people::{VISITING, VISITING_CAPABILITY, person_ids};
use crate::api_routes::{RouteAnswer, RouteRequest, ServiceFailure, channels, js_slice};
use crate::error::HostError;
use crate::ports::{BoxFuture, HostResult};
use crate::texts::text;

pub const VIEW_CAPABILITY: &str = "chat-guest-view-v1";
const CHATS: &str = "channel-chats-v1";
const GROUP_CHAT: &str = "group-chat-v1";
const LEVELS: &str = "agent-notification-levels-v1";
const MESSAGE_DELETE: &str = "message-delete-v1";

pub const CAPABILITIES: &[&str] = &[
    CHATS,
    "channel-picture-v1",
    GROUP_CHAT,
    "member-leave-v1",
    LEVELS,
    "attachment-preview-v1",
    "any-file-attachments",
    "media-attachments",
    "mp4-attachments",
    "svg-attachments",
    "zip-attachments",
    "eml-attachments",
    VIEW_CAPABILITY,
    VISITING_CAPABILITY,
    MESSAGE_DELETE,
    crate::api_routes::push::PUSH_NOTIFICATIONS_CAPABILITY,
    crate::api_routes::push::ANDROID_PUSH_NOTIFICATIONS_CAPABILITY,
    crate::api_routes::push::COMPUTER_ACTIVITY_CAPABILITY,
];

const EVENT_CAPABILITIES: &[&str] = &[CHATS, GROUP_CHAT, LEVELS, VIEW_CAPABILITY];

const FRONT_ROUTES: &[(&str, &str)] = &[
    ("GET", "/v1/compatibility"),
    ("GET", "/v1/identity"),
    ("GET", "/v1/me"),
    ("POST", "/v1/auth/logout"),
];

/// What the phone and the computer of a guest send for notifications. `api_server` gives these to the push service.
const NOTIFICATION_ROUTES: &[(&str, &str)] = &[
    ("POST", "/v1/push-notifications/registration"),
    ("POST", "/v1/push-notifications/registration/remove"),
    ("POST", "/v1/push-notifications/android-registration"),
    ("POST", "/v1/push-notifications/android-registration/remove"),
    ("POST", "/v1/client/activity"),
];

const DRAFT_LIMIT: usize = 40;
const NAME_LIMIT: usize = 120;
const LEVEL_NAMES: [&str; 3] = ["all", "needs-me", "nothing"];

#[derive(Debug, Clone, PartialEq)]
pub struct ChatPerson {
    pub id: String,
    pub name: String,
    pub avatar_url: Option<String>,
}

pub trait GuestChatPort: Send + Sync {
    fn may_ask_agents(&self) -> bool;
    fn host_name(&self) -> String;
    fn people(&self, ids: &[String]) -> Vec<ChatPerson>;
    fn level(&self, member_id: &str) -> Option<String>;
    fn set_level(&self, member_id: &str, level: Option<&str>) -> HostResult<()>;
    fn leave(&self, member_id: String) -> BoxFuture<'_, HostResult<()>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuestRoute {
    Presence,
    Leave,
    Visiting,
    Agents,
    DirectThreads,
    Channels,
    Read,
    Command,
    DeleteMessage,
    Typing,
    People,
    Image,
    Upload,
    Attachment,
    Preview,
    View,
    Levels,
    SetLevel,
    AgentPicture,
}

fn guest_route(method: &str, path: &str) -> Option<GuestRoute> {
    Some(match (method, path) {
        ("GET", "/v1/team/presence") => GuestRoute::Presence,
        ("POST", "/v1/team/leave") => GuestRoute::Leave,
        ("GET", "/v1/agents") => GuestRoute::Agents,
        ("GET", "/v1/direct/threads") => GuestRoute::DirectThreads,
        ("GET", "/v1/channels") => GuestRoute::Channels,
        ("POST", "/v1/channels/read") => GuestRoute::Read,
        ("POST", "/v1/channels/commands") => GuestRoute::Command,
        ("POST", "/v1/channels/messages/delete") => GuestRoute::DeleteMessage,
        ("POST", "/v1/channels/typing") => GuestRoute::Typing,
        ("POST", "/v1/team/people") => GuestRoute::People,
        ("GET", "/v1/channels/image") => GuestRoute::Image,
        ("POST", "/v1/attachments") => GuestRoute::Upload,
        ("POST", VISITING) => GuestRoute::Visiting,
        ("POST", "/v1/channels/guest-view") => GuestRoute::View,
        ("POST", "/v1/agent-notification-levels") => GuestRoute::Levels,
        ("POST", "/v1/agent-notification-levels/set") => GuestRoute::SetLevel,
        ("GET", path) if agent_of_picture(path).is_some() => GuestRoute::AgentPicture,
        _ => {
            let rest = path.strip_prefix("/v1/attachments/")?;
            let (id, preview) = match rest.strip_suffix("/preview") {
                Some(id) => (id, true),
                None => (rest, false),
            };
            if id.is_empty() || id.contains('/') {
                return None;
            }
            match (method, preview) {
                ("GET", true) => GuestRoute::Preview,
                ("GET" | "DELETE", false) => GuestRoute::Attachment,
                _ => return None,
            }
        }
    })
}

fn agent_of_picture(path: &str) -> Option<&str> {
    path.strip_prefix("/v1/agents/")?.strip_suffix("/avatar").filter(|id| !id.is_empty() && !id.contains('/'))
}

fn agent_look(agent: &Value) -> Option<Value> {
    let text = |key: &str, limit: usize| agent.get(key).and_then(Value::as_str).filter(|value| !value.is_empty() && value.len() <= limit);
    let mut look = json!({
        "id": text("id", 128)?,
        "avatarSeed": text("avatarSeed", 128)?,
        "avatarHue": agent.get("avatarHue").filter(|hue| hue.is_number()).cloned().unwrap_or(Value::Null),
    });
    if let Some(color) = text("avatarColor", 7).filter(|color| color.starts_with('#')) {
        look["avatarColor"] = json!(color);
    }
    if let Some(url) = text("avatarUrl", 2_048).filter(|url| url.starts_with("codebot-avatar://agent/")) {
        look["avatarUrl"] = json!(url);
    }
    Some(look)
}

pub fn front_route(method: &str, path: &str) -> bool {
    FRONT_ROUTES.contains(&(method, path))
}

pub fn notification_route(method: &str, path: &str) -> bool {
    NOTIFICATION_ROUTES.contains(&(method, path))
}

pub fn open_route(method: &str, path: &str) -> bool {
    front_route(method, path) || notification_route(method, path) || guest_route(method, path).is_some()
}

pub fn event_capabilities(declared: HashSet<String>) -> HashSet<String> {
    declared.into_iter().filter(|name| EVENT_CAPABILITIES.contains(&name.as_str())).collect()
}

fn closed() -> HttpError {
    HttpError::new(404, text("error.chat.guestClosed"))
}

fn no_chat() -> HttpError {
    HttpError::new(404, text("error.backend.channelNotFound"))
}

fn no_file() -> HttpError {
    HttpError::new(404, text("error.team.attachmentNotFound"))
}

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

fn host_failure(error: HostError) -> HttpError {
    HttpError::new(error.status.unwrap_or(500), error.message)
}

pub fn guest_name(member: &MemberSummary) -> String {
    let named = member.name.as_deref().map(str::trim).filter(|name| !name.is_empty() && !name.contains('@'));
    let name = named.unwrap_or_else(|| member.username.split('@').next().unwrap_or_default());
    js_slice(if name.is_empty() { "Guest" } else { name }, NAME_LIMIT)
}

pub struct GuestGate {
    channel_id: String,
    chats: Arc<dyn TeamAgentApi>,
    port: Arc<dyn GuestChatPort>,
    drafts: Mutex<HashMap<String, String>>,
    people: Mutex<HashSet<String>>,
    looks: Mutex<HashMap<String, Value>>,
}

impl GuestGate {
    pub fn new(channel_id: &str, chats: Arc<dyn TeamAgentApi>, port: Arc<dyn GuestChatPort>) -> Arc<Self> {
        Arc::new(Self {
            channel_id: channel_id.to_string(),
            chats,
            port,
            drafts: Mutex::default(),
            people: Mutex::default(),
            looks: Mutex::default(),
        })
    }

    pub fn channel_id(&self) -> &str {
        &self.channel_id
    }

    fn caller(member: &MemberSummary) -> Caller {
        Caller { name: Some(guest_name(member)), ..Caller::of(member) }
    }

    pub fn is_guest(member: &MemberSummary) -> bool {
        member.role == TeamRole::Member && !member.disabled
    }

    pub async fn refresh_people(&self, reader: &MemberSummary) -> HashSet<String> {
        let ids: HashSet<String> = match self.chats.channels("get", json!(self.channel_id), &Self::caller(reader)).await {
            Ok(channel) => person_ids(&channel).into_iter().collect(),
            Err(_) => HashSet::new(),
        };
        *self.people.lock().unwrap_or_else(PoisonError::into_inner) = ids.clone();
        ids
    }

    async fn channel(&self, member: &MemberSummary) -> Result<(Value, i64), HttpError> {
        if !Self::is_guest(member) {
            return Err(closed());
        }
        let channel = self.chats.channels("get", json!(self.channel_id), &Self::caller(member)).await.map_err(http)?;
        let people = person_ids(&channel);
        *self.people.lock().unwrap_or_else(PoisonError::into_inner) = people.iter().cloned().collect();
        let since = people
            .contains(&member.id)
            .then(|| crate::api_routes::channel_people::reader_since(&channel, &member.id))
            .flatten()
            .ok_or_else(no_chat)?;
        Ok((channel, since))
    }

    pub fn looks_changed(&self, agents: &[Value]) -> bool {
        let mut shown = self.looks.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changed = false;
        for look in agents.iter().filter_map(agent_look) {
            let Some(before) = look.get("id").and_then(Value::as_str).and_then(|id| shown.get_mut(id)) else { continue };
            if *before != look {
                *before = look;
                changed = true;
            }
        }
        changed
    }

    async fn known_agents(&self, channel: &Value, caller: &Caller, since: i64, may_ask: bool) -> HashSet<String> {
        let mut known: HashSet<String> = HashSet::new();
        if may_ask {
            let members = channel.get("members").and_then(Value::as_array).into_iter().flatten();
            known.extend(members.filter_map(|member| member.get("agentId").and_then(Value::as_str)).map(str::to_string));
        }
        let messages = self.chats.channels("message-authors", json!(self.channel_id), caller).await.unwrap_or(Value::Null);
        known.extend(
            messages
                .as_array()
                .into_iter()
                .flatten()
                .filter(|message| message["author"]["kind"] == "agent" && message["sequence"].as_i64().is_some_and(|sequence| sequence >= since))
                .filter_map(|message| message["author"]["id"].as_str().map(str::to_string)),
        );
        known
    }

    async fn agent_picture(&self, request: &RouteRequest<'_>, channel: &Value, caller: &Caller, since: i64, may_ask: bool) -> Result<RouteAnswer, HttpError> {
        let none = || HttpError::new(404, text("error.team.avatarNotFound"));
        let id = path_identifier(agent_of_picture(request.path).unwrap_or_default(), "agentId")?;
        // The agents that people of this chat brought are part of what a guest sees here.
        let visiting = id.starts_with("visiting:");
        if !visiting && !self.known_agents(channel, caller, since, may_ask).await.contains(&id) {
            return Err(none());
        }
        let wanted = request.query.iter().find(|(key, _)| key == "v").map(|(_, value)| value.as_str());
        let file = if visiting {
            let asked = json!({ "agentId": id, "channelId": self.channel_id });
            Some(self.chats.channels("visiting-picture", asked, caller).await.map_err(http)?).filter(Value::is_object)
        } else {
            self.chats.resolve_avatar(id).await
        };
        let file = file.ok_or_else(none)?;
        if file.get("version").and_then(Value::as_str) != wanted {
            return Err(none());
        }
        picture_answer(&file).await
    }

    pub fn presence_for(&self, mut snapshot: Value, member_id: &str) -> Value {
        let people = self.people.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(members) = snapshot.get_mut("members").and_then(Value::as_array_mut) {
            members.retain(|member| {
                let id = member.get("id").and_then(Value::as_str).unwrap_or_default();
                let guest = member.get("role").and_then(Value::as_str) == Some("member")
                    && member.get("disabled").and_then(Value::as_bool) != Some(true);
                id == member_id || (guest && people.contains(id) && people.contains(member_id))
            });
            for member in members {
                let own = member.get("id").and_then(Value::as_str) == Some(member_id);
                let Some(fields) = member.as_object_mut() else { continue };
                fields.insert("typingAgentId".into(), Value::Null);
                if own {
                    continue;
                }
                let name = |key: &str| fields.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
                let (given, username) = (name("name"), name("username"));
                let shown = if given.trim().is_empty() || given.contains('@') { username.split('@').next().unwrap_or_default().to_string() } else { given };
                fields.insert("name".into(), json!(shown));
                fields.insert("username".into(), json!(shown));
                fields.insert("email".into(), Value::Null);
            }
        }
        snapshot
    }

    pub async fn answer(&self, request: &RouteRequest<'_>, presence: &(dyn Fn(&str) -> Value + Sync)) -> Result<RouteAnswer, HttpError> {
        let Some(route) = guest_route(request.method, request.path) else { return Err(closed()) };
        let member = request.member;
        if !Self::is_guest(member) {
            return Err(closed());
        }
        if !request.has(VIEW_CAPABILITY) {
            return Err(HttpError::new(426, text("error.chat.guestAppUpdate")));
        }
        if route == GuestRoute::Leave {
            self.port.leave(member.id.clone()).await.map_err(host_failure)?;
            return Ok(RouteAnswer::Empty(204));
        }
        let (channel, since) = self.channel(member).await?;
        let caller = Self::caller(member);
        let may_ask = self.port.may_ask_agents();
        match route {
            GuestRoute::Leave => Err(closed()),
            GuestRoute::Presence => Ok(RouteAnswer::Json(200, self.presence_for(presence(&member.id), &member.id))),
            GuestRoute::Agents | GuestRoute::DirectThreads => Ok(RouteAnswer::Json(200, json!([]))),
            GuestRoute::Channels => {
                let listed = self.chats.channels("list", Value::Null, &caller).await.map_err(http)?;
                let shown: Vec<Value> = listed
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|item| item.get("id").and_then(Value::as_str) == Some(self.channel_id.as_str()))
                    .map(|item| guest_channel(item, &member.id, may_ask))
                    .collect();
                Ok(RouteAnswer::Json(200, Value::Array(shown)))
            }
            GuestRoute::Visiting => {
                if !request.has(VISITING_CAPABILITY) {
                    return Err(HttpError::new(426, text("error.chat.guestAppUpdate")));
                }
                let body = self.body(request)?;
                if body.get("action").and_then(Value::as_str) == Some("trust") {
                    return Err(HttpError::new(403, text("error.chat.visitingOwner")));
                }
                let answer = self.chats.channels("visiting", Value::Object(body), &caller).await.map_err(http)?;
                Ok(RouteAnswer::Json(200, answer))
            }
            GuestRoute::Read => self.read(request, &caller, may_ask).await,
            GuestRoute::Command => self.command(request, &caller, may_ask).await,
            GuestRoute::DeleteMessage => self.delete_message(request, &caller, since).await,
            GuestRoute::Typing => {
                let body = self.body(request)?;
                let typing = body.get("typing").and_then(Value::as_bool).ok_or_else(|| HttpError::new(400, "Provide a valid chat and typing state."))?;
                self.chats.channels("typing", json!({ "channelId": self.channel_id, "typing": typing }), &caller).await.map_err(http)?;
                Ok(RouteAnswer::Json(200, json!({})))
            }
            GuestRoute::People => {
                let sent: Option<Value> = request.raw_body().and_then(|bytes| serde_json::from_slice(bytes).ok());
                if sent.as_ref().and_then(|body| body.get("channelId")).is_some_and(|id| id.as_str() != Some(self.channel_id.as_str())) {
                    return Err(no_chat());
                }
                let people: Vec<Value> = self
                    .port
                    .people(&person_ids(&channel))
                    .into_iter()
                    .map(|person| {
                        let mut value = json!({ "memberId": person.id, "name": js_slice(&person.name, NAME_LIMIT) });
                        if let Some(url) = person.avatar_url.filter(|url| !url.is_empty() && url.encode_utf16().count() <= 2_048) {
                            value["avatarUrl"] = json!(url);
                        }
                        value
                    })
                    .collect();
                Ok(RouteAnswer::Json(200, json!({ "people": people })))
            }
            GuestRoute::Image => self.image(request, &caller).await,
            GuestRoute::AgentPicture => self.agent_picture(request, &channel, &caller, since, may_ask).await,
            GuestRoute::Upload => self.upload(request).await,
            GuestRoute::Attachment => self.attachment(request, &caller, since).await,
            GuestRoute::Preview => self.preview(request, &caller, since).await,
            GuestRoute::View => {
                let _ = request.body()?;
                Ok(RouteAnswer::Json(200, self.view(&channel, &caller, since, may_ask).await))
            }
            GuestRoute::Levels => {
                let _ = request.body()?;
                Ok(RouteAnswer::Json(200, self.levels(&member.id)))
            }
            GuestRoute::SetLevel => {
                let body = request.body()?;
                if body.get("agentId").and_then(Value::as_str) != Some(self.channel_id.as_str()) {
                    return Err(closed());
                }
                let level = match body.get("level") {
                    Some(Value::Null) => None,
                    Some(Value::String(level)) if LEVEL_NAMES.contains(&level.as_str()) => Some(level.as_str()),
                    _ => return Err(HttpError::new(400, "Invalid agent notification level request.")),
                };
                self.port.set_level(&member.id, level).map_err(host_failure)?;
                Ok(RouteAnswer::Json(200, self.levels(&member.id)))
            }
        }
    }

    fn body(&self, request: &RouteRequest<'_>) -> Result<Map<String, Value>, HttpError> {
        let body = request.body()?;
        if string_field(&body, "channelId", false, 128)? != self.channel_id {
            return Err(no_chat());
        }
        Ok(body)
    }

    fn levels(&self, member_id: &str) -> Value {
        let agents: Vec<Value> =
            self.port.level(member_id).into_iter().map(|level| json!({ "agentId": self.channel_id, "level": level })).collect();
        json!({ "server": null, "agents": agents })
    }

    async fn view(&self, channel: &Value, caller: &Caller, since: i64, may_ask: bool) -> Value {
        let known = self.known_agents(channel, caller, since, may_ask).await;
        let listed = if known.is_empty() { Value::Null } else { self.chats.call("agent:list", Value::Null).await.unwrap_or(Value::Null) };
        let looks: Vec<Value> = listed
            .as_array()
            .into_iter()
            .flatten()
            .filter(|agent| agent.get("id").and_then(Value::as_str).is_some_and(|id| known.contains(id)))
            .filter_map(agent_look)
            .take(100)
            .collect();
        *self.looks.lock().unwrap_or_else(PoisonError::into_inner) =
            looks.iter().filter_map(|look| Some((look["id"].as_str()?.to_string(), look.clone()))).collect();
        let mut agents = Vec::new();
        if may_ask {
            let members: HashSet<&str> =
                channel.get("members").and_then(Value::as_array).into_iter().flatten().filter_map(|member| member.get("agentId").and_then(Value::as_str)).collect();
            agents = listed
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|agent| {
                    let id = agent.get("id").and_then(Value::as_str).filter(|id| members.contains(id))?;
                    let name = agent.get("name").and_then(Value::as_str).filter(|name| !name.is_empty())?;
                    Some(json!({ "id": id, "name": js_slice(name, 200) }))
                })
                .take(100)
                .collect();
        }
        json!({
            "channelId": self.channel_id,
            "memberId": caller.id,
            "chatName": js_slice(channel.get("name").and_then(Value::as_str).unwrap_or_default(), 200),
            "hostName": js_slice(&self.port.host_name(), NAME_LIMIT),
            "mayAskAgents": may_ask,
            "agents": agents,
            "looks": looks,
        })
    }

    async fn read(&self, request: &RouteRequest<'_>, caller: &Caller, may_ask: bool) -> Result<RouteAnswer, HttpError> {
        let body = self.body(request)?;
        let mut input = json!({ "channelId": self.channel_id });
        if let Some(before) = body.get("beforeSequence").filter(|before| !before.is_null()) {
            input["beforeSequence"] = before.clone();
        }
        let page = self.chats.channels("read", input, caller).await.map_err(http)?;
        let page = guest_page(&page, &caller.id, may_ask);
        let page = channels::guest_sized_page(request, &self.chats, caller.clone(), &self.channel_id, page).await?;
        Ok(RouteAnswer::Json(200, page))
    }

    async fn command(&self, request: &RouteRequest<'_>, caller: &Caller, may_ask: bool) -> Result<RouteAnswer, HttpError> {
        let body = self.body(request)?;
        let kind = body.get("type").and_then(Value::as_str).unwrap_or_default();
        let field = |name: &str| body.get(name).cloned().unwrap_or(Value::Null);
        let mut input = json!({ "type": kind, "channelId": self.channel_id, "operationId": field("operationId") });
        let mut sent = Vec::new();
        match kind {
            "read" => input["throughSequence"] = field("throughSequence"),
            "send" => {
                let visiting = field("recipientAgentId").as_str().is_some_and(|id| id.starts_with("visiting:"));
                let asks = !(field("recipientAgentId").is_null() || visiting) || field("askAgents") == json!(true);
                if asks && !may_ask {
                    return Err(HttpError::new(403, text("error.chat.guestNoAgents")));
                }
                let drafts = field("attachmentDraftIds");
                sent = drafts.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
                let all = drafts.as_array().is_none_or(|list| list.len() == sent.len());
                if !all || !sent.iter().all(|id| self.owns_draft(id, &caller.id)) {
                    return Err(no_file());
                }
                input["text"] = field("text");
                input["recipientAgentId"] = field("recipientAgentId");
                input["replyToMessageId"] = field("replyToMessageId");
                input["attachmentDraftIds"] = json!(sent);
                for name in ["mentionMemberIds", "askAgents"] {
                    if let Some(value) = body.get(name) {
                        input[name] = value.clone();
                    }
                }
                input["noAgents"] = json!(!may_ask);
            }
            "resume" => {
                if !may_ask {
                    return Err(HttpError::new(403, text("error.chat.guestNoAgents")));
                }
                let page = self.chats.channels("read", json!({ "channelId": self.channel_id }), caller).await.map_err(http)?;
                let own = page.get("agentStates").and_then(Value::as_array).into_iter().flatten().any(|state| {
                    state["state"] == "failed" && state["taskId"] == field("taskId") && state["requestedBy"].as_str() == Some(caller.id.as_str())
                });
                if !own {
                    return Err(HttpError::new(403, text("error.chat.guestClosed")));
                }
                input["taskId"] = field("taskId");
                input["recipientAgentId"] = Value::Null;
            }
            "stop" => {
                let page = self.chats.channels("read", json!({ "channelId": self.channel_id }), caller).await.map_err(http)?;
                let own = page.get("agentStates").and_then(Value::as_array).into_iter().flatten().any(|state| state["taskId"] == field("taskId") && own_run(state, &caller.id));
                if !own {
                    return Err(HttpError::new(403, text("error.chat.guestStopOwn")));
                }
                input["taskId"] = field("taskId");
                input["recipientAgentId"] = Value::Null;
            }
            _ => return Err(HttpError::new(403, text("error.chat.guestClosed"))),
        }
        let changed = self.chats.channels("command", input, caller).await.map_err(http)?;
        let mut drafts = self.drafts.lock().unwrap_or_else(PoisonError::into_inner);
        for id in &sent {
            drafts.remove(id);
        }
        drop(drafts);
        Ok(RouteAnswer::Json(200, guest_channel(&changed, &caller.id, may_ask)))
    }

    async fn delete_message(&self, request: &RouteRequest<'_>, caller: &Caller, since: i64) -> Result<RouteAnswer, HttpError> {
        let body = self.body(request)?;
        let message_id = string_field(&body, "messageId", false, 128)?;
        let messages = self.chats.channels("message-authors", json!(self.channel_id), caller).await.map_err(http)?;
        let found = messages.as_array().into_iter().flatten().find(|message| {
            message["id"].as_str() == Some(message_id.as_str()) && message["sequence"].as_i64().is_some_and(|sequence| sequence >= since)
        });
        let Some(found) = found else { return Err(HttpError::new(404, text("error.backend.messageDeleteNotFound"))) };
        if found["author"]["kind"] != "member" || found["author"]["id"].as_str() != Some(caller.id.as_str()) {
            return Err(HttpError::new(403, text("error.backend.messageDeleteForbidden")));
        }
        self.chats.channels("delete-message", json!({ "channelId": self.channel_id, "messageId": message_id }), caller).await.map_err(http)?;
        Ok(RouteAnswer::Empty(204))
    }

    fn owns_draft(&self, id: &str, member_id: &str) -> bool {
        self.drafts.lock().unwrap_or_else(PoisonError::into_inner).get(id).is_some_and(|owner| owner == member_id)
    }

    async fn image(&self, request: &RouteRequest<'_>, caller: &Caller) -> Result<RouteAnswer, HttpError> {
        let query = |name: &str| request.query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
        if query("channelId") != Some(self.channel_id.as_str()) {
            return Err(no_chat());
        }
        let file = self.chats.channels("image", json!(self.channel_id), caller).await.map_err(http)?;
        let none = || HttpError::new(404, text("error.team.avatarNotFound"));
        if file.is_null() || file.get("version").and_then(Value::as_str) != query("v") {
            return Err(none());
        }
        picture_answer(&file).await
    }

    async fn upload(&self, request: &RouteRequest<'_>) -> Result<RouteAnswer, HttpError> {
        let member_id = request.member.id.clone();
        let open = self.drafts.lock().unwrap_or_else(PoisonError::into_inner).values().filter(|owner| **owner == member_id).count();
        if open >= DRAFT_LIMIT {
            return Err(HttpError::new(429, text("error.remote.fileTooLarge")));
        }
        let answer = crate::api_routes::agents::upload(request, &self.chats).await?;
        if let RouteAnswer::Json(_, draft) = &answer
            && let Some(id) = draft.get("id").and_then(Value::as_str)
        {
            self.drafts.lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_string(), member_id);
        }
        Ok(answer)
    }

    async fn require_file(&self, id: &str, caller: &Caller, since: i64) -> Result<Value, HttpError> {
        if !self.owns_draft(id, &caller.id) {
            let sent = self.chats.attachment_channel_messages(id.to_string()).await.map_err(http)?;
            let here: HashSet<&str> =
                sent.iter().filter(|(channel_id, _)| *channel_id == self.channel_id).map(|(_, message_id)| message_id.as_str()).collect();
            if here.is_empty() {
                return Err(no_file());
            }
            let messages = self.chats.channels("message-authors", json!(self.channel_id), caller).await.map_err(http)?;
            let readable = messages.as_array().into_iter().flatten().any(|message| {
                message.get("id").and_then(Value::as_str).is_some_and(|id| here.contains(id))
                    && message.get("sequence").and_then(Value::as_i64).is_some_and(|sequence| sequence >= since)
            });
            if !readable {
                return Err(no_file());
            }
        }
        self.chats.resolve_attachment(id.to_string()).await.map_err(http)?.ok_or_else(no_file)
    }

    async fn attachment(&self, request: &RouteRequest<'_>, caller: &Caller, since: i64) -> Result<RouteAnswer, HttpError> {
        let id = path_identifier(request.path.strip_prefix("/v1/attachments/").unwrap_or_default(), "attachmentId")?;
        if request.method == "DELETE" {
            if !self.owns_draft(&id, &caller.id) {
                return Err(no_file());
            }
            self.chats.discard_attachment(id.clone()).await.map_err(http)?;
            self.drafts.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
            return Ok(RouteAnswer::Empty(204));
        }
        let file = self.require_file(&id, caller, since).await?;
        crate::api_routes::agents::file_answer(&file).await
    }

    async fn preview(&self, request: &RouteRequest<'_>, caller: &Caller, since: i64) -> Result<RouteAnswer, HttpError> {
        let raw = request.path.strip_prefix("/v1/attachments/").and_then(|rest| rest.strip_suffix("/preview")).unwrap_or_default();
        let id = path_identifier(raw, "attachmentId")?;
        let file = self.require_file(&id, caller, since).await?;
        crate::api_routes::files::preview_answer(&self.chats, &file).await
    }

    pub async fn event_for(&self, event: &Value, guests: &[MemberSummary]) -> Option<(Value, HashSet<String>)> {
        if event.get("channelId").and_then(Value::as_str) != Some(self.channel_id.as_str()) {
            return None;
        }
        let clean = guest_event(event)?;
        let reader = guests.first()?;
        let people = self.refresh_people(reader).await;
        let typist = (clean["type"] == "channel-typing").then(|| clean["memberId"].as_str()).flatten();
        let left: HashSet<&str> = if clean["type"] == "channel-people-changed" {
            event.get("alsoTo").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect()
        } else {
            HashSet::new()
        };
        let to = guests
            .iter()
            .filter(|guest| Self::is_guest(guest))
            .filter(|guest| people.contains(&guest.id) || left.contains(guest.id.as_str()))
            .filter(|guest| typist != Some(guest.id.as_str()))
            .map(|guest| guest.id.clone())
            .collect();
        Some((clean, to))
    }
}

async fn picture_answer(file: &Value) -> Result<RouteAnswer, HttpError> {
    let none = || HttpError::new(404, text("error.team.avatarNotFound"));
    let bytes = tokio::fs::read(file.get("path").and_then(Value::as_str).unwrap_or_default()).await.map_err(|_| none())?;
    let mime_type = file.get("mimeType").and_then(Value::as_str).unwrap_or("image/png").to_string();
    let headers = vec![
        ("content-type".to_string(), mime_type),
        ("content-length".to_string(), bytes.len().to_string()),
        ("cache-control".to_string(), "private, max-age=31536000, immutable".to_string()),
        ("x-content-type-options".to_string(), "nosniff".to_string()),
    ];
    Ok(RouteAnswer::Raw(HttpResponse { status: 200, headers, body: bytes, accept: None }))
}

fn guest_event(event: &Value) -> Option<Value> {
    let channel_id = event.get("channelId")?;
    Some(match event.get("type").and_then(Value::as_str)? {
        "channels-changed" => json!({ "type": "channels-changed", "channelId": channel_id, "revision": event.get("revision")? }),
        "channel-people-changed" => json!({ "type": "channel-people-changed", "channelId": channel_id }),
        "channel-typing" => json!({
            "type": "channel-typing",
            "channelId": channel_id,
            "memberId": event.get("memberId")?,
            "typing": event.get("typing")?,
        }),
        _ => return None,
    })
}

pub fn guest_event_kind(kind: &str) -> bool {
    matches!(kind, "channels-changed" | "channel-people-changed" | "channel-typing")
}

fn copied(value: &Value, names: &[&str]) -> Map<String, Value> {
    names.iter().filter_map(|name| Some((name.to_string(), value.get(*name)?.clone()))).collect()
}

fn guest_channel(channel: &Value, member_id: &str, may_ask: bool) -> Value {
    let mut shown = copied(channel, &["id", "name", "icon", "imageUrl", "archived", "revision", "createdAt", "unreadCount"]);
    shown.insert("title".into(), json!(""));
    shown.insert("instructions".into(), json!(""));
    let field = |name: &str| channel.get(name).cloned();
    shown.insert("members".into(), if may_ask { field("members").unwrap_or_else(|| json!([])) } else { json!([]) });
    shown.insert("leadAgentId".into(), if may_ask { field("leadAgentId").unwrap_or(Value::Null) } else { Value::Null });
    shown.insert("talk".into(), if may_ask { field("talk").unwrap_or_else(|| json!("people")) } else { json!("people") });
    let people: Vec<Value> = channel
        .get("people")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|person| {
            let id = person.get("memberId").and_then(Value::as_str)?;
            let since = if id == member_id { person.get("since").cloned().unwrap_or_else(|| json!("start")) } else { json!("start") };
            Some(json!({ "memberId": id, "since": since }))
        })
        .collect();
    shown.insert("people".into(), Value::Array(people));
    if channel.get("activeTasks").is_some() {
        shown.insert("activeTasks".into(), json!(0));
        shown.insert("openTasks".into(), json!(0));
    }
    if let Some(last) = channel.get("lastMessage") {
        let last = if last.is_object() {
            let mut preview = copied(last, &["authorName", "status", "text", "at", "mentionsReader"]);
            if let Some(author) = last.get("author") {
                preview.insert("author".into(), Value::Object(copied(author, &["kind", "id"])));
            }
            Value::Object(preview)
        } else {
            Value::Null
        };
        shown.insert("lastMessage".into(), last);
    }
    Value::Object(shown)
}

fn guest_message(item: &Value) -> Value {
    let mut shown = copied(item, &["id", "channelId", "sequence", "superseded"]);
    shown.insert("taskId".into(), Value::Null);
    shown.insert("author".into(), Value::Object(copied(item.get("author").unwrap_or(&Value::Null), &["kind", "id", "name"])));
    let message = item.get("message").unwrap_or(&Value::Null);
    let mut body = copied(message, &["id", "author", "text", "createdAt", "status", "source", "senderAgentId", "replyToMessageId"]);
    if let Some(event) = message.get("itemType").filter(|kind| kind.as_str().is_some_and(|kind| kind.starts_with("channel-routing-event:"))) {
        body.insert("itemType".into(), event.clone());
    }
    if let Some(sender) = message.get("senderMember").filter(|sender| sender.is_object()) {
        body.insert("senderMember".into(), Value::Object(copied(sender, &["id", "name"])));
    }
    if let Some(files) = message.get("attachments").and_then(Value::as_array) {
        let files = files.iter().map(|file| Value::Object(copied(file, &["id", "name", "size", "kind", "mimeType", "previewKind", "previewUrl"]))).collect();
        body.insert("attachments".into(), Value::Array(files));
    }
    shown.insert("message".into(), Value::Object(body));
    Value::Object(shown)
}

fn work_note(item: &Value) -> bool {
    item.pointer("/message/itemType")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "commentary" || kind.starts_with("mcp-sign-in:") || kind.starts_with("setting-link:"))
}

fn own_run(state: &Value, member_id: &str) -> bool {
    matches!(state["state"].as_str(), Some("working" | "approval")) && state["requestedBy"].as_str() == Some(member_id)
}

fn guest_agent_state(state: &Value, member_id: &str, may_ask: bool) -> Value {
    let mut shown = copied(state, &["taskId", "agentId", "name", "state", "reason"]);
    if own_run(state, member_id) {
        shown.insert("stop".into(), json!(true));
    }
    if may_ask && state["state"] == "failed" && state["requestedBy"].as_str() == Some(member_id) {
        shown.insert("retry".into(), json!(true));
    }
    if let Some(name) = shown.get("name").and_then(Value::as_str).map(|name| js_slice(name, 200)) {
        shown.insert("name".into(), json!(name));
    }
    if let Some(reason) = shown.get("reason").and_then(Value::as_str).map(|reason| js_slice(reason, 500)) {
        shown.insert("reason".into(), json!(reason));
    }
    Value::Object(shown)
}

fn guest_page(page: &Value, member_id: &str, may_ask: bool) -> Value {
    let mut shown = copied(page, &["olderCursor", "throughSequence", "olderCount", "oldestAt"]);
    shown.insert("channel".into(), guest_channel(page.get("channel").unwrap_or(&Value::Null), member_id, may_ask));
    let messages = page.get("messages").and_then(Value::as_array).into_iter().flatten().filter(|item| !work_note(item)).map(guest_message).collect();
    let states: Vec<Value> = page.get("agentStates").and_then(Value::as_array).into_iter().flatten().take(200).map(|state| guest_agent_state(state, member_id, may_ask)).collect();
    if !states.is_empty() {
        shown.insert("agentStates".into(), Value::Array(states));
    }
    shown.insert("messages".into(), Value::Array(messages));
    shown.insert("tasks".into(), json!([]));
    Value::Object(shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_that_is_not_listed_is_closed() {
        for (method, path) in [
            ("POST", "/v1/agents"),
            ("PATCH", "/v1/me"),
            ("GET", "/v1/team/members"),
            ("GET", "/v1/team/invites"),
            ("GET", "/v1/channels/"),
            ("GET", "/v1/channels/read"),
            ("POST", "/v1/channels/delete"),
            ("PUT", "/v1/channels/image"),
            ("DELETE", "/v1/channels/image"),
            ("POST", "/v1/attachments/a"),
            ("GET", "/v1/attachments/"),
            ("GET", "/v1/attachments/a/b"),
            ("DELETE", "/v1/attachments/a/preview"),
            ("GET", "/v1/something-new"),
            ("POST", "/v1/agent-notification-levels/server"),
        ] {
            assert!(!open_route(method, path), "{method} {path}");
        }
        assert!(open_route("GET", "/v1/attachments/a/preview"));
        assert!(open_route("GET", "/v1/agents/a/avatar"));
        for (method, path) in [("PUT", "/v1/agents/a/avatar"), ("DELETE", "/v1/agents/a/avatar"), ("GET", "/v1/agents/a"), ("GET", "/v1/agents/a/b/avatar"), ("GET", "/v1/agents//avatar")] {
            assert!(!open_route(method, path), "{method} {path}");
        }
    }

    #[test]
    fn a_guest_gets_only_the_listed_fields() {
        let channel = json!({
            "id": "c", "name": "Trip", "title": "secret title", "instructions": "secret", "members": [{ "agentId": "max" }],
            "leadAgentId": "max", "folders": ["/Users/owner"], "projectId": "p", "archived": false, "revision": 1,
            "createdAt": "2026-01-01T00:00:00.000Z", "talk": "agents", "browser": { "kind": "member", "agentId": "max" },
            "people": [{ "memberId": "g", "since": 7 }, { "memberId": "o", "since": 3 }], "threads": [{ "agentId": "max", "threadId": "t" }],
            "unreadCount": 1, "activeTasks": 2, "openTasks": 2,
            "lastMessage": { "authorName": "Ann", "author": { "kind": "member", "id": "o", "email": "x" }, "text": "hi", "at": "now", "extra": 1 },
        });
        let shown = guest_channel(&channel, "g", false);
        assert_eq!(shown["members"], json!([]));
        assert_eq!(shown["leadAgentId"], Value::Null);
        assert_eq!(shown["people"], json!([{ "memberId": "g", "since": 7 }, { "memberId": "o", "since": "start" }]));
        for text in ["secret", "/Users/owner", "max", "threadId", "projectId", "extra", "email"] {
            assert!(!shown.to_string().contains(text), "{text}");
        }
        assert_eq!(guest_channel(&channel, "g", true)["members"], channel["members"]);
        let item = json!({ "id": "m", "channelId": "c", "sequence": 8, "superseded": false, "taskId": "task-1",
            "author": { "kind": "agent", "id": "max", "name": "Max" },
            "message": { "id": "m", "author": "agent", "text": "ok", "createdAt": "x", "status": "completed",
                "trace": { "cwd": "/Users/owner" }, "plan": {}, "uiBlock": {}, "turnId": "turn-1",
                "attachments": [{ "id": "a", "name": "n", "path": "/Users/owner/n" }] } });
        let shown = guest_message(&item).to_string();
        for text in ["/Users/owner", "task-1", "turn-1", "plan", "uiBlock", "trace"] {
            assert!(!shown.contains(text), "{text}");
        }
        let mut event = item.clone();
        event["message"]["itemType"] = json!("channel-routing-event:assigned:max");
        assert_eq!(guest_message(&event)["message"]["itemType"], "channel-routing-event:assigned:max");
        let mut note = item.clone();
        note["message"]["itemType"] = json!("commentary");
        let page = json!({ "channel": channel, "messages": [item, event, note], "tasks": [{ "id": "task-1" }], "agentStates": [
            { "taskId": "t", "agentId": "max", "name": "Max", "state": "failed", "reason": null, "requestedBy": "g" },
            { "taskId": "u", "agentId": "max", "name": "Max", "state": "failed", "reason": null, "requestedBy": "o" },
        ] });
        let shown = guest_page(&page, "g", true);
        assert_eq!((shown["messages"].as_array().unwrap().len(), &shown["tasks"]), (2, &json!([])));
        assert_eq!(shown["agentStates"], json!([
            { "taskId": "t", "agentId": "max", "name": "Max", "state": "failed", "reason": null, "retry": true },
            { "taskId": "u", "agentId": "max", "name": "Max", "state": "failed", "reason": null },
        ]));
        assert!(guest_page(&page, "g", false)["agentStates"][0].get("retry").is_none());
    }

    struct OneList;

    impl TeamAgentApi for OneList {
        fn call<'a>(&'a self, channel: &'a str, _: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            assert_eq!(channel, "agent:list");
            Box::pin(async {
                Ok(json!([
                    { "id": "planner", "name": "Planner", "title": "secret title", "workspacePath": "/Users/owner", "threadId": "t",
                      "avatarSeed": "plan:1", "avatarHue": 30, "avatarColor": "#aa3300", "avatarUrl": "codebot-avatar://agent/planner?v=1", "provider": "claude" },
                    { "id": "other", "name": "Other agent", "avatarSeed": "other" },
                ]))
            })
        }
        fn call_as<'a>(&'a self, _: &'a str, _: Value, _: &'a Caller) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            unimplemented!()
        }
        fn channels<'a>(&'a self, channel: &'a str, _: Value, _: &'a Caller) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
            assert_eq!(channel, "message-authors");
            Box::pin(async {
                Ok(json!([
                    { "id": "m1", "sequence": 1, "author": { "kind": "agent", "id": "other" } },
                    { "id": "m2", "sequence": 5, "author": { "kind": "member", "id": "planner" } },
                ]))
            })
        }
        fn agent_for_request(&self, _: Value) -> BoxFuture<'_, Option<String>> {
            unimplemented!()
        }
        fn prepare_attachment(&self, _: String, _: String, _: Vec<u8>) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
            unimplemented!()
        }
        fn discard_attachment(&self, _: String) -> BoxFuture<'_, Result<(), ServiceFailure>> {
            unimplemented!()
        }
        fn resolve_avatar(&self, _: String) -> BoxFuture<'_, Option<Value>> {
            unimplemented!()
        }
        fn resolve_attachment(&self, _: String) -> BoxFuture<'_, Result<Option<Value>, ServiceFailure>> {
            unimplemented!()
        }
        fn accept_with_phone(&self, _: Value, _: bool, _: Value) -> BoxFuture<'_, Result<(), ServiceFailure>> {
            unimplemented!()
        }
    }

    struct Closed;

    impl GuestChatPort for Closed {
        fn may_ask_agents(&self) -> bool {
            false
        }
        fn host_name(&self) -> String {
            "Ada".into()
        }
        fn people(&self, _: &[String]) -> Vec<ChatPerson> {
            Vec::new()
        }
        fn level(&self, _: &str) -> Option<String> {
            None
        }
        fn set_level(&self, _: &str, _: Option<&str>) -> HostResult<()> {
            Ok(())
        }
        fn leave(&self, _: String) -> BoxFuture<'_, HostResult<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn a_guest_gets_the_names_of_the_agents_of_the_chat_only_when_the_owner_allows_it() {
        let gate = GuestGate::new("c", Arc::new(OneList), Arc::new(Closed));
        let channel = json!({ "id": "c", "name": "Trip", "members": [{ "agentId": "planner" }] });
        let guest = Caller { id: "g".into(), name: None, sender: None, role: TeamRole::Member, from_chrome: false, other_device: false };
        let off = gate.view(&channel, &guest, 2, false).await;
        assert_eq!((&off["agents"], &off["looks"]), (&json!([]), &json!([])), "nothing of an agent that the guest cannot see");
        let look = json!({ "id": "planner", "avatarSeed": "plan:1", "avatarHue": 30, "avatarColor": "#aa3300", "avatarUrl": "codebot-avatar://agent/planner?v=1" });
        let on = gate.view(&channel, &guest, 2, true).await;
        assert_eq!(on["agents"], json!([{ "id": "planner", "name": "Planner" }]), "no other agent and no other field");
        assert_eq!(on["looks"], json!([look]), "only the look");
        assert_eq!(gate.view(&channel, &guest, 0, false).await["looks"][0]["id"], "other", "an agent that wrote in the part that the guest reads");

        gate.view(&channel, &guest, 2, true).await;
        let mut changed = json!({ "id": "planner", "avatarSeed": "plan:1", "avatarHue": 30, "avatarColor": "#aa3300", "avatarUrl": "codebot-avatar://agent/planner?v=1", "preview": "p" });
        assert!(!gate.looks_changed(std::slice::from_ref(&changed)), "the same look");
        changed["avatarColor"] = json!("#00aa33");
        assert!(gate.looks_changed(std::slice::from_ref(&changed)));
        assert!(!gate.looks_changed(&[changed, json!({ "id": "other", "avatarSeed": "new" })]), "an agent that the guest did not get");
    }

    #[test]
    fn only_the_events_of_a_chat_have_a_guest_form() {
        assert_eq!(guest_event(&json!({ "type": "channel-people-changed", "channelId": "c", "alsoTo": ["x"] })), Some(json!({ "type": "channel-people-changed", "channelId": "c" })));
        assert!(guest_event(&json!({ "type": "channel-memories-changed", "channelId": "c" })).is_none());
        assert!(guest_event(&json!({ "type": "conversation", "channelId": "c" })).is_none());
    }
}
