//! The renderer channels of the channels (`agent:channels:*`, the `local` side of `src/main/ipc/agent-handlers.ts`).
//! A channel keeps the renderer connection, decodes the payload as the TS parser does, and runs the work on the agent
//! thread. Ported: `read`, `delete-message`, `set-image`, `clear-context`, `delete-history`. The others (`list`,
//! `compact-context`, `compact-availability`) are in their own files.
use crate::channels::contract::{is_identifier, is_sequence};
use crate::channels::{commands, history, images, service};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::{object, require_string, scoped_payload};
use codebot_bridge::server::Registry;
use serde_json::Value;
use std::sync::Arc;

pub const READ: &str = "agent:channels:read";
pub const DELETE_MESSAGE: &str = "agent:channels:delete-message";
pub const SET_IMAGE: &str = "agent:channels:set-image";
pub const CLEAR_CONTEXT: &str = "agent:channels:clear-context";
pub const DELETE_HISTORY: &str = "agent:channels:delete-history";

/// `agent:channels:set-people` (`SetChannelPeopleInput`) and `agent:channels:typing` (`ChannelTypingInput`): group chats.
pub const SET_PEOPLE: &str = "agent:channels:set-people";
pub const TYPING: &str = "agent:channels:typing";
pub const INVITES: &str = "agent:channels:invites";
pub const GUESTS: &str = "agent:channels:guests";
pub const INVITATIONS: &str = "agent:channels:invitations";
pub const SERVER_GUESTS: &str = "agent:channels:server-guests";
pub const GUEST_VIEW: &str = "agent:channels:guest-view";

pub const VISITING: &str = "agent:channels:visiting";

pub const DELETE: &str = "agent:channels:delete";
pub const LIST: &str = "agent:channels:list";
pub const COMMAND: &str = "agent:channels:command";

pub const METHODS: &[&str] = &[READ, LIST, COMMAND, DELETE, DELETE_MESSAGE, SET_IMAGE, CLEAR_CONTEXT, DELETE_HISTORY, SET_PEOPLE, TYPING, INVITES, GUESTS, INVITATIONS, SERVER_GUESTS, GUEST_VIEW, VISITING];

/// `INPUT_LIMITS.identifier`.
const IDENTIFIER_LIMIT: usize = 128;

/// `ChannelReadInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelRead {
    pub channel_id: String,
    pub before_sequence: Option<i64>,
}

/// `parseChannelRead` (`packages/contracts/src/ipc-chat-channels.ts`).
pub fn parse_channel_read(value: &Value) -> AgentResult<ChannelRead> {
    let invalid = || AgentError::invalid("Provide a valid channel and message cursor.");
    let object = value.as_object().ok_or_else(invalid)?;
    let before = object.get("beforeSequence");
    if !is_identifier(object.get("channelId")) || !(before.is_none() || is_sequence(before)) {
        return Err(invalid());
    }
    Ok(ChannelRead {
        channel_id: object.get("channelId").and_then(Value::as_str).unwrap_or_default().to_string(),
        before_sequence: before.and_then(Value::as_f64).map(|sequence| sequence as i64),
    })
}

/// `parseDeleteChannelMessage` (`src/main/ipc/agent-inputs.ts`): `(channelId, messageId)`.
pub fn parse_delete_channel_message(value: &Value) -> AgentResult<(String, String)> {
    let Some(value) = object(value) else {
        return Err(AgentError::invalid("Invalid message delete request."));
    };
    Ok((
        require_string(value.get("channelId"), "channelId", IDENTIFIER_LIMIT)?,
        require_string(value.get("messageId"), "messageId", IDENTIFIER_LIMIT)?,
    ))
}

/// `parseSetChannelPeople`: `(channelId, revision, people, talk)`.
pub fn parse_set_channel_people(value: &Value) -> AgentResult<(String, i64, Value, Option<Value>)> {
    let invalid = || AgentError::invalid("Provide a valid chat and people list.");
    let object = value.as_object().ok_or_else(invalid)?;
    let talk = object.get("talk");
    if !is_identifier(object.get("channelId"))
        || !is_sequence(object.get("revision"))
        || !crate::channels::people::is_people(object.get("people"), false)
        || !talk.is_none_or(|talk| matches!(talk.as_str(), Some("agents" | "people")))
    {
        return Err(invalid());
    }
    Ok((
        object["channelId"].as_str().unwrap_or_default().to_string(),
        object["revision"].as_f64().map_or(0, |revision| revision as i64),
        object["people"].clone(),
        talk.cloned(),
    ))
}

