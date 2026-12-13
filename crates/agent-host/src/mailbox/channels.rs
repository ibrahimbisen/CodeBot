//! The queue channels of the agent group (`src/main/ipc/agent-handlers.ts`, the `local` branch of each
//! `scopedHandler`): `agent:list-queue`, `agent:list-active-queues`, `agent:cancel-queued-message`,
//! `agent:edit-queued-message`, `agent:update-queued-message` and `agent:reorder-queue`, with the decoders of
//! `src/main/ipc/agent-inputs.ts` and `decodeQueueEditRequest` (`packages/contracts/src/team-protocol/queue-edit-v1.ts`).
use super::{queue_controls, sync};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::{IDENTIFIER_LIMIT, require_string, scoped_payload};
use codebot_bridge::server::Registry;
use codebot_runtime::queue_controls::QueueFailure;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const LIST_QUEUE: &str = "agent:list-queue";
pub const LIST_ACTIVE_QUEUES: &str = "agent:list-active-queues";
pub const CANCEL_QUEUED_MESSAGE: &str = "agent:cancel-queued-message";
pub const EDIT_QUEUED_MESSAGE: &str = "agent:edit-queued-message";
pub const UPDATE_QUEUED_MESSAGE: &str = "agent:update-queued-message";
pub const REORDER_QUEUE: &str = "agent:reorder-queue";

pub const METHODS: &[&str] =
    &[LIST_QUEUE, LIST_ACTIVE_QUEUES, CANCEL_QUEUED_MESSAGE, EDIT_QUEUED_MESSAGE, UPDATE_QUEUED_MESSAGE, REORDER_QUEUE];

/// `INPUT_LIMITS.messageRecipients` (the default limit of `parseIdentifierList`).
const MESSAGE_RECIPIENTS_LIMIT: usize = 32;
/// `AGENT_ACTIVE_QUEUES_LIMIT`.
const AGENT_ACTIVE_QUEUES_LIMIT: usize = 1_000;
/// `INPUT_LIMITS.queueReorder`.
const QUEUE_REORDER_LIMIT: usize = 100;
/// `INPUT_LIMITS.attachments`.
const ATTACHMENTS_LIMIT: usize = 10;
/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;

fn utf16_len(text: &str) -> usize {
    codebot_runtime::js_text::utf16_len(text)
}

/// `parseIdentifierList(value, label, limit)`.
fn identifier_list(value: Option<&Value>, label: &str, limit: usize) -> AgentResult<Vec<String>> {
    let items = value.and_then(Value::as_array).filter(|items| items.len() <= limit);
    let Some(items) = items.filter(|items| {
        items.iter().all(|item| item.as_str().is_some_and(|text| utf16_len(text) <= IDENTIFIER_LIMIT))
    }) else {
        return Err(AgentError::invalid(format!("Invalid {label}.")));
    };
    let list: Vec<String> = items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect();
    if list.iter().collect::<HashSet<_>>().len() != list.len() {
        return Err(AgentError::invalid(format!("Duplicate {label}.")));
    }
    Ok(list)
}

/// `isIdentifier`: a text of 1 to 128 UTF-16 units.
fn is_identifier(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.is_empty() && utf16_len(text) <= IDENTIFIER_LIMIT)
}

fn object_of<'a>(payload: &'a Value, invalid: &str) -> AgentResult<&'a Map<String, Value>> {
    payload.as_object().ok_or_else(|| AgentError::invalid(invalid))
}

fn agent_id_of(record: &Map<String, Value>) -> AgentResult<String> {
    require_string(record.get("agentId"), "agentId", IDENTIFIER_LIMIT)
}

/// `parseCancelQueuedMessage`.
fn parse_cancel(payload: &Value) -> AgentResult<(String, String)> {
    let record = object_of(payload, "Invalid queue cancellation request.")?;
    Ok((agent_id_of(record)?, require_string(record.get("deliveryId"), "deliveryId", IDENTIFIER_LIMIT)?))
}

