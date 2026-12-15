//! `ChannelService.requeueForLimit`, `keepForRetry` and `#keepAssignment` (`src/backend/channel-service.ts`): a channel
//! task whose delivery stopped at a usage limit or a failure that is retried stays in the channel, queued for the next
//! run, and is not lost.
use super::commands::publish;
use super::dispatch::{release_held_agents, skipped_tasks};
use super::store::{active_assignment, store};
use super::writes::ChannelChange;
use crate::error::AgentResult;
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::sync::Arc;

/// The active assignment of the delivery (without a pending correction) and its task.
fn assignment_and_task(host: &AgentHost, delivery_id: &str) -> AgentResult<Option<(Value, Option<Value>)>> {
    let channels = store(host);
    let Some(assignment) = channels.assignment_for_delivery(delivery_id)? else { return Ok(None) };
    if !active_assignment(&assignment) || !assignment["pendingRevision"].is_null() {
        return Ok(None);
    }
    let channel_id = assignment["channelId"].as_str().unwrap_or_default();
    let task = channels.tasks(channel_id)?.into_iter().find(|item| item["id"] == assignment["taskId"]);
    Ok(Some((assignment, task)))
}

/// The task is the assignment's revision and is queued or running.
fn current(assignment: &Value, task: Option<&Value>) -> bool {
    task.is_some_and(|task| {
        task["revision"] == assignment["taskRevision"] && matches!(task["state"].as_str(), Some("queued" | "running"))
    })
}

/// `#keepAssignment(assignment, task)`: both are queued again; the assignment has no turn.
fn keep_assignment(host: &Arc<AgentHost>, assignment: &Value, task: &Value) -> AgentResult<()> {
    let channels = store(host);
    let channel_id = assignment["channelId"].as_str().unwrap_or_default();
    let mut kept = assignment.clone();
    kept["state"] = json!("queued");
    kept["turnId"] = Value::Null;
    let mut queued = task.clone();
    queued["state"] = json!("queued");
    queued["error"] = Value::Null;
    channels.update(
        &channels.channel(channel_id)?,
        ChannelChange { assignments: vec![kept], tasks: vec![queued], ..ChannelChange::default() },
        None,
    )?;
    publish(host, channel_id)
}

/// `keepForRetry(deliveryId)`: true when the channel keeps the task for the retry of its delivery.
pub fn keep_for_retry(host: &Arc<AgentHost>, delivery_id: &str) -> AgentResult<bool> {
    let Some((assignment, task)) = assignment_and_task(host, delivery_id)? else { return Ok(false) };
    if !current(&assignment, task.as_ref()) {
        return Ok(false);
    }
    let Some(task) = task else { return Ok(false) };
    keep_assignment(host, &assignment, &task)?;
    Ok(true)
}

/// `requeueForLimit(deliveryId, continueWork)`: at a usage limit the task waits in the channel. With `continue_work`
/// the assignment is kept for the next run; else it is interrupted and the task is queued again with a new revision
/// (or skipped, for a channel routine whose limit policy is `skip`).
pub fn requeue_for_limit(host: &Arc<AgentHost>, delivery_id: &str, continue_work: bool) -> AgentResult<bool> {
    let Some((assignment, task)) = assignment_and_task(host, delivery_id)? else { return Ok(false) };
    let is_current = current(&assignment, task.as_ref());
    let hooks = super::dispatch::dispatch_hooks(host);
    let skipped = match &task {
        Some(task) if is_current && hooks.skip_at_limit(task) => Some(skipped_tasks(host, task)?),
        _ => None,
    };
    if continue_work {
        let Some(task) = task.filter(|_| is_current && skipped.is_none()) else { return Ok(false) };
        keep_assignment(host, &assignment, &task)?;
        return Ok(true);
    }
    let channels = store(host);
    let channel_id = assignment["channelId"].as_str().unwrap_or_default().to_string();
    let mut interrupted = assignment.clone();
    interrupted["state"] = json!("interrupted");
    let tasks = match (skipped, task) {
        (Some(skipped), _) => skipped,
        (None, Some(mut task)) if is_current => {
            task["state"] = json!("queued");
            task["revision"] = json!(task["revision"].as_i64().unwrap_or(0) + 1);
            task["error"] = Value::Null;
            vec![task]
        }
        _ => Vec::new(),
    };
    channels.update(&channels.channel(&channel_id)?, ChannelChange { assignments: vec![interrupted], tasks, ..ChannelChange::default() }, None)?;
    let assignment_id = assignment["id"].as_str().unwrap_or_default();
    host.channels().dispatch.resolve_assignment_terminal(assignment_id);
    publish(host, &channel_id)?;
    // `#forkEvent(#releaseHeldAgents([agentId]))`: after the answer.
    let agent_id = assignment["agentId"].as_str().unwrap_or_default().to_string();
    host.spawn(move |host| async move {
        if let Err(error) = release_held_agents(&host, &[agent_id]) {
            super::hooks(&host).error(&error.message);
        }
    });
    Ok(true)
}
