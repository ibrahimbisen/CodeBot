//! `agent:stop-subagents` and `agent:read-subagent-transcript`: the person stops one subagent, or reads its full
//! transcript, from the background work list. Stop works for Claude (task IDs) and Codex (the IDs of the child threads).
//! The transcript works for Claude only: another provider says that it does not implement the request, and the screen
//! shows no button for it. The channels are local: a joined server's chat does
//! not get them (no route, no capability).
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::{IDENTIFIER_LIMIT, object, require_string, scoped_payload};
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::sync::Arc;

pub const STOP_SUBAGENTS: &str = "agent:stop-subagents";
pub const READ_SUBAGENT_TRANSCRIPT: &str = "agent:read-subagent-transcript";
pub const METHODS: &[&str] = &[STOP_SUBAGENTS, READ_SUBAGENT_TRANSCRIPT];

const TASK_LIMIT: usize = 24;

/// `{ agentId, taskIds }`: at most 24 task IDs (the most subagents of one list).
pub fn parse_stop_subagents(value: &Value) -> AgentResult<(String, Vec<String>)> {
    let Some(record) = object(value) else {
        return Err(AgentError::invalid("Invalid subagent stop request."));
    };
    let agent_id = require_string(record.get("agentId"), "agentId", IDENTIFIER_LIMIT)?;
    let list = record.get("taskIds").and_then(Value::as_array).filter(|list| !list.is_empty() && list.len() <= TASK_LIMIT);
    let Some(list) = list else { return Err(AgentError::invalid("taskIds is required.")) };
    let ids = list.iter().map(|id| require_string(Some(id), "taskIds", IDENTIFIER_LIMIT)).collect::<AgentResult<Vec<_>>>()?;
    Ok((agent_id, ids))
}

/// `{ agentId, taskId }`.
pub fn parse_read_subagent_transcript(value: &Value) -> AgentResult<(String, String)> {
    let Some(record) = object(value) else {
        return Err(AgentError::invalid("Invalid subagent transcript request."));
    };
    Ok((
        require_string(record.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        require_string(record.get("taskId"), "taskId", IDENTIFIER_LIMIT)?,
    ))
}

async fn ask(host: &Arc<AgentHost>, agent_id: &str, method: &str, params: Value) -> AgentResult<Value> {
    let agent = host.store()?.existing(agent_id)?;
    let client = host.providers().require_ready_client_for_agent(&Value::Object(agent.clone())).map_err(AgentError::from)?;
    crate::delivery::provider_request(host, &client, method, params).await
}

/// Codex: a card is a child thread. Its running turn is interrupted; the turn of the main agent goes on. The Codex
/// provider stops the helpers of that child with it.
async fn stop_codex_children(host: &Arc<AgentHost>, agent_id: &str, ids: &[String]) -> AgentResult<()> {
    let mut stopped = 0;
    let mut first_failure = None;
    for id in ids {
        let Some((turn_id, client)) = host.turns().codex_child_turn(host, agent_id, id) else { continue };
        match crate::delivery::provider_request(host, &client, "turn/interrupt", json!({ "threadId": id, "turnId": turn_id })).await {
            Ok(_) => stopped += 1,
            Err(error) => first_failure = first_failure.or(Some(error)),
        }
    }
    match first_failure {
        Some(error) if stopped == 0 => Err(error),
        _ => Ok(()),
    }
}

/// `agent:stop-subagents`: a subagent or a background command of the agent, by its task.
pub async fn stop(host: &Arc<AgentHost>, agent_id: &str, task_ids: &[String]) -> AgentResult<()> {
    let provider = host.store()?.existing(agent_id)?.get("provider").and_then(Value::as_str).unwrap_or_default().to_string();
    if provider == "codex" {
        return stop_codex_children(host, agent_id, task_ids).await;
    }
    ask(host, agent_id, "codebot/subagents/stop", json!({ "taskIds": task_ids })).await.map(drop)
}

/// Registers the channels.
pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let stopping = Arc::clone(host);
    registry.register(STOP_SUBAGENTS, move |call| {
        let host = Arc::clone(&stopping);
        async move {
            host.remember(&call);
            let (agent_id, task_ids) = parse_stop_subagents(&scoped_payload(&call.params)?)?;
            host.run(move |host| async move { stop(&host, &agent_id, &task_ids).await }).await??;
            Ok(Value::Null)
        }
    });
    let reading = Arc::clone(host);
    registry.register(READ_SUBAGENT_TRANSCRIPT, move |call| {
        let host = Arc::clone(&reading);
        async move {
            host.remember(&call);
            let (agent_id, task_id) = parse_read_subagent_transcript(&scoped_payload(&call.params)?)?;
            Ok(host
                .run(move |host| async move { ask(&host, &agent_id, "codebot/subagents/transcript", json!({ "taskId": task_id })).await })
                .await??)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_request_needs_an_agent_and_one_to_24_task_ids() {
        assert!(parse_stop_subagents(&json!({ "agentId": "a", "taskIds": ["t1", "t2"] })).is_ok());
        assert!(parse_stop_subagents(&json!({ "agentId": "a", "taskIds": [] })).is_err());
        assert!(parse_stop_subagents(&json!({ "agentId": "a" })).is_err());
        assert!(parse_stop_subagents(&json!({ "agentId": "a", "taskIds": vec!["t"; 25] })).is_err());
        assert!(parse_read_subagent_transcript(&json!({ "agentId": "a", "taskId": "t" })).is_ok());
    }
}
