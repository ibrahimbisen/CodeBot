//! The read side of `ChannelService` (`src/backend/channel-service.ts`) that the renderer channels use: `page` with the
//! seen dependencies and the task waits.
use crate::channels::contract::CHANNEL_PARALLEL_LIMIT;
use crate::channels::people;
use crate::channels::store::{ACTIVE_ASSIGNMENT_STATES, active_assignment, store};
use crate::error::AgentResult;
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// `CHANNEL_REPLY_ID_PREFIX` (`channel-replies.ts`).
pub const CHANNEL_REPLY_ID_PREFIX: &str = "channel-reply-";

/// The hooks of `ChannelService` that `page` reads (`ChannelHooks.usageLimited`, `ChannelHooks.channelTurnLimit`).
pub struct PageHooks<'a> {
    pub usage_limited: &'a dyn Fn(&str) -> bool,
    /// `None`: the hook gave no limit (`?? 1`).
    pub channel_turn_limit: &'a dyn Fn(&str) -> Option<i64>,
}

/// `isReplyTask(task)`.
pub fn is_reply_task(task: &Value) -> bool {
    let request = task["requestMessageId"].as_str().unwrap_or_default();
    !task["parentTaskId"].is_null()
        && request.starts_with(CHANNEL_REPLY_ID_PREFIX)
        && task["sourceMessageIds"].get(0).and_then(Value::as_str) == Some(request)
}

/// `settled(task)`: completed, or a failed reply task.
fn settled(task: &Value) -> bool {
    task["state"] == "completed" || (task["state"] == "failed" && is_reply_task(task))
}

/// `ChannelService.page(channelId, before)` with the hooks of the app: `#channelHeld` and the drain's
/// `channelTurnLimit`.
pub fn page(host: &Arc<AgentHost>, channel_id: &str, before: Option<i64>) -> AgentResult<Value> {
    page_as(host, channel_id, before, None)
}

/// [`page`] for a reader: a chat of people answers only its people, from the moment they joined
/// (`error.backend.channelNotFound` for anyone else). `None` is the host itself (the agents of the chat).
pub fn page_as(host: &Arc<AgentHost>, channel_id: &str, before: Option<i64>, viewer: Option<&str>) -> AgentResult<Value> {
    let usage_limited = |agent_id: &str| {
        let limits = host.usage_limits();
        !limits.may_drain(agent_id) && !limits.may_try(agent_id)
    };
    let channel_turn_limit = |agent_id: &str| match crate::engine_routes::drain::channel_turn_limit(host, agent_id) {
        Ok(limit) => Some(limit),
        Err(error) => {
            tracing::warn!(agent_id, error = %error.message, "The channel turn limit was not read; using 1.");
            None
        }
    };
    let mut page = page_with_viewer(host, channel_id, before, &PageHooks { usage_limited: &usage_limited, channel_turn_limit: &channel_turn_limit }, viewer)?;
    if before.is_none() {
        let mut states = super::agent_states::agent_states(host, &page)?;
        if let Some(viewer) = viewer {
            states.extend(super::agent_states::earlier_states(host, &page["channel"], viewer)?);
        }
        if !states.is_empty() {
            page["agentStates"] = Value::Array(states);
        }
    }
    Ok(page)
}

/// `ChannelService.page(channelId, before)`: the stored page; the newest page also has the seen dependencies of the
/// waiting tasks and the waits of the queued tasks (`waits`, only when there are some).
pub fn page_with(host: &AgentHost, channel_id: &str, before: Option<i64>, hooks: &PageHooks<'_>) -> AgentResult<Value> {
    page_with_viewer(host, channel_id, before, hooks, None)
}

