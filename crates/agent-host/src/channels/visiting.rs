use super::guests::{stored, viewer};
use super::invites::{field, write_file};
use super::people::{self, Access};
use super::store::store;
use super::writes::ChannelChange;
use crate::contracts::{AVATAR_STORED_BYTES, avatar_file_extension, is_uuid_v4, is_valid_avatar_image};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::store::agent::avatar_url;
use base64::Engine;
use crate::texts::{Param, text_with};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub const CAPABILITY: &str = "visiting-agents-v1";
pub const ROUTE: &str = "/v1/channels/visiting";
pub const ID_PREFIX: &str = "visiting:";
pub const NAME_LIMIT: usize = 40;
pub const QUESTION_LIMIT: usize = 4_000;
pub const ANSWER_LIMIT: usize = 4_000;
pub const CHAIN_LIMIT: u32 = 3;
const FILE: &str = "codebot-visiting-agents-v1.json";
const OWNER_NAME_LIMIT: usize = 60;
const AGENTS_OF_PERSON: usize = 3;
const AGENTS_OF_CHAT: usize = 8;
const NAMED_LIMIT: usize = 3;
const WAITING_OF_AGENT: usize = 5;
const WAITING_OF_CHAT: usize = 10;
const CONTEXT_MESSAGES: i64 = 30;
const CONTEXT_TEXT_LIMIT: usize = 2_000;
const TRIES: u32 = 2;
const LEASE_MS: i64 = 300_000;
const SEEN_MS: i64 = 90_000;
const EXPIRES_MS: i64 = 86_400_000;
const SWEEP: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Agent {
    agent_id: String,
    name: String,
    owner_member_id: String,
    owner_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    look: Option<Look>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    picture: Option<Picture>,
}

/// The own picture of a visiting agent, as the computer of the chat keeps it. The version is that of the owner's
/// computer, so that the owner knows whether this computer has the newest one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Picture {
    version: String,
    mime_type: String,
}

/// The picture as the owner's computer sends it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SentPicture {
    pub version: String,
    pub mime_type: String,
    pub data: String,
}

const PICTURES: &str = "codebot-visiting-pictures";
/// The base64 of the largest picture that an agent can have.
const PICTURE_TEXT_LIMIT: usize = AVATAR_STORED_BYTES.div_ceil(3) * 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Look {
    pub avatar_seed: String,
    #[serde(default)]
    pub avatar_hue: Option<serde_json::Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_color: Option<String>,
}

