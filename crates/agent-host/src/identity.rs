//! The reader identity of this app (`HostService.#currentAgentReaderId` and `#adoptReadsOnce`), the channel actor
//! (`HostService.channelActor`) and the conversation sender (`HostService.conversationSender`).
//!
//! The person at this app reads the chats as their team member (when an enabled member of the local team has their
//! account's email or username), else as `local-user:<accountId>`, else (signed out) as `local`. When the reader
//! changes, the read cursors of the old reader are copied to the new one once (`#adoptReadsOnce`).
//!
//! Owner: AGENT-STORE (REV-THREADS' part while it is away). Used by the reads, the channels, the tasks and
//! `agent:send-message`.
use crate::error::AgentResult;
use crate::host::AgentHost;
use codebot_runtime::js_text::{js_trim, utf16_head, utf16_len};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError};

/// `SIGNED_OUT_CHANNEL_MEMBER_ID`.
pub const SIGNED_OUT_CHANNEL_MEMBER_ID: &str = "local";
/// `INPUT_LIMITS.accountName`.
const ACCOUNT_NAME_LIMIT: usize = 120;
/// `INPUT_LIMITS.identifier`.
const IDENTIFIER_LIMIT: usize = 128;

/// `HostService.#adoptedReaderKey`.
#[derive(Default)]
pub struct Identity {
    adopted_reader_key: Mutex<Option<String>>,
}

impl Identity {
    fn set(&self, key: Option<String>) {
        *self.adopted_reader_key.lock().unwrap_or_else(PoisonError::into_inner) = key;
    }

    fn is(&self, key: &str) -> bool {
        self.adopted_reader_key.lock().unwrap_or_else(PoisonError::into_inner).as_deref() == Some(key)
    }
}