/// `decodeQueueEditRequest(value)`.
pub fn decode_queue_edit_request(record: &Map<String, Value>) -> AgentResult<Value> {
    let invalid = || AgentError::invalid("Invalid queue edit request.");
    if !is_identifier(record.get("deliveryId")) || !is_identifier(record.get("editId")) {
        return Err(invalid());
    }
    let (delivery_id, edit_id) = (record["deliveryId"].clone(), record["editId"].clone());
    let action = record.get("action").and_then(Value::as_str);
    if let Some(action @ ("begin" | "cancel")) = action {
        return Ok(json!({ "action": action, "deliveryId": delivery_id, "editId": edit_id }));
    }
    let ids = |key: &str| record.get(key).and_then(Value::as_array);
    if action == Some("retain-attachments")
        && let Some(drafts) = ids("attachmentDraftIds")
        && drafts.len() <= ATTACHMENTS_LIMIT
        && drafts.iter().all(|id| is_identifier(Some(id)))
    {
        return Ok(json!({
            "action": "retain-attachments",
            "deliveryId": delivery_id,
            "editId": edit_id,
            "attachmentDraftIds": drafts,
        }));
    }
    let text = record.get("text").and_then(Value::as_str).filter(|text| utf16_len(text) <= MESSAGE_TEXT_LIMIT);
    let (Some("save"), Some(text), Some(keep), Some(drafts)) = (action, text, ids("keepAttachmentIds"), ids("attachmentDraftIds"))
    else {
        return Err(invalid());
    };
    if !keep.iter().all(|id| is_identifier(Some(id)))
        || !drafts.iter().all(|id| is_identifier(Some(id)))
        || keep.len() + drafts.len() > ATTACHMENTS_LIMIT
    {
        return Err(invalid());
    }
    Ok(json!({
        "action": "save",
        "deliveryId": delivery_id,
        "editId": edit_id,
        "text": text,
        "keepAttachmentIds": keep,
        "attachmentDraftIds": drafts,
    }))
}

/// `parseQueueEdit`: the agent id and the edit request.
fn parse_edit(payload: &Value) -> AgentResult<(String, Value)> {
    let record = object_of(payload, "Invalid queue edit request.")?;
    let agent_id = agent_id_of(record)?;
    Ok((agent_id, decode_queue_edit_request(record)?))
}

/// `parseUpdateQueuedMessage`.
fn parse_update(payload: &Value) -> AgentResult<Value> {
    let Some((record, text)) = payload.as_object().and_then(|r| r.get("text").and_then(Value::as_str).map(|t| (r, t)))
    else {
        return Err(AgentError::invalid("Invalid queued message update request."));
    };
    if utf16_len(text) > MESSAGE_TEXT_LIMIT {
        return Err(AgentError::invalid(crate::texts::text("error.agent.messageTooLong")));
    }
    let keep = identifier_list(record.get("keepAttachmentIds"), "attachment ids", MESSAGE_RECIPIENTS_LIMIT)?;
    let drafts = identifier_list(record.get("attachmentDraftIds"), "attachment drafts", MESSAGE_RECIPIENTS_LIMIT)?;
    if codebot_runtime::js_text::js_trim(text).is_empty() && keep.is_empty() && drafts.is_empty() {
        return Err(AgentError::invalid(crate::texts::text("error.agent.messageOrAttachmentRequired")));
    }
    Ok(json!({
        "agentId": agent_id_of(record)?,
        "deliveryId": require_string(record.get("deliveryId"), "deliveryId", IDENTIFIER_LIMIT)?,
        "text": text,
        "keepAttachmentIds": keep,
        "attachmentDraftIds": drafts,
    }))
}

/// `parseReorderQueue`.
fn parse_reorder(payload: &Value) -> AgentResult<Value> {
    let record = object_of(payload, "Invalid queue reorder request.")?;
    let mut input = Map::new();
    input.insert("agentId".into(), json!(agent_id_of(record)?));
    input.insert("deliveryIds".into(), json!(identifier_list(record.get("deliveryIds"), "delivery ids", QUEUE_REORDER_LIMIT)?));
    if let Some(task) = record.get("taskId") {
        input.insert("taskId".into(), json!(require_string(Some(task), "taskId", IDENTIFIER_LIMIT)?));
    }
    Ok(Value::Object(input))
}

