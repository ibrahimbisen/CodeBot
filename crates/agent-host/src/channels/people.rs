//! Group chats (`plans/020-group-chat.md`): the people of a channel, who may read it, and from which sequence.
//!
//! A channel with `people` is a chat of people. Only the people in the list read it: the server owner and the admins
//! do not, unless they are in the list. A person reads from `since` (the first sequence they may read; `"start"` is
//! 0). A channel without `people` is a channel as before: everyone who sees one of its agents reads it, and the
//! functions here answer [`Access::Everyone`].
//!
//! The actors `agent:...` and `routine:...` are the agents and routines of the chat itself; they are not people and
//! have no cut.
use super::contract::is_identifier;
use super::store::store;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// `CHANNEL_PEOPLE_LIMIT`.
pub const PEOPLE_LIMIT: usize = 200;
/// `CHANNEL_MENTION_LIMIT`.
pub const MENTION_LIMIT: usize = 50;
/// `GROUP_CHAT_TYPING_TIMEOUT_MS`.
pub const TYPING_TIMEOUT: Duration = Duration::from_millis(5_000);

/// What a member may read in a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// The channel has no people: the rules of a channel with agents.
    Everyone,
    /// A person of the chat; they read the messages with `sequence >= since` (0: all).
    Since(i64),
    /// Not a person of the chat.
    Denied,
}

impl Access {
    /// The first sequence that may be read, or `None` when nothing may be read.
    pub fn since(self) -> Option<i64> {
        match self {
            Access::Everyone => Some(0),
            Access::Since(since) => Some(since),
            Access::Denied => None,
        }
    }
}

/// An actor that is the chat's own agent or routine, not a person.
pub fn is_internal_actor(member_id: &str) -> bool {
    member_id.starts_with("agent:") || member_id.starts_with("routine:")
}

