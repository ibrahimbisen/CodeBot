//! `ChannelService.complete(channelId, turnId, status)` (`src/backend/channel-service.ts`): the turn of an assignment
//! ended, so the assignment and its task take their next state.
use super::commands::publish;
use super::dispatch::{release_held_agents, released_parent, settled, wake};
use super::service::is_reply_task;
use super::store::{active_assignment, store};
use super::writes::ChannelChange;
use crate::error::AgentResult;
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::sync::Arc;

/// `channelResultId(assignment)`.
pub fn channel_result_id(assignment: &Value) -> String {
    format!("channel-result-{}-revision-{}", assignment["id"].as_str().unwrap_or_default(), assignment["taskRevision"])
}

/// `complete(channelId, turnId, status)`.
pub fn complete(host: &Arc<AgentHost>, channel_id: &str, turn_id: &str, status: &str) -> AgentResult<()> {
    let channels = store(host);
    let Some(mut assignment) = channels.assignments(channel_id)?.into_iter().find(|item| item["turnId"] == turn_id) else {
        return wake(host, None);
    };
    if !active_assignment(&assignment) {
        return wake(host, None);
    }
    let agent_id = assignment["agentId"].as_str().unwrap_or_default().to_string();
    if !matches!(status, "completed" | "interrupted") {
        super::delivery::forget_context(host, channel_id, &agent_id);
    }
    let written = super::capture::capture_turn(host, channel_id, &agent_id, turn_id)?;
    if !assignment["pendingRevision"].is_null() {
        if host.channels().dispatch.is_corrected(assignment["id"].as_str().unwrap_or_default()) {
            assignment["pendingOutcome"] = json!(status);
            channels.update(&channels.channel(channel_id)?, ChannelChange { assignments: vec![assignment], ..ChannelChange::default() }, None)?;
            return Ok(());
        }
        assignment["pendingRevision"] = Value::Null;
        assignment["pendingOutcome"] = Value::Null;
    }
    let tasks = channels.tasks(channel_id)?;
    let Some(task) = tasks.iter().find(|item| item["id"] == assignment["taskId"]).cloned() else { return Ok(()) };
    let awaited: Vec<&str> = assignment["awaitedTaskIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let dependencies: Vec<&str> = task["dependencies"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let new_children = dependencies.iter().any(|id| !awaited.contains(id));
    let pending_children = dependencies.iter().any(|id| !tasks.iter().any(|item| item["id"] == *id && settled(item, item["state"].as_str().unwrap_or_default())));
    let result_after_failure = status != "completed"
        && status != "interrupted"
        && channels.message(channel_id, &channel_result_id(&assignment))?.is_some();
    let silent = status == "completed"
        && !new_children
        && task["state"] == "running"
        && task["revision"] == assignment["taskRevision"]
        && !super::capture::gave_answer(host, &assignment, turn_id, &written)?;
    let state = if silent {
        "failed"
    } else if status == "completed" || result_after_failure {
        "completed"
    } else if status == "interrupted" {
        "interrupted"
    } else {
        "failed"
    };
    let delivery_error = match assignment["deliveryId"].as_str().filter(|id| !id.is_empty()) {
        Some(delivery_id) if !result_after_failure => host
            .mailbox()
            .with(|mailbox| mailbox.get_delivery(delivery_id))?
            .map(|context| context["delivery"]["error"].clone())
            .filter(|error| !error.is_null()),
        _ => None,
    };
    let mut updated: Vec<Value> = Vec::new();
    if task["revision"] == assignment["taskRevision"] && task["state"] == "running" {
        let next_state = match state {
            "completed" if new_children => if pending_children { "waiting" } else { "queued" },
            "completed" => "completed",
            "interrupted" => "paused",
            _ => "failed",
        };
        let error = match state {
            "failed" if silent => json!(crate::texts::text("error.backend.channelNoAnswer")),
            "failed" => delivery_error.unwrap_or_else(|| json!(crate::texts::text("error.backend.channelTaskFailed"))),
            "interrupted" => json!(crate::texts::text("error.backend.channelTaskStopped")),
            _ => delivery_error.unwrap_or_else(|| task["error"].clone()),
        };
        let mut next = task.clone();
        next["state"] = json!(next_state);
        if next_state == "queued" {
            next["revision"] = json!(task["revision"].as_i64().unwrap_or(0) + 1);
        }
        next["error"] = error;
        updated.push(next);
        if next_state == "completed" && task["rootTaskId"] == task["id"] {
            updated.extend(
                tasks
                    .iter()
                    .filter(|item| item["rootTaskId"] == task["id"] && item["state"] == "failed" && is_reply_task(item))
                    .map(|item| {
                        let mut item = item.clone();
                        item["state"] = json!("cancelled");
                        item["error"] = Value::Null;
                        item["revision"] = json!(item["revision"].as_i64().unwrap_or(0) + 1);
                        item
                    }),
            );
        }
    }
    updated.extend(released_parent(&tasks, &task, state));
    let mut finished = assignment.clone();
    finished["state"] = json!(state);
    channels.update(&channels.channel(channel_id)?, ChannelChange { assignments: vec![finished], tasks: updated, ..ChannelChange::default() }, None)?;
    host.channels().dispatch.resolve_assignment_terminal(assignment["id"].as_str().unwrap_or_default());
    publish(host, channel_id)?;
    if state == "completed"
        && let Err(error) = super::visiting::asked_by_agent_turn(host, channel_id, &agent_id, turn_id)
    {
        tracing::warn!(error = %error.message, "A question of an agent for another person's agent was not kept.");
    }
    release_held_agents(host, &[agent_id])
}