/// The decoded payload of a queue channel, as the TypeScript decoder gives it (for the parity replay).
pub fn decode(method: &str, payload: &Value) -> AgentResult<Value> {
    match method {
        LIST_QUEUE => crate::request::agent_id(payload).map(Value::String),
        LIST_ACTIVE_QUEUES => identifier_list(Some(payload), "agent IDs", AGENT_ACTIVE_QUEUES_LIMIT).map(|ids| json!(ids)),
        CANCEL_QUEUED_MESSAGE => parse_cancel(payload).map(|(agent_id, delivery_id)| json!({ "agentId": agent_id, "deliveryId": delivery_id })),
        EDIT_QUEUED_MESSAGE => parse_edit(payload).map(|(agent_id, input)| {
            let mut decoded = Map::new();
            decoded.insert("agentId".into(), json!(agent_id));
            decoded.extend(input.as_object().cloned().unwrap_or_default());
            Value::Object(decoded)
        }),
        UPDATE_QUEUED_MESSAGE => parse_update(payload),
        REORDER_QUEUE => parse_reorder(payload),
        _ => Err(AgentError::invalid(format!("Unknown queue channel: {method}"))),
    }
}

/// The renderer's error of a failed queue operation: the cause, as `runCauseEffect` throws it.
fn queue_error(failure: QueueFailure) -> AgentError {
    AgentError::new(failure.message)
}

/// `AgentService.listQueue(agentId)`: `mailboxSync.queueSnapshot(agentId)`.
pub fn list_queue(host: &Arc<AgentHost>, agent_id: &str) -> Value {
    sync::queue_snapshot(host, agent_id)
}

/// The failed turn of each agent (`turn.failedTurns()`).
fn failed_turns(host: &Arc<AgentHost>) -> HashMap<String, String> {
    host.turns().failed_turns().into_iter().collect()
}

/// `AgentService.listActiveQueues(agentIds)`: the active queues, each with its hold.
pub fn list_active_queues(host: &Arc<AgentHost>, agent_ids: &[String]) -> AgentResult<Vec<Value>> {
    let failed = failed_turns(host);
    let queues = host.mailbox().with(|m| m.list_active_queues(agent_ids, &failed))?;
    Ok(queues.into_iter().map(|queue| sync::with_hold(host, queue)).collect())
}

/// The `local` branch of `listActiveQueues`: the known agents only, and nothing omitted.
fn list_known_active_queues(host: &Arc<AgentHost>, agent_ids: &[String]) -> AgentResult<Value> {
    let known: HashSet<String> = crate::lifecycle::list_agents(host)?
        .iter()
        .filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    let ids: Vec<String> = agent_ids.iter().filter(|id| known.contains(*id)).cloned().collect();
    Ok(json!({ "queues": list_active_queues(host, &ids)?, "omitted": [] }))
}

/// `QueueEditRejectedError` as the `name` of a failure of [`edit_as`] (the Team API answers 409).
pub const QUEUE_EDIT_REJECTED: &str = "QueueEditRejectedError";

/// `agents.editQueuedMessage(agentId, request, memberSender(member))` of the Team API: the payload of
/// `agent:edit-queued-message`, with the member as sender. A rejected edit has the name [`QUEUE_EDIT_REJECTED`].
pub fn edit_as(host: &Arc<AgentHost>, payload: &Value, sender: Option<&Value>) -> AgentResult<Value> {
    let (agent_id, input) = parse_edit(payload)?;
    queue_controls::edit(host, &agent_id, &input, sender).map_err(|failure| {
        let rejected = failure.rejected;
        let mut error = queue_error(failure);
        if rejected {
            error.name = Some(QUEUE_EDIT_REJECTED.to_string());
        }
        error
    })
}

/// `agents.updateQueuedMessage(input, memberSender(member))` of the Team API: the payload of
/// `agent:update-queued-message`, with the member as sender.
pub fn update_as(host: &Arc<AgentHost>, payload: &Value, sender: Option<&Value>) -> AgentResult<Value> {
    let input = parse_update(payload)?;
    queue_controls::update(host, &input, sender).map_err(queue_error)?;
    Ok(Value::Null)
}

