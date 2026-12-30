//! The turns that ended with the app: it was closed, restarted for an update, or it crashed. The agent does not go on
//! by itself, so the chat of the person says that the work stopped. A group chat has its own state for this
//! ([`crate::channels::recover`]), and a routine starts its run again.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::threads::{deps, tasks};
use codebot_db::schema::{iso_from_millis, parse_iso_millis};
use serde_json::{Value, json};
use std::sync::Arc;

/// After `recoverPersistedTurns`: every message that a turn had and that has no end yet.
pub fn tell(host: &Arc<AgentHost>) -> AgentResult<()> {
    for context in host.mailbox().with(|mailbox| mailbox.unresolved_deliveries())? {
        let text = |name: &str| context["delivery"][name].as_str().unwrap_or_default();
        let task_id = host.mailbox().with(|mailbox| mailbox.task_id_for_delivery(text("id")));
        if crate::restart_resume::will_continue(host, text("recipientAgentId"), task_id.as_deref()) {
            continue;
        }
        if let Err(error) = tell_chat(host, &context) {
            tracing::warn!(error = %error.message, "A chat could not say that its turn ended with the app.");
        }
    }
    Ok(())
}

fn tell_chat(host: &Arc<AgentHost>, context: &Value) -> AgentResult<()> {
    let delivery = &context["delivery"];
    let text = |name: &str| delivery[name].as_str().filter(|text| !text.is_empty());
    let (Some(delivery_id), Some(agent_id)) = (text("id"), text("recipientAgentId")) else { return Ok(()) };
    if delivery["sender"]["kind"] != "user" || !context["channelId"].is_null() || deps::lane_owns_delivery(host, delivery_id)? {
        return Ok(());
    }
    let thread = tasks::thread_for_delivery(host, delivery_id)?;
    let chat = host
        .conversation()
        .with(host, |runtime| runtime.ensure_snapshot(agent_id, thread.as_deref()))
        .and_then(|chat| chat)
        .map_err(AgentError::new)?;
    let messages = chat["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    let id = format!("{}:app-closed", text("turnId").unwrap_or(delivery_id));
    let of_turn = |message: &&Value| message["id"] == delivery_id || text("turnId").is_some_and(|turn| message["turnId"] == turn);
    let started = messages.iter().filter(of_turn).filter_map(|message| parse_iso_millis(message["createdAt"].as_str()?)).min();
    let Some(started) = started.filter(|_| messages.iter().all(|message| message["id"] != id)) else { return Ok(()) };
    let line = json!({
        "id": id,
        "author": "system",
        "source": "system",
        "status": "completed",
        // The messages of a turn stand together at the time of the first one, so this is the place after the turn and
        // before the messages that still wait.
        "createdAt": iso_from_millis(started + 1),
        "itemType": "plan-continuation",
        "text": crate::texts::text("status.agent.closedDuringTurn"),
    });
    match &thread {
        Some(thread) => crate::conversation::append_side_thread_system_message(host, agent_id, thread, line, "turn.ended-with-app"),
        None => crate::conversation::append_system_message(host, agent_id, line, "turn.ended-with-app"),
    }
}
