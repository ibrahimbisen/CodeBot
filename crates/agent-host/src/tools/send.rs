//! `send_message` (`#sendMessage` of `codebot-tool-router.ts`): an agent sends a message to other agents. The
//! recipients must be agents that the turn may reach; a reply names the message that it answers (or the requests of
//! the recipient in this turn); the message goes to the mailbox with the sender `{ kind: "agent" }`, and each
//! recipient's queue and drain start.
use super::agents::{reachable_agents, unknown_agent_message};
use super::call::param;
use super::dispatch::Cx;
use super::env::Res;
use super::share;
use super::turn;
use crate::texts::{Param, text_with};
use codebot_runtime::tools::{ToolError, tool_call_idempotency_key, tool_failure};
use serde_json::{Map, Value, json};

/// `INPUT_LIMITS.identifier`.
const IDENTIFIER: usize = 128;

/// `RECIPIENT_QUEUES_NOTE`.
const RECIPIENT_QUEUES_NOTE: &str =
    "The recipient's While working setting is Queue, so the message waits for its next turn. The user can set it to Steer.";

fn fail(message: &str) -> ToolError {
    ToolError::failed(message)
}

fn delivery_text<'a>(context: &'a Value, key: &str) -> Option<&'a str> {
    context.get("delivery").and_then(|delivery| delivery.get(key)).and_then(Value::as_str)
}

fn agent_sender(context: &Value) -> Option<&str> {
    let sender = context.get("delivery")?.get("sender")?;
    if sender.get("kind").and_then(Value::as_str) != Some("agent") {
        return None;
    }
    sender.get("agentId").and_then(Value::as_str)
}

/// `replyToMessageId?.trim().replace(/^"(.*)"$/s, "$1").trim() || null`.
fn reply_reference(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let unquoted = if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    Some(unquoted.trim().to_string()).filter(|reference| !reference.is_empty())
}

/// `sentDelivery(delivery, steer)`.
fn sent_delivery(mut delivery: Value, steer: Option<&str>) -> Value {
    let Some(object) = delivery.as_object_mut() else { return delivery };
    if steer == Some("steered") {
        object.insert("status".into(), json!("running"));
        object.insert("position".into(), Value::Null);
        object.insert("outcome".into(), json!("steered"));
        return delivery;
    }
    if object.get("status").and_then(Value::as_str) != Some("queued") {
        return delivery;
    }
    object.insert("outcome".into(), json!("queued"));
    if let Some(reason) = steer {
        object.insert("queuedBecause".into(), json!(reason));
        if reason == "recipient-queues" {
            object.insert("note".into(), json!(RECIPIENT_QUEUES_NOTE));
        }
    }
    delivery
}

