//! `ChannelService.#steerEffect` and the hooks `steersWhenBusy` and `steer` of `AgentService`
//! (`src/backend/channel-service.ts`, `src/backend/agent-service.ts`): a correction of a running channel task joins
//! the running turn of its owner (`turn/steer`) instead of a stop and a new start.
//!
//! Differences from TypeScript:
//! - The steered text is the assignment text of the corrected task ([`super::assignment::assignment_text`]), not the
//!   short packet of [`super::packet`]. The mark of the delivered messages (`throughSequence`, `summaryVersion`) stays
//!   as it was, so the next packet of the agent has these messages too.
use super::assignment::assignment_text;
use super::commands::publish;
use super::complete::complete;
use super::store::store;
use super::writes::ChannelChange;
use crate::error::AgentResult;
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::sync::Arc;

const CORRECTION_PREFIX: &str = "The user corrected this task. Apply this current request and do not present earlier work as its completion.";
const UNCONFIRMED: &str = "The provider has not confirmed the correction. Check its outcome before resuming.";

enum Outcome {
    Accepted,
    Rejected,
    Uncertain,
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn revision(value: &Value) -> i64 {
    value["revision"].as_i64().unwrap_or(0)
}

/// `steersWhenBusy(agentId)`: the agent steers busy messages and its model steers turns.
pub async fn steers_when_busy(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let Some(agent) = host.store().ok().and_then(|store| store.get(agent_id)) else { return false };
    if crate::delivery::busy_message_mode(host, &agent).await != "steer" {
        return false;
    }
    let agent = Value::Object(agent);
    let provider = crate::providers::runtime::provider_for_agent(&agent);
    crate::queue_steer::agent_steers_turns(&provider, s(&agent, "model"), &crate::status::list_models(host))
}

fn current_revision(host: &AgentHost, channel_id: &str, task_id: &str) -> AgentResult<Option<i64>> {
    Ok(store(host).tasks(channel_id)?.iter().find(|item| item["id"] == task_id).map(revision))
}

fn assignment(host: &AgentHost, channel_id: &str, assignment_id: &str) -> AgentResult<Option<Value>> {
    Ok(store(host).assignments(channel_id)?.into_iter().find(|item| item["id"] == assignment_id))
}

fn complete_parked(host: &Arc<AgentHost>, channel_id: &str, assignment_id: &str, task_revision: i64) -> AgentResult<()> {
    let Some(parked) = assignment(host, channel_id, assignment_id)?.filter(|item| item["pendingRevision"] == task_revision) else { return Ok(()) };
    let Some(outcome) = parked["pendingOutcome"].as_str().filter(|outcome| !outcome.is_empty()) else { return Ok(()) };
    complete(host, channel_id, s(&parked, "turnId"), outcome)
}

/// `#steerEffect(channelId, task, request)`: true when the running turn took the correction (or the task changed
/// again meanwhile); false when the caller must stop the stale turn.
pub async fn steer_correction(host: &Arc<AgentHost>, channel_id: &str, task: &Value) -> AgentResult<bool> {
    let channels = store(host);
    let Some(request) = channels.message(channel_id, s(task, "requestMessageId"))? else { return Ok(false) };
    if request["message"]["attachments"].as_array().is_some_and(|attachments| !attachments.is_empty()) {
        return Ok(false);
    }
    let task_revision = revision(task);
    let Some(running) = channels.assignments(channel_id)?.into_iter().find(|item| {
        item["taskId"] == task["id"]
            && item["agentId"] == task["ownerAgentId"]
            && item["state"] == "running"
            && !s(item, "turnId").is_empty()
            && item["taskRevision"].as_i64().unwrap_or(0) < task_revision
    }) else {
        return Ok(false);
    };
    let turn_id = s(&running, "turnId").to_string();
    let agent_id = s(&running, "agentId").to_string();
    let Some(agent) = host.store()?.get(&agent_id).map(Value::Object) else { return Ok(false) };
    let thread_id = channels.context(channel_id, &agent_id)?.thread_id;
    let origin_id = task["sourceMessageIds"].get(0).and_then(Value::as_str).unwrap_or_default();
    let origin = if origin_id.is_empty() || origin_id == s(task, "requestMessageId") { Some(request.clone()) } else { channels.message(channel_id, origin_id)? };
    let text = format!("{CORRECTION_PREFIX}\n\n{}", assignment_text(task, Some(&request), origin.as_ref()));
    if current_revision(host, channel_id, s(task, "id"))? != Some(task_revision) {
        return Ok(true);
    }
    let Some(mut current) = assignment(host, channel_id, s(&running, "id"))?.filter(|item| item["state"] == "running") else {
        return Ok(false);
    };
    let correction = host.channels().dispatch.correct(s(&running, "id"));
    current["pendingRevision"] = json!(task_revision);
    channels.update(&channels.channel(channel_id)?, ChannelChange { assignments: vec![current], ..ChannelChange::default() }, None)?;
    let outcome = send(host, &agent, &thread_id, &turn_id, s(task, "requestMessageId"), &text).await;
    drop(correction);
    if current_revision(host, channel_id, s(task, "id"))? != Some(task_revision) {
        complete_parked(host, channel_id, s(&running, "id"), task_revision)?;
        return Ok(true);
    }
    let Some(mut latest) = assignment(host, channel_id, s(&running, "id"))? else { return Ok(false) };
    if matches!(outcome, Outcome::Uncertain) {
        let mut paused = task.clone();
        paused["state"] = json!("paused");
        paused["error"] = json!(UNCONFIRMED);
        channels.update(&channels.channel(channel_id)?, ChannelChange { tasks: vec![paused], ..ChannelChange::default() }, None)?;
        complete_parked(host, channel_id, s(&running, "id"), task_revision)?;
        publish(host, channel_id)?;
        return Ok(true);
    }
    let pending_outcome = latest["pendingOutcome"].as_str().filter(|outcome| !outcome.is_empty()).map(str::to_string);
    let accepted = matches!(outcome, Outcome::Accepted);
    if accepted {
        latest["taskRevision"] = json!(task_revision);
    }
    latest["pendingRevision"] = Value::Null;
    latest["pendingOutcome"] = Value::Null;
    let tasks = if accepted {
        let mut resumed = task.clone();
        resumed["state"] = json!("running");
        vec![resumed]
    } else {
        Vec::new()
    };
    channels.update(&channels.channel(channel_id)?, ChannelChange { assignments: vec![latest], tasks, ..ChannelChange::default() }, None)?;
    if let Some(pending_outcome) = pending_outcome {
        complete(host, channel_id, &turn_id, &pending_outcome)?;
    }
    publish(host, channel_id)?;
    Ok(accepted)
}

/// The hook `steer(agentId, threadId, turnId, messageId, text)`: the `turn/steer` request on the channel session.
async fn send(host: &Arc<AgentHost>, agent: &Value, thread_id: &str, turn_id: &str, message_id: &str, text: &str) -> Outcome {
    let agent_id = s(agent, "id");
    if let Err(error) = host.engine_call("runtime:turns.keepChannelTurnAnswers", json!({ "turnId": turn_id })).await {
        tracing::warn!(agent_id, error = %error.message, "The answers of the channel turn were not kept.");
    }
    let provider = crate::providers::runtime::provider_for_agent(agent);
    let session = host
        .with_db(|db| codebot_db::thread_misc::ProviderSessions::new(db).active(thread_id, &provider))
        .ok()
        .and_then(Result::ok)
        .flatten()
        .and_then(|session| session["externalSessionId"].as_str().map(str::to_string));
    let providers = host.providers();
    let client = providers.client_for_agent(agent).and_then(|shared| providers.runtime_client(&shared));
    let (Some(session), Some(client)) = (session, client) else { return Outcome::Rejected };
    let release = || {
        let released = crate::attention::step(host, |registry, ports| registry.release_for_user_message(ports, agent_id, thread_id, turn_id));
        if let Err(error) = released {
            tracing::warn!(agent_id, error = %error.message, "The questions of the turn were not released.");
        }
    };
    let steer_first = provider == "claude";
    if !steer_first {
        release();
    }
    let params = json!({
        "threadId": session,
        "expectedTurnId": turn_id,
        "clientUserMessageId": message_id,
        "input": [{ "type": "text", "text": text }],
    });
    let answer = client.request("turn/steer", params, None).await;
    if steer_first {
        release();
    }
    match answer {
        Ok(record) if record.is_object() => Outcome::Accepted,
        Ok(_) => Outcome::Rejected,
        Err(failure) if failure.is_timeout() => Outcome::Uncertain,
        Err(failure) => {
            tracing::warn!(agent_id, error = %failure.message(), "A channel correction was not steered into the running turn.");
            Outcome::Rejected
        }
    }
}