/// `parseChannelTyping`: `(channelId, typing)`.
pub fn parse_channel_typing(value: &Value) -> AgentResult<(String, bool)> {
    let invalid = || AgentError::invalid("Provide a valid chat and typing state.");
    let object = value.as_object().ok_or_else(invalid)?;
    match (object.get("channelId"), object.get("typing")) {
        (channel, Some(Value::Bool(typing))) if is_identifier(channel) => Ok((channel.and_then(Value::as_str).unwrap_or_default().to_string(), *typing)),
        _ => Err(invalid()),
    }
}

/// `parseChannelId`: the payload itself is the channel id.
pub fn parse_channel_id(value: &Value) -> AgentResult<String> {
    require_string(Some(value), "channelId", IDENTIFIER_LIMIT)
}

/// `parseSetChannelImage`: `(channelId, image)`.
pub fn parse_set_channel_image(value: &Value) -> AgentResult<(String, Option<crate::lifecycle::inputs::AvatarImage>)> {
    let Some(value) = object(value) else {
        return Err(AgentError::invalid("Invalid channel image request."));
    };
    let channel_id = require_string(value.get("channelId"), "channelId", IDENTIFIER_LIMIT)?;
    Ok((channel_id, crate::lifecycle::inputs::parse_avatar_image(value.get("image"))?))
}

