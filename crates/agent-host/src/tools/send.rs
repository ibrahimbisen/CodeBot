//! `send_message` (`#sendMessage` of `codebot-tool-router.ts`): an agent sends a message to other agents. The
//! recipients must be agents that the turn may reach; a reply names the message that it answers (or the requests of
//! the recipient in this turn); the message goes to the mailbox with the sender `{ kind: "agent" }`, and each
//! recipient's queue and drain start.
use super::agents::{member_reaches, peers_open, reachable_agents, unknown_agent_message};
use super::call::param;
use super::dispatch::Cx;
use super::env::{Res, ToolEnv};
use super::share;
use super::turn;
use crate::mailbox::peers::is_address;
use crate::peers::{HOURLY_LIMIT, MAX_HOPS};
use crate::texts::{Param, text_with};
use codebot_runtime::tools::{ToolError, tool_call_idempotency_key, tool_failure};
use serde_json::{Map, Value, json};

/// `INPUT_LIMITS.identifier`.
const IDENTIFIER: usize = 128;

/// `RECIPIENT_QUEUES_NOTE`.
const RECIPIENT_QUEUES_NOTE: &str =
    "The recipient's While working setting is Queue, so the message waits for its next turn. The user can set it to Steer.";

const SELF_MESSAGE_ERROR: &str = "An agent cannot message itself. To reach another chat of your own agent, put your own agent id in recipientAgentIds and set taskId to main (the main chat) or to the taskId of a thread.";

const PEERS_CLOSED_ERROR: &str = "A message to an agent of another server works only from your own chats with your user. It does not work from a channel, a messaging conversation, or a turn for another person.";

const MAIN_CHAT_TITLE: &str = "Main chat";

/// Where a message to another chat of the same agent goes.
struct ChatRoute {
    /// The thread of the target, or `None` for the main chat.
    target_task: Option<String>,
    /// `{ id, title }` of the sending chat.
    from: Value,
    /// The message that the sender answers.
    reply_to: Option<String>,
    is_reply: bool,
}

fn context_chat<'a>(context: &'a Value, key: &str) -> Option<&'a str> {
    context.get("senderChat")?.get(key)?.as_str()
}