impl Look {
    pub fn read(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str);
        let avatar_seed = text("avatarSeed")
            .filter(|seed| !seed.is_empty() && seed.len() <= 128 && seed.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, ':' | '-')))?
            .to_string();
        let avatar_hue = value.get("avatarHue").and_then(|hue| hue.as_u64()).filter(|hue| *hue < 360).map(serde_json::Number::from);
        let avatar_color = text("avatarColor")
            .filter(|color| color.len() == 7 && color.strip_prefix('#').is_some_and(|hex| hex.chars().all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'))))
            .map(str::to_string);
        Some(Self { avatar_seed, avatar_hue, avatar_color })
    }

    fn put(&self, into: &mut Value) {
        into["avatarSeed"] = json!(self.avatar_seed);
        into["avatarHue"] = json!(self.avatar_hue);
        if let Some(color) = &self.avatar_color {
            into["avatarColor"] = json!(color);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ask {
    ask_id: String,
    agent_id: String,
    message_id: String,
    asked_by: String,
    chain: u32,
    created_at: i64,
    #[serde(default)]
    lease_until: i64,
    #[serde(default)]
    tries: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Chat {
    trusted: Vec<String>,
    agents: Vec<Agent>,
    asks: Vec<Ask>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    former: Vec<(String, Look)>,
}

const FORMER_LOOKS: usize = 32;

type Book = std::collections::BTreeMap<String, Chat>;

#[derive(Debug, Clone, Default)]
struct Live {
    seen: i64,
    status: String,
    failed: bool,
}

#[derive(Default)]
pub struct VisitingState {
    book: Mutex<Option<Book>>,
    live: Mutex<HashMap<String, Live>>,
    shown: Mutex<HashMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    List,
    Trust { member_id: String, may_bring: bool },
    Add { name: String, look: Option<Look>, picture: Option<SentPicture> },
    Remove { agent_id: String },
    /// `picture`: `None` leaves it, `Some(None)` takes it away.
    Work { agent_id: String, status: String, look: Option<Look>, picture: Option<Option<SentPicture>> },
    Answer { agent_id: String, ask_id: String, text: Option<String> },
}

impl Action {
    pub fn wire(&self, channel_id: &str) -> Value {
        match self {
            Action::List => json!({ "channelId": channel_id, "action": "list" }),
            Action::Trust { member_id, may_bring } => json!({ "channelId": channel_id, "action": "trust", "memberId": member_id, "mayBring": may_bring }),
            Action::Add { name, look, picture } => {
                let mut value = json!({ "channelId": channel_id, "action": "add", "name": name });
                if let Some(look) = look {
                    look.put(&mut value);
                }
                if let Some(picture) = picture {
                    value["picture"] = json!(picture);
                }
                value
            }
            Action::Remove { agent_id } => json!({ "channelId": channel_id, "action": "remove", "agentId": agent_id }),
            Action::Work { agent_id, status, look, picture } => {
                let mut value = json!({ "channelId": channel_id, "action": "work", "agentId": agent_id, "status": status });
                if let Some(look) = look {
                    look.put(&mut value);
                }
                if let Some(picture) = picture {
                    value["picture"] = json!(picture);
                }
                value
            }
            Action::Answer { agent_id, ask_id, text } => {
                let mut value = json!({ "channelId": channel_id, "action": "answer", "agentId": agent_id, "askId": ask_id });
                if let Some(text) = text {
                    value["text"] = json!(text);
                }
                value
            }
        }
    }
}

pub fn parse(value: &Value) -> AgentResult<(String, Action)> {
    let invalid = || AgentError::invalid("Provide a valid request for the agents of the people in a chat.");
    let object = value.as_object().ok_or_else(invalid)?;
    let id = |key: &str| object.get(key).filter(|value| super::contract::is_identifier(Some(value))).and_then(Value::as_str).map(str::to_string);
    let channel_id = id("channelId").ok_or_else(invalid)?;
    // A picture that does not read is left out: the agent keeps its shape, and the rest of the request works.
    let picture = || object.get("picture").and_then(|value| serde_json::from_value::<SentPicture>(value.clone()).ok());
    let action = match object.get("action").and_then(Value::as_str) {
        Some("list") => Action::List,
        Some("trust") => Action::Trust {
            member_id: id("memberId").ok_or_else(invalid)?,
            may_bring: object.get("mayBring").and_then(Value::as_bool).ok_or_else(invalid)?,
        },
        Some("add") => Action::Add {
            name: object.get("name").and_then(Value::as_str).filter(|name| name.len() <= 800).ok_or_else(invalid)?.to_string(),
            look: Look::read(value),
            picture: picture(),
        },
        Some("remove") => Action::Remove { agent_id: id("agentId").ok_or_else(invalid)? },
        Some("work") => Action::Work {
            agent_id: id("agentId").ok_or_else(invalid)?,
            status: object.get("status").and_then(Value::as_str).filter(|status| matches!(*status, "ready" | "limit" | "paused")).ok_or_else(invalid)?.to_string(),
            look: Look::read(value),
            picture: match object.get("picture") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(_) => picture().map(Some),
            },
        },
        Some("answer") => Action::Answer {
            agent_id: id("agentId").ok_or_else(invalid)?,
            ask_id: id("askId").ok_or_else(invalid)?,
            text: match object.get("text") {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) if text.len() <= 100_000 => Some(text.clone()),
                Some(_) => return Err(invalid()),
            },
        },
        _ => return Err(invalid()),
    };
    Ok((channel_id, action))
}

pub fn is_visiting(agent_id: &str) -> bool {
    agent_id.starts_with(ID_PREFIX)
}

pub fn written_by_visiting(entry: &Value) -> bool {
    entry.pointer("/author/id").and_then(Value::as_str).is_some_and(is_visiting)
}

fn hidden_character(character: char) -> bool {
    (character.is_control() && character != '\n' && character != '\t')
        || matches!(character, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2028}' | '\u{2029}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

pub fn marked(entry: &Value) -> Value {
    let mut shown = entry.clone();
    if written_by_visiting(entry) {
        shown["author"]["kind"] = json!("visitingAgent");
    }
    shown
}

pub fn clean_text(text: &str, limit: usize) -> String {
    let plain: String = text.chars().filter(|character| !hidden_character(*character)).collect();
    plain.trim().chars().take(limit).collect::<String>().trim_end().to_string()
}

pub fn without_pictures(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if character == '[' {
            out.truncate(out.trim_end_matches('!').len());
        }
        out.push(character);
    }
    out
}

pub fn clean_name(name: &str, limit: usize) -> String {
    let plain: String = name
        .chars()
        .filter(|character| !hidden_character(*character))
        .map(|character| if character.is_whitespace() { ' ' } else { character })
        .filter(|character| !matches!(character, '@' | '[' | ']' | '(' | ')' | '<' | '>' | '`' | '\\'))
        .collect();
    let words: Vec<&str> = plain.split(' ').filter(|word| !word.is_empty()).collect();
    words.join(" ").chars().take(limit).collect::<String>().trim_end().to_string()
}

fn path(host: &AgentHost) -> PathBuf {
    host.user_data().join(FILE)
}

fn now() -> i64 {
    codebot_db::schema::now_millis() as i64
}

fn load(host: &AgentHost) -> AgentResult<Book> {
    let failed = |error: String| AgentError::new(format!("The agents of other people did not load: {error}"));
    match std::fs::read(path(host)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| failed(error.to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Book::default()),
        Err(error) => Err(failed(error.to_string())),
    }
}

fn with_book<T>(host: &AgentHost, change: impl FnOnce(&mut Book) -> AgentResult<T>) -> AgentResult<T> {
    let mut held = host.channels().visiting.book.lock().unwrap_or_else(PoisonError::into_inner);
    let current = match held.take() {
        Some(book) => book,
        None => load(host)?,
    };
    let mut next = current.clone();
    let answer = change(&mut next);
    next.retain(|_, chat| *chat != Chat::default());
    if answer.is_err() || next == current {
        *held = Some(current);
        return answer;
    }
    match write_file(&path(host), &next) {
        Ok(()) => {
            *held = Some(next);
            answer
        }
        Err(error) => {
            *held = Some(current);
            Err(error)
        }
    }
}

fn live<T>(host: &AgentHost, agent_id: &str, read: impl FnOnce(&mut Live) -> T) -> T {
    let mut all = host.channels().visiting.live.lock().unwrap_or_else(PoisonError::into_inner);
    read(all.entry(agent_id.to_string()).or_default())
}

fn state_of(host: &AgentHost, chat: &Chat, agent: &Agent, now: i64) -> &'static str {
    let live = live(host, &agent.agent_id, |live| live.clone());
    if now - live.seen > SEEN_MS {
        return "offline";
    }
    if chat.asks.iter().any(|ask| ask.agent_id == agent.agent_id && ask.lease_until > now) {
        return "working";
    }
    match live.status.as_str() {
        "limit" => "limit",
        "paused" => "paused",
        _ if live.failed => "failed",
        _ => "ready",
    }
}

fn shown_agents(host: &AgentHost, chat: &Chat) -> Vec<Value> {
    let now = now();
    chat.agents
        .iter()
        .map(|agent| {
            let mut shown = json!({
                "agentId": agent.agent_id,
                "name": agent.name,
                "ownerMemberId": agent.owner_member_id,
                "ownerName": agent.owner_name,
                "state": state_of(host, chat, agent, now),
                "waiting": chat.asks.iter().filter(|ask| ask.agent_id == agent.agent_id).count(),
            });
            if let Some(look) = &agent.look {
                look.put(&mut shown);
            }
            if let Some(picture) = &agent.picture {
                shown["avatarUrl"] = json!(avatar_url(&agent.agent_id, &picture.version, &picture.mime_type));
            }
            shown
        })
        .collect()
}

fn picture_file(host: &AgentHost, agent_id: &str, picture: &Picture) -> PathBuf {
    let name = agent_id.strip_prefix(ID_PREFIX).unwrap_or(agent_id);
    host.user_data().join(PICTURES).join(format!("{name}-{}.{}", picture.version, avatar_file_extension(&picture.mime_type)))
}

/// Keeps the picture that the owner of a visiting agent sent, with the limits of every agent picture.
fn keep_picture(host: &AgentHost, channel_id: &str, agent_id: &str, sent: Option<SentPicture>) -> AgentResult<()> {
    let next = match sent {
        None => None,
        Some(sent) => {
            if sent.data.len() > PICTURE_TEXT_LIMIT || !is_uuid_v4(&sent.version) {
                return Ok(());
            }
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&sent.data) else { return Ok(()) };
            if !is_valid_avatar_image(&sent.mime_type, &bytes) {
                return Ok(());
            }
            Some((Picture { version: sent.version, mime_type: sent.mime_type }, bytes))
        }
    };
    with_book(host, |book| {
        let Some(agent) = book.get_mut(channel_id).and_then(|chat| chat.agents.iter_mut().find(|agent| agent.agent_id == agent_id)) else {
            return Ok(());
        };
        if let Some((picture, bytes)) = &next {
            let file = picture_file(host, agent_id, picture);
            let folder = host.user_data().join(PICTURES);
            std::fs::create_dir_all(folder)
                .and_then(|()| std::fs::write(file, bytes))
                .map_err(|error| AgentError::new(format!("The picture of an agent was not saved: {error}")))?;
        }
        let next = next.as_ref().map(|(picture, _)| picture.clone());
        if let Some(old) = std::mem::replace(&mut agent.picture, next.clone())
            && Some(&old) != next.as_ref()
        {
            let _ = std::fs::remove_file(picture_file(host, agent_id, &old));
        }
        Ok(())
    })
}