/// `getSignedInUser()`: the `CentralAuthUser`, or `None` when it fails (signed out).
async fn signed_in_user(host: &AgentHost) -> Option<Value> {
    host.services().account().get_signed_in_user().await.ok()
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `#findCurrentMemberId()`: the enabled member of the local team whose email or username is the account's email
/// (trimmed, lower case).
pub async fn find_current_member_id(host: &AgentHost) -> Option<String> {
    let user = signed_in_user(host).await?;
    let email = js_trim(text(&user, "email")?).to_lowercase();
    let members = host.services().host().team_members().await;
    let member = members.into_iter().find(|candidate| {
        text(candidate, "email").is_some_and(|value| js_trim(value).to_lowercase() == email)
            || text(candidate, "username").is_some_and(|value| js_trim(value).to_lowercase() == email)
    })?;
    if member.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    text(&member, "id").map(str::to_string)
}

/// `#currentAgentReaderId()`: the member id, else `local-user:<accountId>`, else (signed out) `local`. A new reader
/// first gets the read cursors of the account reader (`#adoptReadsOnce`).
pub async fn current_reader_id(host: &Arc<AgentHost>) -> AgentResult<String> {
    let Some(account_id) = signed_in_user(host).await.and_then(|user| text(&user, "id").map(str::to_string)) else {
        return Ok(SIGNED_OUT_CHANNEL_MEMBER_ID.to_string());
    };
    let account_reader_id = format!("local-user:{account_id}");
    let member_id = find_current_member_id(host).await;
    adopt_reads_once(host, &account_reader_id, member_id.as_deref())?;
    Ok(member_id.unwrap_or(account_reader_id))
}

/// `#adoptReadsOnce(accountReaderId, memberId)`.
fn adopt_reads_once(host: &Arc<AgentHost>, account_reader_id: &str, member_id: Option<&str>) -> AgentResult<()> {
    let identity = host.lifecycle().identity();
    let reader_key = format!("{account_reader_id}\n{}", member_id.unwrap_or_default());
    if identity.is(&reader_key) {
        return Ok(());
    }
    identity.set(None);
    match member_id {
        None => adopt_channel_reads(host, SIGNED_OUT_CHANNEL_MEMBER_ID, account_reader_id)?,
        Some(member_id) => {
            crate::reads::adopt_conversation_reads(host, account_reader_id, member_id)?;
            adopt_channel_reads(host, account_reader_id, member_id)?;
            adopt_channel_reads(host, SIGNED_OUT_CHANNEL_MEMBER_ID, member_id)?;
        }
    }
    identity.set(Some(reader_key));
    Ok(())
}

/// `channels?.store.adoptReads(sourceMemberId, targetMemberId)`: the channel store is AGENT-TASKS' part
/// (`channel-store.ts` `adoptReads`); the host has none yet (`channels?` is optional in TypeScript too).
fn adopt_channel_reads(_host: &Arc<AgentHost>, _source_member_id: &str, _target_member_id: &str) -> AgentResult<()> {
    Ok(())
}

/// `conversationMessageSender(id, name)`: `{ id, name }` (the name cut to 120 UTF-16 units) for an identifier id.
fn conversation_message_sender(id: &str, name: &str) -> Option<Value> {
    (!id.is_empty() && utf16_len(id) <= IDENTIFIER_LIMIT)
        .then(|| json!({ "id": id, "name": utf16_head(name, ACCOUNT_NAME_LIMIT) }))
}

/// `HostService.conversationSender()`: the person at this app as the sender of a message (`None` when signed out).
pub async fn conversation_sender(host: &Arc<AgentHost>) -> AgentResult<Option<Value>> {
    let Some(user) = signed_in_user(host).await else { return Ok(None) };
    // `user.name?.trim() || user.email`.
    let name = user.get("name").and_then(Value::as_str).map(js_trim).filter(|name| !name.is_empty());
    let name = name.or_else(|| text(&user, "email")).unwrap_or_default().to_string();
    let reader_id = current_reader_id(host).await?;
    Ok(conversation_message_sender(&reader_id, &name))
}

/// `HostService.channelActor()`: `{ id, name }` of the person at this app as a channel member (`{ id: "local", name:
/// "You" }` when signed out).
pub async fn channel_actor(host: &Arc<AgentHost>) -> AgentResult<Value> {
    let Some(user) = signed_in_user(host).await else {
        host.lifecycle().identity().set(None);
        return Ok(json!({ "id": SIGNED_OUT_CHANNEL_MEMBER_ID, "name": "You" }));
    };
    let reader_id = current_reader_id(host).await?;
    // `user.name ?? "You"`: an empty name stays.
    let name = user.get("name").and_then(Value::as_str).unwrap_or("You").to_string();
    Ok(json!({ "id": reader_id, "name": name }))
}

/// Every id that stands for the person at this app in a chat of people (point 1 of the group chat review).
///
/// The app hosts the local server, so its person is the owner of that server unless the signed-in account is another
/// enabled team member. The owner is `local` (signed out), `local-user:<accountId>` (an account without a team
/// member), or the owner's member id (the team API, a second computer, the phone). All of them are the same person,
/// so a chat that lists one of them is theirs. The first id that the list names is the one that the chat knows.
pub async fn local_person_ids(host: &Arc<AgentHost>) -> AgentResult<Vec<String>> {
    let owner = host.owner_member_id();
    let reader = current_reader_id(host).await?;
    let user = signed_in_user(host).await;
    let account = user.as_ref().and_then(|user| text(user, "id")).map(|id| format!("local-user:{id}"));
    let is_owner = owner.as_deref() == Some(reader.as_str());
    let no_member = reader == SIGNED_OUT_CHANNEL_MEMBER_ID || account.as_deref() == Some(reader.as_str());
    let mut ids = Vec::new();
    if is_owner || no_member {
        // The owner's member id comes first: it is the id that the team API and the phone use.
        ids.extend(owner);
        ids.push(reader);
        ids.extend(account);
        ids.push(SIGNED_OUT_CHANNEL_MEMBER_ID.to_string());
    } else {
        ids.push(reader);
    }
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    Ok(ids)
}

/// The ids of the reader for the channel list: the actor of the app first (a channel without people keeps it), then
/// the other ids of the person.
pub async fn reader_ids(host: &Arc<AgentHost>) -> AgentResult<Vec<String>> {
    let actor = channel_actor(host).await?;
    let first = actor["id"].as_str().unwrap_or_default().to_string();
    let mut ids = local_person_ids(host).await?;
    ids.retain(|id| *id != first);
    ids.insert(0, first);
    Ok(ids)
}

/// A chat of people names only members of this server (point 4): an enabled team member, or the person at this app.
/// `people` is the list of a save or of `set-people`; a new person who is not known is `error.chat.unknownPerson`.
pub async fn require_known_people(host: &Arc<AgentHost>, channel_id: &str, people: &Value) -> AgentResult<()> {
    let Some(list) = people.as_array() else { return Ok(()) };
    let mut known: std::collections::HashSet<String> = local_person_ids(host).await?.into_iter().collect();
    for member in host.services().host().team_members().await {
        if member.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        known.extend(text(&member, "id").map(str::to_string));
    }
    known.extend(crate::channels::guests::guest_ids(host, channel_id).await);
    // A person who is already in the chat stays valid: one who left the server must not stop every other change.
    let id = channel_id.to_string();
    let stored = host
        .run(move |host| async move {
            let channels = crate::channels::store::store(&host);
            if channels.exists(&id)? { channels.channel(&id).map(Some) } else { Ok(None) }
        })
        .await??;
    known.extend(stored.iter().flat_map(crate::channels::people::people).filter_map(|person| text(person, "memberId").map(str::to_string)));
    if list.iter().all(|person| text(person, "memberId").is_some_and(|id| known.contains(id))) {
        Ok(())
    } else {
        Err(crate::error::AgentError::text("error.chat.unknownPerson"))
    }
}

/// `channelActor()` for a chat: the same `{ id, name }`, with the id that the chat of people knows (the owner's member
/// id when the person is the owner and the chat names none of their ids). A channel without people keeps the actor
/// of before, unless this command (`makes_people`) makes it a chat of people.
pub async fn chat_actor(host: &Arc<AgentHost>, channel_id: Option<&str>, makes_people: bool) -> AgentResult<Value> {
    let mut actor = channel_actor(host).await?;
    let ids = local_person_ids(host).await?;
    let channel_id = channel_id.map(str::to_string);
    let chosen = host
        .run(move |host| async move {
            let channel = match channel_id {
                Some(id) if crate::channels::store::store(&host).exists(&id)? => Some(crate::channels::store::store(&host).channel(&id)?),
                _ => None,
            };
            let chat = channel.as_ref().is_some_and(|channel| !crate::channels::people::people(channel).is_empty());
            Ok::<_, crate::error::AgentError>(match channel {
                Some(channel) if chat => Some(crate::channels::people::resolve(&channel, &ids)),
                _ if makes_people => ids.first().cloned(),
                _ => None,
            })
        })
        .await??;
    if let Some(id) = chosen {
        actor["id"] = json!(id);
    }
    Ok(actor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn senders() {
        assert_eq!(conversation_message_sender("m1", "Ada"), Some(json!({ "id": "m1", "name": "Ada" })));
        assert_eq!(conversation_message_sender("", "Ada"), None);
        assert_eq!(conversation_message_sender(&"x".repeat(129), "Ada"), None);
        assert_eq!(conversation_message_sender("m1", &"n".repeat(130)).unwrap()["name"].as_str().unwrap().len(), 120);
    }
}
