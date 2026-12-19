//! The delivery ports of `ChannelService` that the drain scheduler asks for a channel task (`prepare`, `accepted`,
//! `deliveryFailed`, `deliveryUncertain`; `src/backend/channel-service.ts`). Without them the scheduler cut off every
//! channel delivery at its start ("The channel was deleted before starting.").
use super::builders::require_member;
use super::commands::publish;
use super::dispatch::{release_held_agents, released_parent};
use super::interrupt::interrupt_tasks;
use super::store::{active_assignment, store};
use super::writes::ChannelChange;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::sync::Arc;

fn task_of(host: &AgentHost, assignment: &Value) -> AgentResult<Option<Value>> {
    let channel_id = assignment["channelId"].as_str().unwrap_or_default();
    Ok(store(host).tasks(channel_id)?.into_iter().find(|task| task["id"] == assignment["taskId"]))
}

/// `prepare(delivery)`: `null` for a delivery that is not a channel task's; else `{ threadId, text }`.
pub fn prepare(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<Value> {
    let channels = store(host);
    let Some(assignment) = channels.assignment_for_delivery(delivery_id)? else { return Ok(Value::Null) };
    let channel_id = assignment["channelId"].as_str().unwrap_or_default();
    let channel = channels.channel(channel_id)?;
    if host.channels().commands.is_deleted(channel_id) {
        return Ok(Value::Null);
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
    let packet = super::packet::build(host, &channel, &task.unwrap_or_default(), &assignment, &agent)?;
    let mut prepared = assignment.clone();
    prepared["throughSequence"] = json!(packet.through_sequence);
    prepared["summaryVersion"] = json!(packet.summary_version);
    channels.update(&channel, ChannelChange { assignments: vec![prepared], ..ChannelChange::default() }, None)?;
    Ok(json!({ "threadId": context.thread_id, "text": packet.text }))
}

/// `accepted(deliveryId, sessionId, turnId)`: the assignment and its task run.
pub fn accepted(host: &Arc<AgentHost>, delivery_id: &str, turn_id: &str) -> AgentResult<()> {
    let channels = store(host);
    let Some(mut assignment) = channels.assignment_for_delivery(delivery_id)? else { return Ok(()) };
    if !active_assignment(&assignment) {
        return Ok(());
    }
    let Some(task) = task_of(host, &assignment)? else { return Ok(()) };
    let channel_id = assignment["channelId"].as_str().unwrap_or_default().to_string();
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