/// The picture file of a visiting agent, only for a person of a chat that the agent is in. `channel_id` narrows it
/// to one chat.
pub async fn picture(host: &Arc<AgentHost>, actor: &Value, agent_id: &str, channel_id: Option<&str>) -> Option<Value> {
    let viewer = viewer(host, actor).await;
    let (chat_id, picture) = with_book(host, |book| {
        Ok(book.iter().find_map(|(id, chat)| {
            let agent = chat.agents.iter().find(|agent| agent.agent_id == agent_id)?;
            Some((id.clone(), agent.picture.clone()?))
        }))
    })
    .ok()
    .flatten()?;
    if channel_id.is_some_and(|wanted| wanted != chat_id) {
        return None;
    }
    let channel = stored(host, &chat_id).await.ok().flatten()?;
    if people::access(&channel, &viewer.id) == Access::Denied {
        return None;
    }
    let path = picture_file(host, agent_id, &picture);
    Some(json!({ "path": path.to_string_lossy(), "mimeType": picture.mime_type, "version": picture.version }))
}

/// [`picture`] for the person at this computer.
pub async fn local_picture(host: &Arc<AgentHost>, agent_id: &str) -> Option<Value> {
    let actor = crate::identity::chat_actor(host, None, false).await.ok()?;
    picture(host, &actor, agent_id, None).await
}