/// The `people` of a stored channel (empty for a channel as before).
pub fn people(channel: &Value) -> &[Value] {
    channel.get("people").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// The channel has people.
pub fn is_people_chat(channel: &Value) -> bool {
    !people(channel).is_empty()
}

/// Messages between people start no agent (`talk` is not `"agents"`).
pub fn people_mode(channel: &Value) -> bool {
    is_people_chat(channel) && channel.get("talk").and_then(Value::as_str) != Some("agents")
}

/// The member ids of the people.
pub fn person_ids(channel: &Value) -> Vec<String> {
    people(channel).iter().filter_map(|person| person["memberId"].as_str().map(str::to_string)).collect()
}

/// `since` of a stored person: `"start"` and a missing value are 0.
pub fn since_of(person: &Value) -> i64 {
    person.get("since").and_then(Value::as_i64).unwrap_or(0).max(0)
}

/// What `member_id` may read in the channel.
pub fn access(channel: &Value, member_id: &str) -> Access {
    let list = people(channel);
    if list.is_empty() || is_internal_actor(member_id) {
        return Access::Everyone;
    }
    match list.iter().find(|person| person["memberId"].as_str() == Some(member_id)) {
        Some(person) => Access::Since(since_of(person)),
        None => Access::Denied,
    }
}

/// The id of the person at this app in the chat: the first of `ids` that the chat names, else the first of `ids`
/// (the id that the app would use for a new chat). `ids` come from `identity::local_person_ids`.
pub fn resolve(channel: &Value, ids: &[String]) -> String {
    let list = people(channel);
    ids.iter()
        .find(|id| list.iter().any(|person| person["memberId"].as_str() == Some(id.as_str())))
        .or_else(|| ids.first())
        .cloned()
        .unwrap_or_default()
}

/// The thread belongs to a chat of people that the person at this app is not in (no notice, no text for them).
/// When the ids of the person are not known, the chat stays hidden.
pub async fn hidden_from_local(host: &Arc<AgentHost>, thread_id: &str) -> bool {
    let store = store(host);
    let Some(channel) = store.channel_for_thread(thread_id).ok().flatten().and_then(|id| store.channel(&id).ok()) else {
        return false;
    };
    if people(&channel).is_empty() {
        return false;
    }
    match crate::identity::local_person_ids(host).await {
        Ok(ids) => access_any(&channel, &ids) == Access::Denied,
        Err(_) => true,
    }
}

/// What a person with several ids may read: the best access of any of their ids.
pub fn access_any(channel: &Value, ids: &[String]) -> Access {
    let id = resolve(channel, ids);
    access(channel, &id)
}

/// The first sequence that `member_id` may read, or `error.backend.channelNotFound` (a chat that is not theirs does not
/// exist for them).
pub fn require_reader(channel: &Value, member_id: &str) -> AgentResult<i64> {
    access(channel, member_id).since().ok_or_else(|| AgentError::text("error.backend.channelNotFound"))
}

/// The person is in the chat (not an agent actor).
pub fn is_person(channel: &Value, member_id: &str) -> bool {
    people(channel).iter().any(|person| person["memberId"].as_str() == Some(member_id))
}

/// `isChannelPeople(value)` (and, when `stored`, every person has `since`).
pub fn is_people(value: Option<&Value>, stored: bool) -> bool {
    let Some(items) = value.and_then(Value::as_array) else { return false };
    if items.len() > PEOPLE_LIMIT {
        return false;
    }
    let mut seen = HashSet::new();
    items.iter().all(|person| {
        let Some(object) = person.as_object() else { return false };
        let since = object.get("since");
        let since_ok = match since {
            None => !stored,
            Some(Value::String(text)) => text == "start",
            Some(number) => super::contract::is_sequence(Some(number)),
        };
        is_identifier(object.get("memberId"))
            && since_ok
            && object.keys().all(|key| key == "memberId" || key == "since")
            && seen.insert(object["memberId"].as_str().unwrap_or_default())
    })
}

/// The `people` that a save stores: the people already in the chat keep their `since`; a new person starts at
/// `next_sequence`, or at the start when the draft says `"start"` ("Show earlier messages"). When the chat is new or
/// becomes a chat of people, `actor` is a person (reading from the start).
pub fn next_people(existing: Option<&Value>, draft: &Value, next_sequence: i64, actor: &str) -> AgentResult<Vec<Value>> {
    let items = draft.as_array().cloned().unwrap_or_default();
    if items.len() > PEOPLE_LIMIT {
        return Err(AgentError::new(crate::texts::text_with(
            "error.chat.peopleLimit",
            &[("limit", crate::texts::Param::Number(PEOPLE_LIMIT as f64))],
        )));
    }
    let before = existing.map(people).unwrap_or(&[]);
    let shown_from = before.iter().find(|person| person["memberId"].as_str() == Some(actor)).map_or(0, since_of);
    let earlier = if shown_from > 0 { json!(shown_from) } else { json!("start") };
    if items.is_empty() && !before.is_empty() {
        return Err(AgentError::text("error.chat.peopleEmpty"));
    }
    let mut out: Vec<Value> = Vec::with_capacity(items.len() + 1);
    for person in &items {
        let id = person["memberId"].as_str().unwrap_or_default();
        let kept = before.iter().find(|stored| stored["memberId"].as_str() == Some(id));
        let since = match kept {
            Some(stored) => stored.get("since").cloned().unwrap_or_else(|| json!("start")),
            None if person.get("since") == Some(&json!("start")) => earlier.clone(),
            None => json!(next_sequence),
        };
        out.push(json!({ "memberId": id, "since": since }));
    }
    // A chat of agents becomes a chat of people: the person who does it read it all before, so they keep reading all
    // of it, listed or not. They never lock themselves out.
    if before.is_empty() && !is_internal_actor(actor) {
        match out.iter_mut().find(|person| person["memberId"].as_str() == Some(actor)) {
            Some(person) => person["since"] = json!("start"),
            None => out.insert(0, json!({ "memberId": actor, "since": "start" })),
        }
    }
    Ok(out)
}

/// The member ids in `after` that are not in `before`, and the ones in `before` that are not in `after`.
pub fn changes(before: &[Value], after: &[Value]) -> (Vec<String>, Vec<String>) {
    let ids = |list: &[Value]| -> Vec<String> { list.iter().filter_map(|person| person["memberId"].as_str().map(str::to_string)).collect() };
    let (old, new) = (ids(before), ids(after));
    let added = new.iter().filter(|id| !old.contains(id)).cloned().collect();
    let removed = old.iter().filter(|id| !new.contains(id)).cloned().collect();
    (added, removed)
}

/// `talk` of a save: the draft's, else the stored one, else `"people"` for a chat with people.
pub fn next_talk(existing: Option<&Value>, draft: &Value) -> Option<Value> {
    draft.get("talk").cloned().or_else(|| existing.and_then(|channel| channel.get("talk").cloned())).or_else(|| {
        draft.get("people").and_then(Value::as_array).filter(|list| !list.is_empty()).map(|_| json!("people"))
    })
}

/// The mentioned people of a send: each must be a person of the chat.
pub fn mentioned(channel: &Value, command: &Value) -> AgentResult<Vec<String>> {
    let ids: Vec<String> = command["mentionMemberIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    if ids.iter().any(|id| !is_person(channel, id)) {
        return Err(AgentError::text("error.chat.mentionUnknown"));
    }
    Ok(ids)
}

pub fn keep_mentions(entry: &mut Value, command: &Value) {
    if let Some(ids) = command.get("mentionMemberIds").filter(|ids| ids.as_array().is_some_and(|ids| !ids.is_empty())) {
        entry["mentions"] = ids.clone();
    }
}

pub fn mentions_reader(entry: &Value, member_id: &str) -> bool {
    entry.get("mentions").and_then(Value::as_array).is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(member_id)))
}