/// `#sendMessage(params, senderAgentId)`.
pub async fn send_message(cx: &Cx<'_>, params: &Value, sender: &str) -> Res<Value> {
    let env = cx.env;
    let Some(arguments) = params.get("arguments").filter(|args| args.is_object()) else {
        return Err(fail("Unsupported CodeBot tool: send_message"));
    };
    let thread_id = param(params, "threadId");
    let turn_id = param(params, "turnId");
    let call_id = param(params, "callId");

    let recipients: Vec<String> = match arguments.get("recipientAgentIds").and_then(Value::as_array) {
        Some(items) if items.iter().all(Value::is_string) => {
            items.iter().filter_map(Value::as_str).map(str::to_string).collect()
        }
        _ => return Err(fail("recipientAgentIds must be an array of agent ids.")),
    };
    let mut unique = recipients.clone();
    unique.sort();
    unique.dedup();
    if unique.len() != recipients.len() {
        return Err(fail("Duplicate recipients are not allowed."));
    }
    if recipients.iter().any(|recipient| recipient == sender) {
        return Err(fail("An agent cannot message itself."));
    }
    let requester_ids = turn::member_requesters(cx, sender, turn_id)?;
    let audience = share::audience(env, sender, thread_id, turn_id)?;
    let (agents, left_out) = reachable_agents(cx, sender, &requester_ids, &audience)?;
    for recipient in &recipients {
        if !agents.iter().any(|agent| agent.get("id").and_then(Value::as_str) == Some(recipient.as_str())) {
            let candidates: Vec<Value> = agents
                .iter()
                .filter(|agent| agent.get("id").and_then(Value::as_str) != Some(sender))
                .cloned()
                .collect();
            let message = unknown_agent_message(recipient, &candidates);
            return Err(fail(&if left_out { format!("{message} {}", share::LEFT_OUT_LINE) } else { message }));
        }
    }
    let paths: Vec<Value> = match arguments.get("paths") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => items.clone(),
        Some(_) => return Err(fail("paths must be an array of local file paths.")),
    };
    let reply_to_message_id = match arguments.get("replyToMessageId") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if id.encode_utf16().count() <= IDENTIFIER => Some(id.clone()),
        Some(_) => return Err(fail("replyToMessageId must be a message id.")),
    };
    let Some(text) = arguments.get("text").and_then(Value::as_str) else {
        return Err(fail("text is required."));
    };
    let expects_reply = match arguments.get("expectsReply") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(fail("expectsReply must be a boolean.")),
    };

    let turn_deliveries = env.find_deliveries_by_turn(sender, turn_id)?;
    let mut messaging_return = None;
    let mut sender_task_id = None;
    for context in &turn_deliveries {
        let Some(id) = delivery_text(context, "id") else { continue };
        if messaging_return.is_none() {
            messaging_return = env.messaging_origin(id)?;
        }
        if sender_task_id.is_none() {
            sender_task_id = env.task_id_for_delivery(id)?;
        }
    }
    let reference = reply_to_message_id.as_deref().and_then(reply_reference);
    let reply_to = match &reference {
        Some(reference) => env.reply_reference_message_id(reference)?,
        None => None,
    };
    if let Some(reference) = &reference
        && reply_to.is_none()
    {
        let request_ids: Vec<&str> = turn_deliveries
            .iter()
            .filter(|context| {
                agent_sender(context).is_some_and(|agent| recipients.iter().any(|recipient| recipient == agent))
                    && context.pointer("/delivery/expectsReply") != Some(&Value::Bool(false))
            })
            .filter_map(|context| delivery_text(context, "messageId"))
            .collect();
        let mut parts = vec![text_with("error.backend.replyReferenceUnknown", &[("id", Param::Text(reference))])];
        if !request_ids.is_empty() {
            let ids = request_ids.join(", ");
            parts.push(text_with("error.backend.replyReferenceRequests", &[("ids", Param::Text(&ids))]));
        }
        return Ok(tool_failure(&parts.join(" ")));
    }
    let answered_request_ids: Vec<String> = match &reply_to {
        Some(reply_to) => vec![reply_to.clone()],
        None => turn_deliveries
            .iter()
            .filter(|context| agent_sender(context) == recipients.first().map(String::as_str))
            .filter_map(|context| delivery_text(context, "messageId").map(str::to_string))
            .collect(),
    };
    let thread_request_ids: Vec<String> = if reply_to.is_some() {
        answered_request_ids.clone()
    } else {
        let mut kept = Vec::new();
        for request_id in &answered_request_ids {
            if env.expects_reply(request_id)? || env.side_thread_waits_for(sender, request_id)? {
                kept.push(request_id.clone());
            }
        }
        kept
    };
    let mut answer_task_ids: Vec<Option<String>> = Vec::new();
    for request_id in &thread_request_ids {
        let task = env.answer_task_id(sender, request_id, &recipients)?;
        if !answer_task_ids.contains(&task) {
            answer_task_ids.push(task);
        }
    }
    let answer_task_id = if answer_task_ids.len() == 1 { answer_task_ids.pop().flatten() } else { None };
    let task_id = match answer_task_id {
        Some(task) if env.task_thread_id(&task)?.is_some() => Some(task),
        _ => None,
    };
    let messaging = env.answer_return(&answered_request_ids, &recipients)?;

    let mut input = Map::new();
    input.insert("sender".into(), json!({ "kind": "agent", "agentId": sender }));
    if !requester_ids.is_empty() {
        input.insert("requesterIds".into(), json!(requester_ids));
    }
    input.insert("audienceIds".into(), json!(audience));
    input.insert("recipientAgentIds".into(), json!(recipients));
    input.insert("text".into(), json!(text));
    input.insert("sourcePaths".into(), Value::Array(paths));
    input.insert("replyToMessageId".into(), reply_to.map_or(Value::Null, Value::String));
    if let Some(expects_reply) = expects_reply {
        input.insert("expectsReply".into(), json!(expects_reply));
    }
    if let Some(messaging) = messaging {
        input.insert("messaging".into(), messaging);
    }
    if let Some(origin) = messaging_return {
        input.insert("messagingReturn".into(), origin);
    }
    // A message that the agent writes while it works for a workflow run carries the run, so a Message trigger
    // never starts the same workflow again (also through other agents and workflows).
    if let Some(origin) = crate::host::turn_origin(&turn_deliveries) {
        input.insert("origin".into(), origin);
    }
    if let Some(task) = sender_task_id {
        input.insert("senderTaskId".into(), json!(task));
    }
    if let Some(task) = task_id {
        input.insert("taskId".into(), json!(task));
    }
    input.insert("idempotencyKey".into(), json!(tool_call_idempotency_key(thread_id, turn_id, call_id)));
    let mut receipt = env.enqueue(&Value::Object(input)).await?;

    let queued = receipt.get("deliveries").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut deliveries = Vec::with_capacity(queued.len());
    for delivery in queued {
        let recipient = delivery.get("recipientAgentId").and_then(Value::as_str).unwrap_or_default().to_string();
        let id = delivery.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let steer = env.steer_agent_message(&recipient, &id).await?;
        env.emit_queue(&recipient)?;
        env.schedule_drain(&recipient)?;
        deliveries.push(sent_delivery(delivery, steer.as_deref()));
    }
    let snapshot = env.ensure_snapshot(sender, thread_id)?;
    let synced = env.sync_mailbox_messages(&snapshot)?;
    env.emit_conversation(&synced)?;
    if let Some(object) = receipt.as_object_mut() {
        object.insert("deliveries".into(), Value::Array(deliveries));
    }
    Ok(codebot_runtime::tools::tool_text(&serde_json::to_string(&receipt).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_reference_loses_its_quotes() {
        assert_eq!(reply_reference(" \"m1\" ").as_deref(), Some("m1"));
        assert_eq!(reply_reference("  "), None);
    }
}