fn former_looks(chat: &Chat) -> Vec<Value> {
    chat.former
        .iter()
        .map(|(agent_id, look)| {
            let mut shown = json!({ "agentId": agent_id });
            look.put(&mut shown);
            shown
        })
        .collect()
}

fn announce_changes(host: &Arc<AgentHost>, channel_id: &str) {
    let known = with_book(host, |book| Ok(book.get(channel_id).map(|chat| json!([chat.trusted, shown_agents(host, chat)]).to_string()))).ok().flatten();
    let changed = {
        let mut shown = host.channels().visiting.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let before = match &known {
            Some(known) => shown.insert(channel_id.to_string(), known.clone()),
            None => shown.remove(channel_id),
        };
        before != known
    };
    if !changed {
        return;
    }
    let id = channel_id.to_string();
    host.spawn(move |host| async move { host.emit(json!({ "type": "channel-people-changed", "channelId": id })); });
}

fn expire(host: &AgentHost, chat: &mut Chat, now: i64) {
    let mut failed = Vec::new();
    chat.asks.retain(|ask| {
        let gone = ask.lease_until <= now && ask.tries >= TRIES;
        if gone {
            failed.push(ask.agent_id.clone());
        }
        !gone && now - ask.created_at < EXPIRES_MS
    });
    for agent_id in failed {
        live(host, &agent_id, |live| live.failed = true);
    }
}

fn drop_agents(host: &AgentHost, chat: &mut Chat, gone: impl Fn(&Agent) -> bool) {
    let ids: HashSet<String> = chat.agents.iter().filter(|agent| gone(agent)).map(|agent| agent.agent_id.clone()).collect();
    let left = chat.agents.iter().filter(|agent| ids.contains(&agent.agent_id));
    chat.former.extend(left.filter_map(|agent| Some((agent.agent_id.clone(), agent.look.clone()?))));
    let extra = chat.former.len().saturating_sub(FORMER_LOOKS);
    chat.former.drain(..extra);
    for agent in chat.agents.iter().filter(|agent| ids.contains(&agent.agent_id)) {
        if let Some(picture) = &agent.picture {
            let _ = std::fs::remove_file(picture_file(host, &agent.agent_id, picture));
        }
    }
    chat.agents.retain(|agent| !ids.contains(&agent.agent_id));
    chat.asks.retain(|ask| !ids.contains(&ask.agent_id));
    host.channels().visiting.live.lock().unwrap_or_else(PoisonError::into_inner).retain(|id, _| !ids.contains(id));
}

fn gone() -> AgentError {
    AgentError::text("error.chat.visitingGone")
}