/// A channel for `member_id`: the stored value, or `error.backend.channelNotFound` when they may not read it.
pub fn readable(host: &AgentHost, channel_id: &str, member_id: &str) -> AgentResult<(Value, i64)> {
    let channel = store(host).channel(channel_id)?;
    let since = require_reader(&channel, member_id)?;
    Ok((channel, since))
}

/// `true` when the member may read the channel; a channel that does not exist is readable (the caller reports it).
pub fn may_read(host: &AgentHost, channel_id: &str, member_id: &str) -> AgentResult<bool> {
    let channels = store(host);
    if !channels.exists(channel_id)? {
        return Ok(true);
    }
    Ok(access(&channels.channel(channel_id)?, member_id) != Access::Denied)
}

/// The event name of the typing of one person, and the timers of the people who type (5 s).
#[derive(Default)]
pub struct TypingState {
    turns: Mutex<std::collections::HashMap<(String, String), u64>>,
}

impl TypingState {
    fn bump(&self, channel_id: &str, member_id: &str) -> u64 {
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        let turn = turns.entry((channel_id.to_string(), member_id.to_string())).or_insert(0);
        *turn += 1;
        *turn
    }

    fn expire(&self, channel_id: &str, member_id: &str, turn: u64) -> bool {
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (channel_id.to_string(), member_id.to_string());
        if turns.get(&key) == Some(&turn) {
            turns.remove(&key);
            return true;
        }
        false
    }

    fn typing(&self, channel_id: &str, member_id: &str) -> bool {
        self.turns.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&(channel_id.to_string(), member_id.to_string()))
    }

    /// The person stops typing now (their access ended, or they sent the message).
    pub fn clear(&self, channel_id: &str, member_id: &str) -> bool {
        self.turns.lock().unwrap_or_else(PoisonError::into_inner).remove(&(channel_id.to_string(), member_id.to_string())).is_some()
    }
}

fn typing_event(channel_id: &str, member_id: &str, typing: bool) -> Value {
    json!({ "type": "channel-typing", "channelId": channel_id, "memberId": member_id, "typing": typing })
}

/// `POST /v1/channels/typing`: a person of the chat types (or stops). The event goes to the people of the chat (the
/// Team API sends it only to them); it ends by itself after 5 s.
pub fn set_typing(host: &Arc<AgentHost>, channel_id: &str, member_id: &str, typing: bool) -> AgentResult<()> {
    let (channel, _) = readable(host, channel_id, member_id)?;
    if !is_person(&channel, member_id) {
        return Err(AgentError::text("error.chat.notInChat"));
    }
    let state = &host.channels().typing;
    if !typing {
        if state.clear(channel_id, member_id) {
            host.emit(typing_event(channel_id, member_id, false));
        }
        return Ok(());
    }
    let turn = state.bump(channel_id, member_id);
    host.emit(typing_event(channel_id, member_id, true));
    let (weak, channel_id, member_id) = (Arc::downgrade(host), channel_id.to_string(), member_id.to_string());
    host.spawn(move |_| async move {
        tokio::time::sleep(TYPING_TIMEOUT).await;
        let Some(host) = weak.upgrade() else { return };
        if host.channels().typing.expire(&channel_id, &member_id, turn) {
            host.emit(typing_event(&channel_id, &member_id, false));
        }
    });
    Ok(())
}

/// The person sent a message: their typing ends.
pub fn typing_ends(host: &Arc<AgentHost>, channel_id: &str, member_id: &str) {
    if host.channels().typing.clear(channel_id, member_id) {
        host.emit(typing_event(channel_id, member_id, false));
    }
}

/// Whether the person types now (for tests).
pub fn is_typing(host: &AgentHost, channel_id: &str, member_id: &str) -> bool {
    host.channels().typing.typing(channel_id, member_id)
}

/// The message of a person (the author is a member) in the channel.
pub fn written_by(entry: &Value, member_id: &str) -> bool {
    entry["author"]["kind"] == "member" && entry["author"]["id"].as_str() == Some(member_id)
}