/// `host.conversationSender()`.
async fn sender(host: &Arc<AgentHost>) -> Option<Value> {
    host.services().host().conversation_sender().await
}

type ChannelWork<T> = fn(Arc<AgentHost>, T) -> std::pin::Pin<Box<dyn std::future::Future<Output = AgentResult<Value>>>>;

/// Registers one channel: the renderer connection is kept, the payload decoded, and the work runs on the agent thread.
fn channel<T: Send + 'static>(
    registry: &mut Registry,
    host: &Arc<AgentHost>,
    method: &'static str,
    decode: fn(&Value) -> AgentResult<T>,
    work: ChannelWork<T>,
) {
    let host = Arc::clone(host);
    registry.register(method, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let payload = scoped_payload(&call.params)?;
            let input = decode(&payload)?;
            let value = host.run(move |host| work(host, input)).await??;
            Ok(value)
        }
    });
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    channel(registry, host, LIST_QUEUE, crate::request::agent_id, |host, agent_id| {
        Box::pin(async move { Ok(list_queue(&host, &agent_id)) })
    });
    channel(
        registry,
        host,
        LIST_ACTIVE_QUEUES,
        |payload| identifier_list(Some(payload), "agent IDs", AGENT_ACTIVE_QUEUES_LIMIT),
        |host, agent_ids| Box::pin(async move { list_known_active_queues(&host, &agent_ids) }),
    );
    channel(registry, host, CANCEL_QUEUED_MESSAGE, parse_cancel, |host, (agent_id, delivery_id)| {
        Box::pin(async move {
            queue_controls::cancel(&host, &agent_id, &delivery_id).map_err(queue_error)?;
            Ok(Value::Null)
        })
    });
    channel(registry, host, EDIT_QUEUED_MESSAGE, parse_edit, |host, (agent_id, input)| {
        Box::pin(async move {
            let sender = sender(&host).await;
            queue_controls::edit(&host, &agent_id, &input, sender.as_ref()).map_err(queue_error)
        })
    });
    channel(registry, host, UPDATE_QUEUED_MESSAGE, parse_update, |host, input| {
        Box::pin(async move {
            let sender = sender(&host).await;
            queue_controls::update(&host, &input, sender.as_ref()).map_err(queue_error)?;
            Ok(Value::Null)
        })
    });
    channel(registry, host, REORDER_QUEUE, parse_reorder, |host, input| {
        Box::pin(async move {
            queue_controls::reorder(&host, &input).map_err(queue_error)?;
            Ok(Value::Null)
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoders_match_the_typescript_texts() {
        assert_eq!(parse_cancel(&json!([])).unwrap_err().message, "Invalid queue cancellation request.");
        assert_eq!(parse_cancel(&json!({ "agentId": "a" })).unwrap_err().message, "deliveryId is required.");
        assert_eq!(parse_edit(&json!({ "agentId": "a", "deliveryId": "d", "editId": "e" })).unwrap_err().message, "Invalid queue edit request.");
        assert_eq!(
            parse_edit(&json!({ "agentId": "a", "deliveryId": "d", "editId": "e", "action": "begin", "x": 1 })).unwrap().1,
            json!({ "action": "begin", "deliveryId": "d", "editId": "e" })
        );
        assert_eq!(
            parse_update(&json!({ "agentId": "a", "deliveryId": "d", "text": "x", "keepAttachmentIds": ["k", "k"], "attachmentDraftIds": [] }))
                .unwrap_err()
                .message,
            "Duplicate attachment ids."
        );
        assert_eq!(parse_reorder(&json!({ "agentId": "a", "deliveryIds": "x" })).unwrap_err().message, "Invalid delivery ids.");
        assert_eq!(
            parse_reorder(&json!({ "agentId": "a", "deliveryIds": ["d"], "taskId": "t" })).unwrap(),
            json!({ "agentId": "a", "deliveryIds": ["d"], "taskId": "t" })
        );
    }
}
