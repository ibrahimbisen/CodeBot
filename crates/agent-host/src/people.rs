use crate::error::AgentResult;
use crate::host::AgentHost;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;

pub fn person_account_rows(host: &AgentHost) -> Vec<Value> {
    host.providers().person_rows()
}

fn agent_ids(host: &Arc<AgentHost>) -> Vec<String> {
    host.store()
        .map(|store| store.list().into_iter().filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned)).collect())
        .unwrap_or_default()
}

pub fn people_changed(host: &Arc<AgentHost>) {
    crate::engine_routes::drain::schedule_drains(host, &agent_ids(host));
    crate::engine_routes::drain::retry_slot_waiters(host);
}

fn active_turns(host: &Arc<AgentHost>) -> Vec<(String, String, Option<String>, bool)> {
    host.conversation()
        .with(host, |runtime| {
            runtime
                .active_snapshots()
                .into_iter()
                .filter_map(|(agent_id, snapshot)| {
                    let turn_id = codebot_runtime::snapshot_cache::active_turn_id(&snapshot)?.to_owned();
                    let thread_id = snapshot.get("threadId").and_then(Value::as_str).map(str::to_owned);
                    let execution = runtime.is_execution_thread(thread_id.as_deref());
                    Some((agent_id, turn_id, thread_id, execution))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn working_agent_ids(host: &Arc<AgentHost>) -> Vec<String> {
    let mut seen = HashSet::new();
    active_turns(host).into_iter().filter_map(|(agent_id, ..)| seen.insert(agent_id.clone()).then_some(agent_id)).collect()
}

pub async fn stop_turns(host: &Arc<AgentHost>, agent_ids: &[String]) -> AgentResult<u32> {
    let mut stopped = 0;
    for (agent_id, turn_id, thread_id, execution) in active_turns(host) {
        if !agent_ids.contains(&agent_id) {
            continue;
        }
        let execution_thread = thread_id.filter(|_| execution);
        let result = crate::delivery::interrupt_execution(host, &agent_id, &turn_id, execution_thread.as_deref()).await;
        if let Err(error) = result {
            tracing::debug!(error = %error.message, "A member's turn did not stop.");
        }
        stopped += 1;
    }
    Ok(stopped)
}