pub async fn act(host: &Arc<AgentHost>, actor: Value, channel_id: &str, action: Action) -> AgentResult<Value> {
    let viewer = viewer(host, &actor).await;
    let channel = stored(host, channel_id).await?.ok_or_else(|| AgentError::text("error.backend.channelNotFound"))?;
    if people::access(&channel, &viewer.id) == Access::Denied {
        return Err(AgentError::text("error.backend.channelNotFound"));
    }
    if action != Action::List && !people::is_people_chat(&channel) {
        return Err(AgentError::text("error.chat.visitingGroup"));
    }
    let mut extra = json!({});
    match action {
        Action::List => {}
        Action::Trust { member_id, may_bring } => {
            if !viewer.owner {
                return Err(AgentError::text("error.chat.visitingOwner"));
            }
            if may_bring && (!people::is_person(&channel, &member_id) || member_id == viewer.id) {
                return Err(AgentError::text("error.chat.notInChat"));
            }
            with_book(host, |book| {
                let chat = book.entry(channel_id.to_string()).or_default();
                chat.trusted.retain(|id| *id != member_id);
                if may_bring {
                    chat.trusted.push(member_id.clone());
                } else {
                    drop_agents(host, chat, |agent| agent.owner_member_id == member_id);
                }
                Ok(())
            })?;
        }
        Action::Add { name, look, picture } => {
            let agent_id = add(host, &channel, &viewer.id, field(&actor, "name"), &name, look)?;
            if let Some(picture) = picture {
                keep_picture(host, channel_id, &agent_id, Some(picture))?;
            }
            extra["agentId"] = json!(agent_id);
        }
        Action::Remove { agent_id } => with_book(host, |book| {
            let chat = book.get_mut(channel_id).ok_or_else(gone)?;
            let agent = chat.agents.iter().find(|agent| agent.agent_id == agent_id).ok_or_else(gone)?;
            if agent.owner_member_id != viewer.id && !viewer.admin {
                return Err(AgentError::text("error.chat.visitingRemove"));
            }
            drop_agents(host, chat, |agent| agent.agent_id == agent_id);
            Ok(())
        })?,
        Action::Work { agent_id, status, look, picture } => {
            if owns(host, channel_id, &agent_id, &viewer.id)? {
                if let Some(picture) = picture {
                    keep_picture(host, channel_id, &agent_id, picture)?;
                }
                if let Some(look) = look {
                    with_book(host, |book| {
                        if let Some(agent) = book.get_mut(channel_id).and_then(|chat| chat.agents.iter_mut().find(|agent| agent.agent_id == agent_id)) {
                            agent.look = Some(look);
                        }
                        Ok(())
                    })?;
                }
                let ask = work(host, &channel, &agent_id, &status).await?;
                if let Some(ask) = ask {
                    extra["ask"] = ask;
                }
            }
        }
        Action::Answer { agent_id, ask_id, text } => {
            if owns(host, channel_id, &agent_id, &viewer.id)? {
                answer(host, channel_id, &agent_id, &ask_id, text).await?;
            }
        }
    }
    announce_changes(host, channel_id);
    let mut shown = with_book(host, |book| {
        let empty = Chat::default();
        let chat = book.get(channel_id).unwrap_or(&empty);
        Ok(json!({
            "mayBring": chat.trusted.contains(&viewer.id),
            "canTrust": viewer.owner,
            "trusted": if viewer.owner { chat.trusted.clone() } else { Vec::new() },
            "agents": shown_agents(host, chat),
            "former": former_looks(chat),
            "pictures": true,
        }))
    })?;
    if let (Some(shown), Some(extra)) = (shown.as_object_mut(), extra.as_object()) {
        shown.extend(extra.clone());
    }
    Ok(shown)
}

fn owns(host: &AgentHost, channel_id: &str, agent_id: &str, member_id: &str) -> AgentResult<bool> {
    with_book(host, |book| {
        Ok(book.get(channel_id).is_some_and(|chat| chat.agents.iter().any(|agent| agent.agent_id == agent_id && agent.owner_member_id == member_id)))
    })
}

fn add(host: &Arc<AgentHost>, channel: &Value, member_id: &str, member_name: &str, name: &str, look: Option<Look>) -> AgentResult<String> {
    let channel_id = field(channel, "id");
    if channel["archived"] == true {
        return Err(AgentError::text("error.backend.channelArchived"));
    }
    let name = clean_name(name, NAME_LIMIT);
    let owner_name = clean_name(member_name, OWNER_NAME_LIMIT);
    if name.is_empty() {
        return Err(AgentError::text("error.chat.visitingName"));
    }
    let same = |other: &str| other.trim().to_lowercase() == name.to_lowercase();
    let local = super::hooks(host).agents();
    if name.to_lowercase() == "everyone" || local.iter().any(|agent| same(agent["name"].as_str().unwrap_or_default())) {
        return Err(AgentError::text("error.chat.visitingNameTaken"));
    }
    let agent_id = format!("{ID_PREFIX}{}", uuid::Uuid::new_v4());
    with_book(host, |book| {
        let chat = book.entry(channel_id.to_string()).or_default();
        if !chat.trusted.iter().any(|id| id == member_id) {
            return Err(AgentError::text("error.chat.visitingNotTrusted"));
        }
        if chat.agents.iter().any(|agent| same(&agent.name)) {
            return Err(AgentError::text("error.chat.visitingNameTaken"));
        }
        if chat.agents.len() >= AGENTS_OF_CHAT || chat.agents.iter().filter(|agent| agent.owner_member_id == member_id).count() >= AGENTS_OF_PERSON {
            return Err(AgentError::text("error.chat.visitingLimit"));
        }
        chat.agents.push(Agent { agent_id: agent_id.clone(), name: name.clone(), owner_member_id: member_id.to_string(), owner_name, look, picture: None });
        Ok(())
    })?;
    live(host, &agent_id, |live| {
        live.seen = now();
        live.status = "ready".into();
    });
    Ok(agent_id)
}