/// The service event that gives the push service a new message of a chat of people. It is not an event of the windows
/// or of the Team API: only the push service takes it, so the text goes to nobody else.
pub const CHAT_PUSH_EVENT: &str = "chat-message-push";

/// `GROUP_CHAT_PUSH_KIND`: the kind of the sealed push of a message of a chat of people.
pub const CHAT_PUSH_KIND: &str = "chat-message";

/// The push of a message of a person: the people of the chat (not the sender) who are away get "name: preview".
pub fn publish_message_push(host: &AgentHost, channel: &Value, actor: &Value, message_id: &str, text: &str, mentions: &[String]) {
    let payload = json!({
        "channelId": channel["id"],
        "channelName": channel["name"],
        "messageId": message_id,
        "senderId": actor["id"],
        "senderName": actor["name"],
        "text": text,
        "people": person_ids(channel),
        "mentions": mentions,
    });
    host.services().agent_events().publish(CHAT_PUSH_EVENT, &json!([payload]));
}

/// `POST /v1/channels/people/set` and the desktop's `agent:channels:set-people`: the whole list of people (and
/// `talk`) of a chat, on the revision that the caller read. A stale revision is `error.chat.peopleStale`.
pub async fn set_people(host: &Arc<AgentHost>, actor: Value, channel_id: &str, revision: i64, list: Value, talk: Option<Value>) -> AgentResult<Value> {
    let id = channel_id.to_string();
    super::commands::serialize(host, channel_id, move |host| async move {
        let channels = store(&host);
        let channel = channels.channel(&id)?;
        let actor_id = actor["id"].as_str().unwrap_or_default().to_string();
        require_reader(&channel, &actor_id)?;
        if channel["revision"].as_i64().unwrap_or(0) != revision {
            return Err(AgentError::text("error.chat.peopleStale"));
        }
        if !is_people(Some(&list), false) {
            return Err(AgentError::invalid("Provide a valid chat and people list."));
        }
        let next = next_people(Some(&channel), &list, channels.stored_sequence(&id)? + 1, &actor_id)?;
        let (added, removed) = changes(people(&channel), &next);
        end_agent_memory(&host, &channel, &next).await?;
        let mut updated = channel.clone();
        updated["people"] = Value::Array(next);
        let mut candidate = json!({ "people": updated["people"] });
        if let Some(talk) = talk {
            candidate["talk"] = talk;
        }
        if let Some(talk) = next_talk(Some(&channel), &candidate) {
            updated["talk"] = talk;
        }
        let operation = format!("people:{actor_id}:{}", channels.uuid());
        let result = channels.update(&updated, super::writes::ChannelChange::default(), Some(&operation))?;
        super::commands::publish(&host, &id)?;
        super::apply::people_changed(&host, &result, &added, &removed, &actor).await?;
        Ok(json!({ "channelId": id, "revision": result["revision"] }))
    })
    .await
}

pub async fn drop_person(host: &Arc<AgentHost>, actor: Value, channel_id: &str, member_id: &str) -> AgentResult<()> {
    change_people(host, actor, channel_id, member_id, None).await
}

pub async fn replace_person(host: &Arc<AgentHost>, actor: Value, channel_id: &str, member_id: &str, by: &str) -> AgentResult<()> {
    change_people(host, actor, channel_id, member_id, Some(by)).await
}

async fn change_people(host: &Arc<AgentHost>, actor: Value, channel_id: &str, member_id: &str, by: Option<&str>) -> AgentResult<()> {
    let (id, member, by) = (channel_id.to_string(), member_id.to_string(), by.map(str::to_string));
    super::commands::serialize(host, channel_id, move |host| async move {
        let channels = store(&host);
        let channel = channels.channel(&id)?;
        let before = people(&channel).to_vec();
        let Some(since) = before.iter().find(|person| person["memberId"].as_str() == Some(member.as_str())).map(|person| person["since"].clone()) else {
            return Ok(());
        };
        let mut next: Vec<Value> = before.iter().filter(|person| person["memberId"].as_str() != Some(member.as_str())).cloned().collect();
        if let Some(by) = by.filter(|by| !next.iter().any(|person| person["memberId"].as_str() == Some(by.as_str()))) {
            next.push(json!({ "memberId": by, "since": since }));
        }
        if next.is_empty() {
            return Ok(());
        }
        let (added, removed) = changes(&before, &next);
        let mut updated = channel.clone();
        updated["people"] = Value::Array(next);
        let operation = format!("people:{}:{}", actor["id"].as_str().unwrap_or_default(), channels.uuid());
        let result = channels.update(&updated, super::writes::ChannelChange::default(), Some(&operation))?;
        super::commands::publish(&host, &id)?;
        super::apply::people_changed(&host, &result, &added, &removed, &actor).await
    })
    .await
}