/// The checks of a message from one chat of an agent to another chat of the same agent. Such a message is
/// collaborator input: it needs the request of the owner in the sending chat, or it answers one such message.
fn chat_route(
    cx: &Cx<'_>,
    sender: &str,
    thread_id: &str,
    turn_id: &str,
    target: &str,
    reply_reference_text: Option<&str>,
) -> Res<ChatRoute> {
    let env = cx.env;
    let execution = env.public_thread_id(sender, thread_id)?;
    let from_task = env.task_for_thread(&execution)?;
    if env.is_execution_thread(&execution)? && from_task.is_none()
        || env.channel_for_thread(&execution)?.is_some()
        || env.link_for_thread(&execution)?.is_some()
        || env.answers_messaging_request(sender, turn_id)?
    {
        return Err(fail(
            "A channel or a messaging conversation cannot send a message to another chat of your agent. Only the main chat and the threads of the user can.",
        ));
    }
    if let Some(task) = &from_task
        && env.is_routine_thread(task)?
    {
        return Err(fail("A routine cannot send a message to another chat of your agent."));
    }
    let turn_deliveries = env.find_deliveries_by_turn(sender, turn_id)?;
    let reference = reply_reference_text.and_then(reply_reference);
    let reply_to = match &reference {
        Some(reference) => env.reply_reference_message_id(reference)?,
        None => None,
    };
    if reference.is_some() && reply_to.is_none() {
        return Err(fail("replyToMessageId does not name a known message."));
    }
    // The request that this message answers: a chat message of this turn that asked for one reply.
    let request = match &reply_to {
        Some(reply_to) => {
            let found = turn_deliveries.iter().find(|context| {
                delivery_text(context, "messageId") == Some(reply_to.as_str()) && context.get("senderChat").is_some()
            });
            match found {
                Some(context)
                    if context.pointer("/delivery/expectsReply") != Some(&Value::Bool(false))
                        && turn_deliveries.iter().all(|other| other.get("senderChat").is_some()) =>
                {
                    Some(context)
                }
                _ => {
                    return Err(fail(
                        "Reply only to a message of another chat of your agent that asked for a reply, once, in the turn that it started.",
                    ));
                }
            }
        }
        None => None,
    };
    let from_id = from_task.clone().unwrap_or_else(|| "main".to_string());
    if request.is_none() {
        if !turn::requested_by_person(cx, sender, turn_id, &execution)? {
            return Err(fail(
                "Only a request of the user in your own chat or in a thread that the user opened can send a message to another chat of your agent. A routine, a channel, a messaging conversation, another person and an automatic turn cannot.",
            ));
        }
    } else if let Some(request) = request
        && context_chat(request, "id") != Some(target)
    {
        return Err(fail("Send the reply to the chat that sent the message."));
    }
    if target == from_id {
        return Err(fail("A chat cannot message itself. Name another chat of your agent in taskId."));
    }
    let (target_task, _title) = if target == "main" {
        (None, MAIN_CHAT_TITLE.to_string())
    } else {
        if !env.task_has(sender, target)? {
            return Err(fail("This agent has no thread with that taskId. Use main for the main chat."));
        }
        if env.is_routine_thread(target)? {
            return Err(fail("A routine thread cannot get a message from another chat."));
        }
        if env.task_thread_id(target)?.is_none() {
            return Err(fail("This thread is archived or closed. The user can open it again."));
        }
        let record = env.task_require(sender, target)?;
        let title = record.get("title").and_then(Value::as_str).unwrap_or_default().to_string();
        (Some(target.to_string()), title)
    };
    let from_title = match &from_task {
        Some(task) => env.task_require(sender, task)?.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
        None => MAIN_CHAT_TITLE.to_string(),
    };
    Ok(ChatRoute {
        target_task,
        from: json!({ "id": from_id, "title": from_title }),
        is_reply: reply_to.is_some(),
        reply_to,
    })
}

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
    let chat_target = match arguments.get("taskId") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if !id.trim().is_empty() && id.encode_utf16().count() <= IDENTIFIER => {
            Some(id.trim().to_string())
        }
        Some(_) => return Err(fail("taskId must be main or the taskId of a thread.")),
    };
    let own_chat = recipients.iter().any(|recipient| recipient == sender);
    if own_chat && chat_target.is_none() {
        return Err(fail(SELF_MESSAGE_ERROR));
    }
    if !own_chat && chat_target.is_some() {
        return Err(fail("taskId only reaches another chat of your own agent. Put your own agent id in recipientAgentIds."));
    }
    if own_chat && recipients.len() != 1 {
        return Err(fail("Send a message to another chat of your own agent alone, without other recipients."));
    }
    let requester_ids = turn::member_requesters(cx, sender, turn_id)?;
    let audience = share::audience(env, sender, thread_id, turn_id)?;
    // A message to another chat of the same agent starts work in that chat without a limit of the sender's chat: a turn that
    // has a limited asker cannot send it.
    if chat_target.is_some() && share::limited_turn(env, sender, &share::askers(env, sender, turn_id)?)? {
        return Err(fail(share::OWN_CHAT_CLOSED_LINE));
    }
    let (agents, left_out) = reachable_agents(cx, sender, turn_id, &requester_ids, &audience)?;
    let addresses: Vec<String> = recipients.iter().filter(|recipient| is_address(recipient)).cloned().collect();
    let peers = if addresses.is_empty() {
        Vec::new()
    } else {
        if chat_target.is_some() || !peers_open(cx, sender, thread_id, turn_id, &addresses)? {
            return Err(fail(PEERS_CLOSED_ERROR));
        }
        env.peer_recipients(&addresses).await?
    };
    for recipient in recipients.iter().filter(|recipient| !is_address(recipient)) {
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
    let paths: Vec<String> = match arguments.get("paths") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
            items.iter().filter_map(Value::as_str).map(str::to_string).collect()
        }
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

    if let Some(target) = chat_target {
        let route = chat_route(cx, sender, thread_id, turn_id, &target, reply_to_message_id.as_deref())?;
        let mut input = Map::new();
        input.insert("sender".into(), json!({ "kind": "agent", "agentId": sender }));
        // The people of this turn go on with the message, so that the other chat knows who asked.
        if !requester_ids.is_empty() {
            input.insert("requesterIds".into(), json!(requester_ids));
        }
        input.insert("audienceIds".into(), json!(audience));
        input.insert("recipientAgentIds".into(), json!(recipients));
        input.insert("text".into(), json!(text));
        input.insert("sourcePaths".into(), json!(env.sent_files(sender, paths).await?));
        input.insert("replyToMessageId".into(), route.reply_to.map_or(Value::Null, Value::String));
        // A reply ends the exchange; a new message asks for a reply only when the agent says so.
        let expects = expects_reply == Some(true) && !route.is_reply;
        input.insert("expectsReply".into(), json!(expects));
        input.insert("senderChat".into(), route.from);
        if let Some(task) = route.target_task {
            input.insert("taskId".into(), json!(task));
        }
        input.insert("idempotencyKey".into(), json!(tool_call_idempotency_key(thread_id, turn_id, call_id)));
        return finish(env, input, sender, thread_id, &[]).await;
    }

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

    let mut requester_ids = requester_ids;
    if let Some(member) = env.agent_member(sender)?
        && !requester_ids.contains(&member)
    {
        for recipient in recipients.iter().filter(|recipient| !is_address(recipient)) {
            if member_reaches(cx, &member, recipient)? {
                requester_ids.push(member);
                break;
            }
        }
    }
    let mut input = Map::new();
    input.insert("sender".into(), json!({ "kind": "agent", "agentId": sender }));
    if !requester_ids.is_empty() {
        input.insert("requesterIds".into(), json!(requester_ids));
    }
    input.insert("audienceIds".into(), json!(audience));
    input.insert("recipientAgentIds".into(), json!(recipients));
    input.insert("text".into(), json!(text));
    input.insert("sourcePaths".into(), json!(env.sent_files(sender, paths).await?));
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
    let carried = turn_deliveries
        .iter()
        .filter_map(|context| context.pointer("/delivery/peerHop").and_then(Value::as_u64))
        .max()
        .unwrap_or(0);
    let hop = carried + u64::from(!peers.is_empty());
    if !peers.is_empty() {
        if hop > MAX_HOPS {
            return Err(fail(
                "The messages between your servers went back and forth too often. Stop here and tell the user.",
            ));
        }
        if env.peer_sent_count(sender)? + peers.len() > HOURLY_LIMIT {
            return Err(fail(
                "You reached the limit of messages to other servers for this hour. Try again later.",
            ));
        }
        let listed: Vec<Value> = peers
            .iter()
            .map(|peer| json!({ "id": peer["id"], "name": peer["name"], "server": peer["server"] }))
            .collect();
        input.insert("peers".into(), Value::Array(listed));
    }
    if hop > 0 {
        input.insert("peerHop".into(), json!(hop));
    }
    finish(env, input, sender, thread_id, &peers).await
}