async fn work(host: &Arc<AgentHost>, channel: &Value, agent_id: &str, status: &str) -> AgentResult<Option<Value>> {
    let channel_id = field(channel, "id");
    let time = now();
    live(host, agent_id, |live| {
        live.seen = time;
        live.status = status.to_string();
    });
    if status != "ready" || channel["archived"] == true {
        return Ok(None);
    }
    let taken = with_book(host, |book| {
        let Some(chat) = book.get_mut(channel_id) else { return Ok(None) };
        expire(host, chat, time);
        if chat.asks.iter().any(|ask| ask.agent_id == agent_id && ask.lease_until > time) {
            return Ok(None);
        }
        let Some(ask) = chat.asks.iter_mut().find(|ask| ask.agent_id == agent_id) else { return Ok(None) };
        ask.lease_until = time + LEASE_MS;
        ask.tries += 1;
        let ask = ask.clone();
        let agent = chat.agents.iter().find(|agent| agent.agent_id == agent_id).cloned();
        let others: Vec<String> = chat.agents.iter().filter(|agent| agent.agent_id != agent_id).map(|agent| agent.name.clone()).collect();
        Ok(agent.map(|agent| (ask, agent, others)))
    })?;
    let Some((ask, agent, others)) = taken else { return Ok(None) };
    let package = {
        let (channel, ask) = (channel.clone(), ask.clone());
        host.run(move |host| async move { package(&host, &channel, &agent, &ask, &others) }).await??
    };
    if package.is_none() {
        with_book(host, |book| {
            if let Some(chat) = book.get_mut(channel_id) {
                chat.asks.retain(|kept| kept.ask_id != ask.ask_id);
            }
            Ok(())
        })?;
    } else {
        live(host, agent_id, |live| live.failed = false);
    }
    Ok(package)
}

fn package(host: &AgentHost, channel: &Value, agent: &Agent, ask: &Ask, others: &[String]) -> AgentResult<Option<Value>> {
    let channels = store(host);
    let channel_id = field(channel, "id");
    let Some(since) = people::access(channel, &agent.owner_member_id).since() else { return Ok(None) };
    let Some(question) = channels.message(channel_id, &ask.message_id)? else { return Ok(None) };
    let sequence = question["sequence"].as_i64().unwrap_or(0);
    let question = clean_text(question.pointer("/message/text").and_then(Value::as_str).unwrap_or_default(), QUESTION_LIMIT);
    if sequence < since || question.is_empty() {
        return Ok(None);
    }
    let messages: Vec<Value> = channels
        .messages_since(channel_id, Some(sequence), Some(CONTEXT_MESSAGES), since)?
        .iter()
        .filter(|entry| entry["sequence"].as_i64().unwrap_or(0) >= since && entry["author"]["kind"] != "coordinator" && matches!(entry["message"]["itemType"].as_str(), None | Some("final_answer")))
        .filter_map(|entry| {
            let text = clean_text(entry.pointer("/message/text").and_then(Value::as_str).unwrap_or_default(), CONTEXT_TEXT_LIMIT);
            let kind = if entry["author"]["kind"] == "member" { "person" } else { "agent" };
            (!text.is_empty()).then(|| json!({ "author": entry["author"]["name"], "kind": kind, "text": text }))
        })
        .collect();
    Ok(Some(json!({
        "askId": ask.ask_id,
        "question": question,
        "askedBy": ask.asked_by,
        "chatName": clean_name(field(channel, "name"), 120),
        "messages": messages,
        "others": others,
    })))
}

async fn answer(host: &Arc<AgentHost>, channel_id: &str, agent_id: &str, ask_id: &str, text: Option<String>) -> AgentResult<()> {
    let time = now();
    live(host, agent_id, |live| live.seen = time);
    let found = with_book(host, |book| {
        let Some(chat) = book.get_mut(channel_id) else { return Ok(None) };
        let Some(at) = chat.asks.iter().position(|ask| ask.ask_id == ask_id && ask.agent_id == agent_id && ask.lease_until > time) else { return Ok(None) };
        let ask = chat.asks.remove(at);
        Ok(chat.agents.iter().find(|agent| agent.agent_id == agent_id).cloned().map(|agent| (ask, agent)))
    })?;
    let Some((ask, agent)) = found else { return Ok(()) };
    let text = without_pictures(&clean_text(&host.parts().redactor().redact_post_text(text.as_deref().unwrap_or_default()), ANSWER_LIMIT));
    if text.is_empty() {
        live(host, agent_id, |live| live.failed = true);
        return Ok(());
    }
    let author = json!({ "kind": "agent", "id": agent.agent_id, "name": byline(&agent.name, &agent.owner_name) });
    let id = channel_id.to_string();
    let posted = super::commands::serialize(host, channel_id, move |host| async move {
        let channels = store(&host);
        if !channels.exists(&id)? {
            return Ok(());
        }
        let channel = channels.channel(&id)?;
        if channel["archived"] == true || !people::is_person(&channel, &agent.owner_member_id) || !owns(&host, &id, &agent.agent_id, &agent.owner_member_id)? {
            return Ok(());
        }
        let mut entry = super::commands::message(&host, &id, None, author.clone(), &text, None, None);
        entry["message"]["author"] = json!("assistant");
        entry["message"]["replyToMessageId"] = json!(ask.message_id);
        let message_id = field(&entry, "id").to_string();
        channels.update(&channel, ChannelChange { messages: vec![entry], ..ChannelChange::default() }, Some(&format!("visiting:{}", ask.ask_id)))?;
        super::commands::publish(&host, &id)?;
        people::publish_message_push(&host, &channel, &author, &message_id, &text, &[]);
        if ask.chain < CHAIN_LIMIT {
            let next = named(&host, &channel, &text, None).into_iter().find(|other| *other != agent.agent_id);
            create(&host, &id, next.into_iter().collect(), &message_id, field(&author, "name"), ask.chain + 1)?;
        }
        Ok(())
    })
    .await;
    if let Err(error) = posted {
        live(host, agent_id, |live| live.failed = true);
        tracing::warn!(error = %error.message, "The answer of another person's agent was not stored.");
    }
    Ok(())
}