pub fn agent_floor(channel: &Value) -> i64 {
    people(channel).iter().map(since_of).max().map_or(0, |since| (since - 1).max(0))
}

pub async fn end_agent_memory(host: &Arc<AgentHost>, channel: &Value, next: &[Value]) -> AgentResult<()> {
    let floor = agent_floor(&json!({ "people": next }));
    if floor <= agent_floor(channel) {
        return Ok(());
    }
    let channels = store(host);
    let id = channel["id"].as_str().unwrap_or_default();
    let contexts = channels.contexts(id)?;
    let open = channels.tasks(id)?.iter().any(|task| matches!(task["state"].as_str(), Some("queued" | "running" | "waiting")));
    let mut busy = open;
    for (agent_id, thread_id) in &contexts {
        busy = busy || super::history::channel_session_busy(host, agent_id, thread_id)?;
    }
    if busy {
        return Err(AgentError::text("error.chat.agentsBusy"));
    }
    for (agent_id, thread_id) in &contexts {
        crate::lifecycle::removal::forget_execution_thread(host, thread_id).await?;
        channels.clear_context_thread(agent_id, thread_id)?;
        host.conversation().with(host, |runtime| runtime.reuse_execution_thread(thread_id)).map_err(AgentError::new)?;
    }
    let summary = channels.summary(id)?;
    let next = super::store::ChannelSummaryText { version: summary.version + 1, through_sequence: floor, text: String::new() };
    channels.save_summary(id, &next)
}

pub fn may_read_thread(host: &AgentHost, thread_id: &str, member_id: &str) -> AgentResult<bool> {
    match store(host).channel_for_thread(thread_id)? {
        Some(channel_id) => may_read(host, &channel_id, member_id),
        None => Ok(true),
    }
}

pub fn hidden_files(host: &AgentHost, member_id: &str) -> AgentResult<Vec<String>> {
    let channels = store(host);
    let mut hidden = Vec::new();
    for id in channels.stored_ids()? {
        // No one can open a channel whose record cannot be read, so its files are hidden too.
        let since = match channels.channel(&id) {
            Ok(channel) if !is_people_chat(&channel) => continue,
            Ok(channel) => access(&channel, member_id).since(),
            Err(_) => None,
        };
        for entry in channels.stored_messages(&id)? {
            if since.is_some_and(|since| entry["sequence"].as_i64().unwrap_or(0) >= since) {
                continue;
            }
            let files = entry["message"]["attachments"].as_array();
            hidden.extend(files.into_iter().flatten().filter_map(|file| file["id"].as_str().map(str::to_string)));
        }
    }
    Ok(hidden)
}

/// The events of an agent thread that carry its text or its questions. The thread of a chat of people belongs to the
/// chat, not to everyone who sees the agent.
const THREAD_TEXT_EVENTS: &[&str] = &[
    "conversation",
    "conversation-delta",
    "conversation-page",
    "turn-progress",
    "prompt",
    "approval",
    "browser-takeover-requested",
    "subagent-failed",
];

/// The thread of an agent event that carries thread text (`None` for the other events).
fn thread_text_event_thread(event: &Value) -> Option<&str> {
    let kind = event.get("type").and_then(Value::as_str)?;
    if !THREAD_TEXT_EVENTS.contains(&kind) {
        return None;
    }
    ["/threadId", "/snapshot/threadId", "/approval/threadId", "/page/threadId", "/request/threadId"].iter().find_map(|path| event.pointer(path)?.as_str())
}

/// The member ids of the chat of people that an event of an agent thread belongs to, or `None` for any other event.
/// The Team API and the window of a computer that is not in the chat get nothing of it.
pub fn event_people(host: &AgentHost, event: &Value) -> Option<Vec<String>> {
    let thread = thread_text_event_thread(event)?;
    let store = store(host);
    let channel = store.channel(&store.channel_for_thread(thread).ok().flatten()?).ok()?;
    is_people_chat(&channel).then(|| person_ids(&channel))
}

/// The person at this app may see an event of a chat of `people`, as far as the app knows without an account lookup:
/// the owner of the server, a signed-out person, and a person with no team member (`local-user:<accountId>`).
pub fn local_may_see(host: &AgentHost, people: &[String]) -> bool {
    let owner = host.owner_member_id();
    people.iter().any(|id| id == SIGNED_OUT || id.starts_with("local-user:") || owner.as_deref() == Some(id.as_str()))
}

const SIGNED_OUT: &str = crate::identity::SIGNED_OUT_CHANNEL_MEMBER_ID;