/// Queues the message and starts the drain of each recipient.
async fn finish(
    env: &dyn ToolEnv,
    input: Map<String, Value>,
    sender: &str,
    thread_id: &str,
    peers: &[Value],
) -> Res<Value> {
    let mut receipt = env.enqueue(&Value::Object(input)).await?;

    let queued = receipt.get("deliveries").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut deliveries = Vec::with_capacity(queued.len());
    for delivery in queued {
        let recipient = delivery.get("recipientAgentId").and_then(Value::as_str).unwrap_or_default().to_string();
        let id = delivery.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let peer = peers.iter().find(|peer| peer["id"] == recipient.as_str());
        let steer = match peer {
            Some(_) => None,
            None => env.steer_agent_message(&recipient, &id).await?,
        };
        env.emit_queue(&recipient)?;
        env.schedule_drain(&recipient)?;
        let mut sent = sent_delivery(delivery, steer.as_deref());
        if let Some(peer) = peer
            && sent["status"] == "queued"
        {
            let server = peer["server"].as_str().unwrap_or_default();
            sent["note"] = json!(if peer["online"] == true {
                format!("Sends to {server}. A reply arrives in this chat.")
            } else {
                format!("Waits for {server}: it is offline. It is sent when it is online again, for at most 7 days. The user can cancel it.")
            });
        }
        deliveries.push(sent);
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