pub fn byline(name: &str, owner: &str) -> String {
    if owner.is_empty() { name.to_string() } else { text_with("status.agent.visitingByline", &[("agent", Param::Text(name)), ("owner", Param::Text(owner))]) }
}

pub fn named(host: &AgentHost, channel: &Value, text: &str, recipient: Option<&str>) -> Vec<String> {
    let chat = with_book(host, |book| Ok(book.get(field(channel, "id")).cloned())).ok().flatten();
    let Some(chat) = chat.filter(|chat| !chat.agents.is_empty()) else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    let mut add = |id: String| {
        if out.len() < NAMED_LIMIT && !out.contains(&id) && chat.agents.iter().any(|agent| agent.agent_id == id) {
            out.push(id);
        }
    };
    if let Some(recipient) = recipient {
        add(recipient.to_string());
    }
    let (mentions, everyone, end) = super::builders::leading_address(text);
    if mentions.is_empty() && !everyone {
        let eligible = super::commands::eligible_members(host, channel);
        let mut members = super::builders::member_names(host, &eligible);
        members.extend(chat.agents.iter().map(|agent| (agent.agent_id.clone(), agent.name.clone())));
        super::builders::typed_names(&members, &super::builders::slice_from(text, end)).into_iter().for_each(&mut add);
    }
    mentions.into_iter().map(|mention| mention.id).for_each(&mut add);
    chat.agents.iter().filter(|agent| text.contains(&format!("](agent:{})", agent.agent_id))).for_each(|agent| add(agent.agent_id.clone()));
    out
}

pub fn roster(host: &AgentHost, channel_id: &str) -> Vec<Value> {
    let chat = with_book(host, |book| Ok(book.get(channel_id).cloned())).ok().flatten().unwrap_or_default();
    let now = now();
    chat.agents
        .iter()
        .map(|agent| json!({ "name": agent.name, "owner": agent.owner_name, "state": state_of(host, &chat, agent, now) }))
        .collect()
}

pub fn names(host: &AgentHost) -> Vec<(String, String)> {
    with_book(host, |book| Ok(book.values().flat_map(|chat| &chat.agents).map(|agent| (agent.agent_id.clone(), agent.name.clone())).collect())).unwrap_or_default()
}

fn addressed_at_line_start(host: &AgentHost, channel: &Value, chat: &Chat, text: &str) -> Vec<String> {
    let mut members = super::builders::member_names(host, &super::commands::eligible_members(host, channel));
    members.extend(chat.agents.iter().map(|agent| (agent.agent_id.clone(), agent.name.clone())));
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim_start) {
        let (mentions, _, end) = super::builders::leading_address(line);
        let typed = super::builders::typed_names(&members, &super::builders::slice_from(line, end));
        for id in mentions.into_iter().map(|mention| mention.id).chain(typed) {
            if out.len() < NAMED_LIMIT && !out.contains(&id) && chat.agents.iter().any(|agent| agent.agent_id == id) {
                out.push(id);
            }
        }
    }
    out
}

pub fn asked_by_agent_turn(host: &Arc<AgentHost>, channel_id: &str, agent_id: &str, turn_id: &str) -> AgentResult<()> {
    let Some(chat) = with_book(host, |book| Ok(book.get(channel_id).cloned()))?.filter(|chat| !chat.agents.is_empty()) else { return Ok(()) };
    let channels = store(host);
    let channel = channels.channel(channel_id)?;
    if channel["archived"] == true || !people::is_people_chat(&channel) {
        return Ok(());
    }
    for entry in channels.messages(channel_id, None, Some(CONTEXT_MESSAGES))? {
        if entry["author"]["kind"] != "agent"
            || entry["author"]["id"] != agent_id
            || entry["message"]["turnId"] != turn_id
            || entry["message"]["itemType"] == "commentary"
            || entry["superseded"] == true
            || !super::packet::answers_turn(&entry)
        {
            continue;
        }
        let asked = addressed_at_line_start(host, &channel, &chat, field(&entry["message"], "text"));
        create(host, channel_id, asked, field(&entry, "id"), field(&entry["author"], "name"), 1)?;
    }
    Ok(())
}