/// The person at this app may read the channel (a chat of people is theirs only when they are in it).
async fn require_local_reader(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<()> {
    let person = crate::identity::chat_actor(host, Some(channel_id), false).await?;
    let (id, member) = (channel_id.to_string(), person["id"].as_str().unwrap_or_default().to_string());
    host.run(move |host| async move {
        if crate::channels::people::may_read(&host, &id, &member)? { Ok(()) } else { Err(AgentError::text("error.backend.channelNotFound")) }
    })
    .await?
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let image_host = Arc::clone(host);
    registry.register(SET_IMAGE, move |call| {
        let host = Arc::clone(&image_host);
        async move {
            host.remember(&call);
            let (channel_id, image) = parse_set_channel_image(&scoped_payload(&call.params)?)?;
            require_local_reader(&host, &channel_id).await?;
            Ok(host.run(move |host| async move { images::set_image(&host, &channel_id, image).await }).await??)
        }
    });
    // Group chats: the people of a chat, and who types.
    let people_host = Arc::clone(host);
    registry.register(SET_PEOPLE, move |call| {
        let host = Arc::clone(&people_host);
        async move {
            host.remember(&call);
            let (channel_id, revision, people, talk) = parse_set_channel_people(&scoped_payload(&call.params)?)?;
            crate::identity::require_known_people(&host, &channel_id, &people).await?;
            let person = crate::identity::chat_actor(&host, Some(&channel_id), true).await?;
            Ok(host
                .run(move |host| async move { crate::channels::people::set_people(&host, person, &channel_id, revision, people, talk).await })
                .await??)
        }
    });
    let invites_host = Arc::clone(host);
    registry.register(INVITES, move |call| {
        let host = Arc::clone(&invites_host);
        async move {
            host.remember(&call);
            let (channel_id, action) = super::invites::parse(&scoped_payload(&call.params)?)?;
            let person = crate::identity::chat_actor(&host, Some(&channel_id), true).await?;
            Ok(super::invites::act(&host, person, &channel_id, action).await?)
        }
    });
    let guests_host = Arc::clone(host);
    registry.register(GUESTS, move |call| {
        let host = Arc::clone(&guests_host);
        async move {
            host.remember(&call);
            let (channel_id, action) = super::guests::parse(&scoped_payload(&call.params)?)?;
            let person = crate::identity::chat_actor(&host, Some(&channel_id), true).await?;
            Ok(super::guests::act(&host, person, &channel_id, action).await?)
        }
    });
    let server_guests_host = Arc::clone(host);
    registry.register(SERVER_GUESTS, move |call| {
        let host = Arc::clone(&server_guests_host);
        async move {
            host.remember(&call);
            let ids = crate::identity::local_person_ids(&host).await?;
            Ok(super::guests::server_guests(&host, &ids).await?)
        }
    });
    let invitations_host = Arc::clone(host);
    registry.register(INVITATIONS, move |call| {
        let host = Arc::clone(&invitations_host);
        async move {
            host.remember(&call);
            let (channel_id, action) = super::invitations::parse(&scoped_payload(&call.params)?)?;
            let person = crate::identity::chat_actor(&host, Some(&channel_id), true).await?;
            Ok(super::invitations::act(&host, person, &channel_id, action).await?)
        }
    });
    let visiting_host = Arc::clone(host);
    registry.register(VISITING, move |call| {
        let host = Arc::clone(&visiting_host);
        async move {
            let server_id = call.params.get("serverId").and_then(Value::as_str).unwrap_or(crate::host::LOCAL_SERVER_ID).to_string();
            if server_id == crate::host::LOCAL_SERVER_ID {
                host.remember(&call);
            }
            let (channel_id, wish) = super::visiting_home::parse(&scoped_payload(&call.params)?)?;
            Ok(super::visiting_home::act(&host, &server_id, &channel_id, wish).await?)
        }
    });
    registry.register(GUEST_VIEW, move |_| async move { Err(AgentError::text("error.chat.guestNotFound").into()) });
    let typing_host = Arc::clone(host);
    registry.register(TYPING, move |call| {
        let host = Arc::clone(&typing_host);
        async move {
            host.remember(&call);
            let (channel_id, typing) = parse_channel_typing(&scoped_payload(&call.params)?)?;
            let person = crate::identity::chat_actor(&host, Some(&channel_id), false).await?;
            let member = person["id"].as_str().unwrap_or_default().to_string();
            host.run(move |host| async move { crate::channels::people::set_typing(&host, &channel_id, &member, typing) }).await??;
            Ok(Value::Null)
        }
    });
    // `clearChannelContext(channelId, host.channelActor())`.
    let clear_host = Arc::clone(host);
    registry.register(CLEAR_CONTEXT, move |call| {
        let host = Arc::clone(&clear_host);
        async move {
            host.remember(&call);
            let channel_id = parse_channel_id(&scoped_payload(&call.params)?)?;
            require_local_reader(&host, &channel_id).await?;
            host.run(move |host| async move {
                let person = crate::identity::chat_actor(&host, Some(&channel_id), false).await?;
                history::clear_channel_context(&host, &channel_id, person).await
            })
            .await??;
            Ok(Value::Null)
        }
    });
    // `service.deleteChannel(channelId)`.
    // `service.channels.store.list(host.channelActor().id, true)` (`scopedQueryHandler`: the payload is not read).
    let list_host = Arc::clone(host);
    registry.register(LIST, move |call| {
        let host = Arc::clone(&list_host);
        async move {
            host.remember(&call);
            let ids = crate::identity::reader_ids(&host).await?;
            let summaries = host
                .run(move |host| async move { super::store::store(&host).list_for(&ids, true) })
                .await??;
            Ok(Value::Array(summaries))
        }
    });
    // `service.channels.command(input, host.channelActor())`; a `read` first closes the channel's notifications.
    let command_host = Arc::clone(host);
    registry.register(COMMAND, move |call| {
        let host = Arc::clone(&command_host);
        async move {
            host.remember(&call);
            let input = super::apply::parse_command(&scoped_payload(&call.params)?)?;
            if input["type"] == "read" {
                host.close_chat_notifications(crate::host::LOCAL_SERVER_ID, &crate::host::NotificationChat::Channel(input["channelId"].as_str().unwrap_or_default().to_string()));
            }
            if input["type"] == "save" {
                if let Some(people) = input["draft"].get("people") {
                    crate::identity::require_known_people(&host, input["channelId"].as_str().unwrap_or_default(), people).await?;
                }
            }
            let person = crate::identity::chat_actor(&host, input["channelId"].as_str(), input["type"] == "save" && input["draft"].get("people").is_some()).await?;
            let channel = host
                .run(move |host| async move { super::apply::command(&host, input, person).await })
                .await??;
            Ok(channel)
        }
    });
    let channel_delete_host = Arc::clone(host);
    registry.register(DELETE, move |call| {
        let host = Arc::clone(&channel_delete_host);
        async move {
            host.remember(&call);
            let channel_id = parse_channel_id(&scoped_payload(&call.params)?)?;
            require_local_reader(&host, &channel_id).await?;
            host.run(move |host| async move { super::delete::delete_channel(&host, &channel_id).await }).await??;
            Ok(Value::Null)
        }
    });
    let history_host = Arc::clone(host);
    registry.register(DELETE_HISTORY, move |call| {
        let host = Arc::clone(&history_host);
        async move {
            host.remember(&call);
            let channel_id = parse_channel_id(&scoped_payload(&call.params)?)?;
            require_local_reader(&host, &channel_id).await?;
            host.run(move |host| async move { history::delete_channel_history(&host, &channel_id).await }).await??;
            Ok(Value::Null)
        }
    });
    let delete_host = Arc::clone(host);
    // `deleteChannelMessage`: the person may delete any message (`{ memberId: null, deleteAny: true }`).
    registry.register(DELETE_MESSAGE, move |call| {
        let host = Arc::clone(&delete_host);
        async move {
            host.remember(&call);
            let (channel_id, message_id) = parse_delete_channel_message(&scoped_payload(&call.params)?)?;
            require_local_reader(&host, &channel_id).await?;
            host.run(move |host| async move { commands::delete_message(&host, &channel_id, &message_id, None, true).await })
                .await??;
            Ok(Value::Null)
        }
    });
    let host = Arc::clone(host);
    registry.register(READ, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let payload = scoped_payload(&call.params)?;
            let input = parse_channel_read(&payload)?;
            let person = crate::identity::chat_actor(&host, Some(&input.channel_id), false).await?;
            let viewer = person["id"].as_str().unwrap_or_default().to_string();
            let page = host
                .run(move |host| async move { service::page_as(&host, &input.channel_id, input.before_sequence, Some(&viewer)) })
                .await??;
            Ok(page)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_read_takes_a_channel_and_an_optional_cursor() {
        let read = parse_channel_read(&json!({ "channelId": "c1" })).unwrap();
        assert_eq!(read, ChannelRead { channel_id: "c1".into(), before_sequence: None });
        let read = parse_channel_read(&json!({ "channelId": "c1", "beforeSequence": 12 })).unwrap();
        assert_eq!(read.before_sequence, Some(12));
        let bad = [
            json!(null),
            json!("c1"),
            json!({}),
            json!({ "channelId": "" }),
            json!({ "channelId": "c1", "beforeSequence": -1 }),
            json!({ "channelId": "c1", "beforeSequence": 1.5 }),
            json!({ "channelId": "c1", "beforeSequence": null }),
        ];
        for value in bad {
            let error = parse_channel_read(&value).unwrap_err();
            assert_eq!(error.message, "Provide a valid channel and message cursor.", "{value}");
            assert!(error.invalid_params);
        }
    }

    #[test]
    fn the_change_channels_parse_as_the_ts_inputs() {
        assert_eq!(parse_channel_id(&json!("c1")).unwrap(), "c1");
        assert_eq!(parse_channel_id(&json!("  ")).unwrap_err().message, "channelId is required.");
        assert_eq!(parse_channel_id(&json!("x".repeat(129))).unwrap_err().message, "channelId is too long.");
        let (channel, message) = parse_delete_channel_message(&json!({ "channelId": "c1", "messageId": "m1" })).unwrap();
        assert_eq!((channel.as_str(), message.as_str()), ("c1", "m1"));
        assert_eq!(parse_delete_channel_message(&json!([])).unwrap_err().message, "Invalid message delete request.");
        assert_eq!(parse_delete_channel_message(&json!({ "channelId": "c1" })).unwrap_err().message, "messageId is required.");
        let (channel, image) = parse_set_channel_image(&json!({ "channelId": "c1", "image": null })).unwrap();
        assert_eq!((channel.as_str(), image), ("c1", None));
        assert_eq!(parse_set_channel_image(&json!("c1")).unwrap_err().message, "Invalid channel image request.");
        let png = json!({ "channelId": "c1", "image": { "mimeType": "image/png", "bytes": [137, 80, 78, 71, 13, 10, 26, 10] } });
        assert_eq!(parse_set_channel_image(&png).unwrap().1.unwrap().bytes.len(), 8);
        assert!(parse_set_channel_image(&json!({ "channelId": "c1", "image": { "mimeType": "image/png", "bytes": [1] } })).is_err());
    }
}