/// [`page_with`] for a reader (see [`page_as`]).
pub fn page_with_viewer(host: &AgentHost, channel_id: &str, before: Option<i64>, hooks: &PageHooks<'_>, viewer: Option<&str>) -> AgentResult<Value> {
    let channels = store(host);
    let since = match viewer {
        Some(viewer) => people::require_reader(&channels.channel(channel_id)?, viewer)?,
        None => 0,
    };
    let mut page = channels.page_since(channel_id, before, 100, since)?;
    if before.is_some() {
        return Ok(page);
    }
    let tasks: Vec<Value> = page["tasks"].as_array().cloned().unwrap_or_default();
    let tasks = channels.with_seen_dependencies(channel_id, tasks)?;
    let mut waits = task_waits(host, channel_id, &tasks, hooks)?;
    if let Some(viewer) = viewer {
        // A wait names the channel that keeps the agent busy: not a chat that the reader may not read.
        waits.retain(|wait| match wait["channelId"].as_str() {
            Some(other) => people::may_read(host, other, viewer).unwrap_or(false),
            None => true,
        });
    }
    page["tasks"] = Value::Array(tasks);
    if !waits.is_empty() {
        page["waits"] = Value::Array(waits);
    }
    Ok(page)
}

/// `ChannelService.taskWaits(channelId, tasks)`: why each queued task with an owner does not start yet.
pub fn task_waits(host: &AgentHost, channel_id: &str, tasks: &[Value], hooks: &PageHooks<'_>) -> AgentResult<Vec<Value>> {
    let channels = store(host);
    let assignments: Vec<Value> = channels.assignments(channel_id)?.into_iter().filter(active_assignment).collect();
    let by_id: HashMap<&str, &Value> = tasks.iter().filter_map(|task| Some((task["id"].as_str()?, task))).collect();
    let mut stored: Option<HashMap<String, Value>> = None;
    let mut waits = Vec::new();
    for task in tasks {
        let Some(agent_id) = task["ownerAgentId"].as_str() else { continue };
        if task["state"] != "queued" || (hooks.usage_limited)(agent_id) {
            continue;
        }
        let root = task["rootTaskId"].as_str().and_then(|id| by_id.get(id));
        if root.is_some_and(|root| matches!(root["state"].as_str(), Some("paused" | "failed" | "cancelled"))) {
            continue;
        }
        let task_id = task["id"].as_str().unwrap_or_default();
        if assignments.iter().any(|assignment| {
            assignment["agentId"].as_str() == Some(agent_id) || assignment["taskId"].as_str() == Some(task_id)
        }) {
            continue;
        }
        let mut all_settled = true;
        for id in task["dependencies"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let dependency_settled = match by_id.get(id) {
                Some(dependency) => settled(dependency),
                None => {
                    if stored.is_none() {
                        let all = channels.tasks(channel_id)?;
                        stored = Some(
                            all.into_iter()
                                .filter_map(|task| Some((task["id"].as_str()?.to_string(), task)))
                                .collect(),
                        );
                    }
                    stored.as_ref().and_then(|stored| stored.get(id)).is_some_and(settled)
                }
            };
            if !dependency_settled {
                all_settled = false;
                break;
            }
        }
        if !all_settled {
            continue;
        }
        let elsewhere: Vec<Value> = channels
            .agent_work(agent_id, ACTIVE_ASSIGNMENT_STATES)?
            .into_iter()
            .map(|(_, channel)| channel)
            .filter(|channel| channel["id"].as_str() != Some(channel_id))
            .collect();
        if let Some(busy_in) = elsewhere.first() {
            let distinct: HashSet<&str> = elsewhere.iter().filter_map(|channel| channel["id"].as_str()).collect();
            let limit = (hooks.channel_turn_limit)(agent_id).unwrap_or(1);
            if i64::try_from(distinct.len()).unwrap_or(i64::MAX) >= limit {
                waits.push(json!({
                    "taskId": task["id"],
                    "agentId": agent_id,
                    "reason": "agent-busy",
                    "channelId": busy_in["id"],
                    "channelName": busy_in["name"],
                }));
                continue;
            }
        }
        if assignments.len() >= CHANNEL_PARALLEL_LIMIT {
            waits.push(json!({ "taskId": task["id"], "agentId": agent_id, "reason": "channel-full" }));
        }
    }
    Ok(waits)
}