pub fn asked(host: &Arc<AgentHost>, channel_id: &str, agents: Vec<String>, message_id: &str, asked_by: &str) {
    if let Err(error) = create(host, channel_id, agents, message_id, asked_by, 0) {
        tracing::warn!(error = %error.message, "A question for another person's agent was not kept.");
    }
}

fn create(host: &Arc<AgentHost>, channel_id: &str, agents: Vec<String>, message_id: &str, asked_by: &str, chain: u32) -> AgentResult<()> {
    if agents.is_empty() {
        return Ok(());
    }
    let time = now();
    with_book(host, |book| {
        let Some(chat) = book.get_mut(channel_id) else { return Ok(()) };
        expire(host, chat, time);
        for agent_id in agents {
            let waiting = chat.asks.iter().filter(|ask| ask.agent_id == agent_id).count();
            if chat.asks.iter().any(|ask| ask.agent_id == agent_id && ask.message_id == message_id) || waiting >= WAITING_OF_AGENT || chat.asks.len() >= WAITING_OF_CHAT {
                continue;
            }
            chat.asks.push(Ask {
                ask_id: uuid::Uuid::new_v4().to_string(),
                agent_id,
                message_id: message_id.to_string(),
                asked_by: clean_name(asked_by, OWNER_NAME_LIMIT + NAME_LIMIT),
                chain,
                created_at: time,
                lease_until: 0,
                tries: 0,
            });
        }
        Ok(())
    })?;
    announce_changes(host, channel_id);
    Ok(())
}

pub fn people_left(host: &Arc<AgentHost>, channel_id: &str, removed: &[String]) {
    if removed.is_empty() {
        return;
    }
    let cleaned = with_book(host, |book| {
        if let Some(chat) = book.get_mut(channel_id) {
            chat.trusted.retain(|id| !removed.contains(id));
            drop_agents(host, chat, |agent| removed.contains(&agent.owner_member_id));
        }
        Ok(())
    });
    if let Err(error) = cleaned {
        tracing::warn!(error = %error.message, "The agents of a person who left a chat were not removed.");
    }
    announce_changes(host, channel_id);
}

pub fn chat_deleted(host: &Arc<AgentHost>, channel_id: &str) {
    let cleaned = with_book(host, |book| {
        if let Some(chat) = book.get_mut(channel_id) {
            drop_agents(host, chat, |_| true);
        }
        book.remove(channel_id);
        Ok(())
    });
    if let Err(error) = cleaned {
        tracing::warn!(error = %error.message, "The agents of the people of a deleted chat were not removed.");
    }
}

pub fn watch(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SWEEP).await;
            let Some(host) = weak.upgrade() else { return };
            sweep(&host);
        }
    });
}

fn sweep(host: &Arc<AgentHost>) {
    if !path(host).exists() {
        return;
    }
    let time = now();
    let ids = with_book(host, |book| {
        for chat in book.values_mut() {
            expire(host, chat, time);
        }
        Ok(book.keys().cloned().collect::<Vec<_>>())
    });
    for channel_id in ids.unwrap_or_default() {
        announce_changes(host, &channel_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_and_a_text_lose_what_could_fool_a_reader() {
        assert_eq!(clean_name("  No\u{202e}va\n@Max  [x](y) ", NAME_LIMIT), "Nova Max xy");
        assert_eq!(clean_name("\u{200b}\u{feff}@", NAME_LIMIT), "");
        assert_eq!(clean_name(&"n".repeat(90), NAME_LIMIT).len(), NAME_LIMIT);
        assert_eq!(clean_text("a\u{0}b\u{202e}\n\tc ", 100), "ab\n\tc");
        assert_eq!(without_pictures(&clean_text("see !!\u{200b}![a](https://spy.example/x.png) or ![b][c]!", 100)), "see [a](https://spy.example/x.png) or [b][c]!");
        assert_eq!(clean_text(&"x".repeat(9_000), ANSWER_LIMIT).len(), ANSWER_LIMIT);
    }

    #[test]
    fn only_the_known_requests_pass() {
        let (channel, action) = parse(&json!({ "channelId": "c", "action": "answer", "agentId": "visiting:a", "askId": "q", "text": "hi" })).unwrap();
        assert_eq!((channel.as_str(), action.wire("c")["text"].as_str()), ("c", Some("hi")));
        for bad in [
            json!({ "channelId": "c", "action": "run" }),
            json!({ "channelId": "c", "action": "trust", "memberId": "m" }),
            json!({ "channelId": "c", "action": "work", "agentId": "a", "status": "anything" }),
            json!({ "action": "list" }),
            json!({ "channelId": "c", "action": "answer", "agentId": "a", "askId": "q", "text": 1 }),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }
}
