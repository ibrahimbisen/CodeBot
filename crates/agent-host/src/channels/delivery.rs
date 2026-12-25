//! The delivery ports of `ChannelService` that the drain scheduler asks for a channel task (`prepare`, `delta`,
//! `sendsDelta`, `resumesAfterSubtasks`, `accepted`, `deliveryFailed`, `deliveryUncertain`;
//! `src/backend/channel-service.ts`). Without them the scheduler cut off every channel delivery at its start ("The
//! channel was deleted before starting.").
use super::builders::require_member;
use super::commands::publish;
use super::dispatch::{release_held_agents, released_parent};
use super::interrupt::interrupt_tasks;
use super::packet::{Delivered, Facts};
use super::store::{ChannelContext, active_assignment, store};
use super::writes::ChannelChange;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

/// The packets between `prepare` and `accepted`, and what the session of each member has.
#[derive(Default)]
pub struct DeliveryState {
    /// `#deltas`, `#preparedChanges`, `#preparedFacts` and `#resumedDeliveries`, by delivery.
    prepared: Mutex<HashMap<String, Prepared>>,
    /// `#acceptedContexts`: the newest session of `(channel, agent)` and the facts of its last packet.
    accepted: Mutex<HashMap<(String, String), (String, Facts)>>,
}

struct Prepared {
    changes: i64,
    facts: Facts,
    /// The session that has the earlier messages, and the text for it.
    delta: Option<(String, String)>,
    resumed: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `#deliveredContext(channelId, context, agent)`: the open session of the member and what it has, when the provider
/// tells about its compactions.
fn delivered_context(host: &Arc<AgentHost>, channel_id: &str, context: &ChannelContext, agent: &Value) -> Option<(String, Delivered)> {
    let session = context.session_id.as_deref().filter(|_| context.through_sequence > 0)?;
    let agent_id = agent["id"].as_str()?;
    let key = (channel_id.to_string(), agent_id.to_string());
    let facts = lock(&host.channels().deliveries.accepted).get(&key).filter(|(known, _)| known == session).map(|(_, facts)| facts.clone())?;
    let open = crate::compaction::active_session(host, &context.thread_id, agent["provider"].as_str()?);
    if open.as_deref() != Some(session) || !crate::delivery::reports_compactions(host, agent_id) {
        return None;
    }
    Some((session.to_string(), Delivered { through_sequence: context.through_sequence, facts }))
}

/// `contextCharacters(agentId, threadId)`.
fn context_characters(host: &AgentHost, context: &ChannelContext, agent: &Value) -> usize {
    let session = agent["provider"].as_str().and_then(|provider| crate::compaction::active_session(host, &context.thread_id, provider));
    let characters = session.zip(host.compaction().runner()).map(|(session, runner)| runner.context_input_characters(&session));
    characters.map_or(usize::MAX, |characters| characters as usize)
}

/// `delta(deliveryId)`: `{ sessionId, text }`, or `null`.
pub fn delta(host: &AgentHost, delivery_id: &str) -> Value {
    let prepared = lock(&host.channels().deliveries.prepared);
    let delta = prepared.get(delivery_id).and_then(|prepared| prepared.delta.as_ref());
    delta.map_or(Value::Null, |(session_id, text)| json!({ "sessionId": session_id, "text": text }))
}

/// `sendsDelta(deliveryId, sessionId)`: another session gets the complete text.
pub fn sends_delta(host: &AgentHost, delivery_id: &str, session_id: &str) -> bool {
    let mut prepared = lock(&host.channels().deliveries.prepared);
    let Some(prepared) = prepared.get_mut(delivery_id) else { return false };
    if prepared.delta.as_ref().is_some_and(|(known, _)| known == session_id) {
        return true;
    }
    prepared.delta = None;
    false
}

/// `resumesAfterSubtasks(deliveryId)`.
pub fn resumes_after_subtasks(host: &AgentHost, delivery_id: &str) -> bool {
    lock(&host.channels().deliveries.prepared).get(delivery_id).is_some_and(|prepared| prepared.resumed)
}

/// `contextCompacted(sessionId)`: a compacted session no longer has the messages of its channels, so the next work of
/// the agent in them brings the messages again.
pub fn context_compacted(host: &Arc<AgentHost>, session_id: &str) {
    if let Err(error) = store(host).reset_contexts_for_session(session_id) {
        super::hooks(host).error(&error.message);
    }
}

/// The provider can drop a failed turn from the session, with the messages of its packet: the next packet is complete.
pub(super) fn forget_context(host: &AgentHost, channel_id: &str, agent_id: &str) {
    lock(&host.channels().deliveries.accepted).remove(&(channel_id.to_string(), agent_id.to_string()));
}

/// `#acceptContext(…)`: the session has the messages up to the cursor of its packet.
fn accept_context(host: &Arc<AgentHost>, assignment: &Value, session_id: &str, prepared: Prepared) {
    if prepared.delta.as_ref().is_some_and(|(known, _)| known != session_id) {
        return;
    }
    let text = |key: &str| assignment[key].as_str().unwrap_or_default().to_string();
    let (channel_id, agent_id) = (text("channelId"), text("agentId"));
    let unchanged = host.channels().writes.completed_message_changes(&channel_id) == prepared.changes;
    let cursor = |key: &str| if unchanged { assignment[key].as_i64().unwrap_or(0) } else { 0 };
    match store(host).accept_context(&channel_id, &agent_id, session_id, cursor("throughSequence"), cursor("summaryVersion")) {
        Ok(()) => {
            lock(&host.channels().deliveries.accepted).insert((channel_id, agent_id), (session_id.to_string(), prepared.facts));
        }
        Err(error) => super::hooks(host).error(&error.message),
    }
}

fn task_of(host: &AgentHost, assignment: &Value) -> AgentResult<Option<Value>> {
    let channel_id = assignment["channelId"].as_str().unwrap_or_default();
    Ok(store(host).tasks(channel_id)?.into_iter().find(|task| task["id"] == assignment["taskId"]))
}

/// What a channel delivery is about.
struct Work {
    assignment: Value,
    channel: Value,
    task: Value,
    agent: Value,
    context: ChannelContext,
}

/// The first part of `prepare`: `None` for a delivery that is not a channel task's, an error for work that must not start.
fn work_of(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Option<Work>> {
    let channels = store(host);
    let Some(assignment) = channels.assignment_for_delivery(delivery_id)? else { return Ok(None) };
    let channel_id = assignment["channelId"].as_str().unwrap_or_default();
    let channel = channels.channel(channel_id)?;
    if host.channels().commands.is_deleted(channel_id) {
        return Ok(None);
    }
    let task = task_of(host, &assignment)?;
    let stopped = task.as_ref().is_none_or(|task| {
        channel["archived"] == true || task["revision"] != assignment["taskRevision"] || task["state"] != "queued"
    });
    if stopped {
        return Err(AgentError::text("error.backend.channelAssignmentStopped"));
    }
    let agent_id = assignment["agentId"].as_str().unwrap_or_default();
    require_member(host, &channel, agent_id)?;
    let Some(agent) = super::hooks(host).agents().into_iter().find(|agent| agent["id"].as_str() == Some(agent_id)) else {
        return Err(AgentError::text("error.backend.channelAssigneeUnavailable"));
    };
    let context = channels.context(channel_id, agent_id)?;
    Ok(Some(Work { channel, task: task.unwrap_or_default(), agent, context, assignment }))
}

/// The channel and the budget of a packet that waits for a summary ([`super::summaries::for_packet`]). A session that
/// has the earlier messages needs none.
pub fn waits_for_summary(host: &Arc<AgentHost>, delivery_id: &str) -> Option<(String, usize)> {
    let Work { channel, agent, context, .. } = work_of(host, delivery_id).ok().flatten()?;
    let channel_id = channel["id"].as_str()?;
    if delivered_context(host, channel_id, &context, &agent).is_some() {
        return None;
    }
    let characters = context_characters(host, &context, &agent);
    super::summaries::packet_waits(host, channel_id, characters).then(|| (channel_id.to_string(), characters))
}

/// `prepare(delivery)`: `null` for a delivery that is not a channel task's; else `{ threadId, text }`.
pub fn prepare(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Value> {
    let Some(Work { assignment, channel, task, agent, context }) = work_of(host, delivery_id)? else { return Ok(Value::Null) };
    let channels = store(host);
    let channel_id = channel["id"].as_str().unwrap_or_default();
    let changes = host.channels().writes.completed_message_changes(channel_id);
    let (session, delivered) = delivered_context(host, channel_id, &context, &agent).unzip();
    let characters = context_characters(host, &context, &agent);
    let packet = super::packet::build(host, &channel, &task, &assignment, &agent, characters, delivered.as_ref())?;
    let ready = Prepared { changes, facts: packet.facts, delta: session.zip(packet.delta), resumed: packet.resumed };
    lock(&host.channels().deliveries.prepared).insert(delivery_id.to_string(), ready);
    let mut prepared = assignment.clone();
    prepared["throughSequence"] = json!(packet.through_sequence);
    prepared["summaryVersion"] = json!(packet.summary_version);
    channels.update(&channel, ChannelChange { assignments: vec![prepared], ..ChannelChange::default() }, None)?;
    Ok(json!({ "threadId": context.thread_id, "text": packet.text }))
}

/// `accepted(deliveryId, sessionId, turnId)`: the assignment and its task run.
pub fn accepted(host: &Arc<AgentHost>, delivery_id: &str, session_id: &str, turn_id: &str) -> AgentResult<()> {
    let prepared = lock(&host.channels().deliveries.prepared).remove(delivery_id);
    let channels = store(host);
    let Some(mut assignment) = channels.assignment_for_delivery(delivery_id)? else { return Ok(()) };
    if !active_assignment(&assignment) {
        return Ok(());
    }
    let Some(task) = task_of(host, &assignment)? else { return Ok(()) };
    let channel_id = assignment["channelId"].as_str().unwrap_or_default().to_string();
    if let Some(prepared) = prepared {
        accept_context(host, &assignment, session_id, prepared);
    }
    assignment["state"] = json!("running");
    assignment["turnId"] = json!(turn_id);
    let current = task["revision"] == assignment["taskRevision"];
    let tasks = if current {
        let mut running = task.clone();
        running["state"] = json!("running");
        vec![running]
    } else {
        Vec::new()
    };
    let channel = channels.channel(&channel_id)?;
    channels.update(&channel, ChannelChange { assignments: vec![assignment], tasks, ..ChannelChange::default() }, None)?;
    publish(host, &channel_id)?;
    if !current || channels.channel(&channel_id)?["archived"] == true {
        host.spawn(move |host| async move {
            if let Err(error) = interrupt_tasks(&host, &channel_id, &[task], false).await {
                super::hooks(&host).error(&error.message);
            }
        });
    }
    Ok(())
}

/// `deliveryFailed(deliveryId, reason)`: the assignment and its task fail.
pub fn delivery_failed(host: &Arc<AgentHost>, delivery_id: &str, reason: &str) -> AgentResult<()> {
    lock(&host.channels().deliveries.prepared).remove(delivery_id);
    let channels = store(host);
    let Some(mut assignment) = channels.assignment_for_delivery(delivery_id)? else { return Ok(()) };
    if !active_assignment(&assignment) {
        return Ok(());
    }
    let channel_id = assignment["channelId"].as_str().unwrap_or_default().to_string();
    let tasks = channels.tasks(&channel_id)?;
    let task = tasks.iter().find(|task| task["id"] == assignment["taskId"]).cloned();
    assignment["state"] = json!("failed");
    let changed = match task {
        Some(mut task) if task["revision"] == assignment["taskRevision"] => {
            task["state"] = json!("failed");
            task["error"] = json!(reason);
            let mut changed = vec![task.clone()];
            changed.extend(released_parent(&tasks, &task, "failed"));
            changed
        }
        _ => Vec::new(),
    };
    channels.update(&channels.channel(&channel_id)?, ChannelChange { assignments: vec![assignment.clone()], tasks: changed, ..ChannelChange::default() }, None)?;
    publish(host, &channel_id)?;
    release_held_agents(host, &[assignment["agentId"].as_str().unwrap_or_default().to_string()])
}

/// `deliveryUncertain(deliveryId)`: the task pauses, as the provider has not confirmed the turn.
pub fn delivery_uncertain(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<()> {
    let channels = store(host);
    let Some(assignment) = channels.assignment_for_delivery(delivery_id)? else { return Ok(()) };
    if !active_assignment(&assignment) {
        return Ok(());
    }
    let Some(mut task) = task_of(host, &assignment)? else { return Ok(()) };
    if task["revision"] != assignment["taskRevision"] {
        return Ok(());
    }
    let channel_id = assignment["channelId"].as_str().unwrap_or_default().to_string();
    task["state"] = json!("paused");
    task["error"] = json!("The provider has not confirmed this turn. Work will not be repeated while its outcome is unknown.");
    channels.update(&channels.channel(&channel_id)?, ChannelChange { tasks: vec![task], ..ChannelChange::default() }, None)?;
    publish(host, &channel_id)
}
