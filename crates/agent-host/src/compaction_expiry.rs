//! `AgentService.compactBeforeCacheExpiry(agentId, threadId)` (`src/backend/agent-service.ts`): when the prompt cache of an
//! idle thread is about to expire, the thread compacts its context now (the setting "Compact before the cache expires").
//! The runner's timer calls the hook; the core sets it ([`install`]).
//!
//! Not checked here: `client.holdsBackgroundWork` of the thread (the engine client has no direct call from this side).
use crate::host::AgentHost;
use crate::store::Agent;
use serde_json::Value;
use std::sync::Arc;

/// Sets the hook on the host's compaction.
pub fn install(host: &AgentHost) {
    host.compaction().set_compact_before_cache_expiry(Arc::new(|host, agent_id, thread_id| {
        let (agent_id, thread_id) = (agent_id.to_string(), thread_id.to_string());
        host.spawn(move |host| async move { compact(&host, &agent_id, &thread_id).await });
    }));
}

async fn compact(host: &Arc<AgentHost>, agent_id: &str, external_thread_id: &str) {
    match may_reserve(host, agent_id, external_thread_id).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            tracing::warn!(error, "The compaction before the prompt cache expires did not start.");
            return;
        }
    }
    let Some(runner) = host.compaction().runner().cloned() else { return };
    if runner.reserve(agent_id, external_thread_id, true, None, Some("cacheExpiry")) {
        runner.request(agent_id, external_thread_id).await;
    }
}

/// `#mayReserveCacheExpiryCompaction(agentId, externalThreadId)`.
async fn may_reserve(host: &Arc<AgentHost>, agent_id: &str, external_thread_id: &str) -> Result<bool, String> {
    let failed = |error: crate::error::AgentError| error.message;
    let Some(agent) = host.store().map_err(failed)?.get(agent_id) else { return Ok(false) };
    let providers = host.providers();
    let agent_value = Value::Object(agent.clone());
    if providers.client_for_agent(&agent_value).is_none()
        || providers.last_compaction_mode(&agent_value).as_deref() == Some("handoff")
        || !providers.agent_client_running(&agent_value)
    {
        return Ok(false);
    }
    let thread_id = host
        .conversation()
        .with(host, |runtime| runtime.public_thread_id(agent_id, external_thread_id))
        .map_err(|error| error.to_string())?;
    let provider = text(&agent, "provider");
    let agents = host.store().map_err(failed)?;
    let database = agents.database();
    let session = database
        .with(|db| codebot_db::thread_misc::ProviderSessions::new(db).active(&thread_id, &provider))
        .map_err(failed)?;
    if session.as_ref().and_then(|session| session["externalSessionId"].as_str()) != Some(external_thread_id) {
        return Ok(false);
    }
    let task_id = crate::threads::tasks::task_for_thread(host, &thread_id).map_err(failed)?;
    let main = text(&agent, "threadId") == thread_id;
    let task = match &task_id {
        Some(_) => !crate::threads::tasks::is_routine_thread_id(host, &thread_id).map_err(failed)?,
        None => false,
    };
    let channel = crate::threads::deps::channel_for_thread(host, &thread_id).map_err(failed)?;
    if !main && !task && !channel {
        return Ok(false);
    }
    if !host.usage_limits().may_drain(agent_id)
        || host.mailbox().with(|mailbox| mailbox.has_unfinished_delivery(agent_id))
        || !host.compaction().held_threads(agent_id).is_empty()
    {
        return Ok(false);
    }
    let loaded_turn = host
        .conversation()
        .with(host, |runtime| {
            let busy = |snapshot: Option<&Value>| {
                snapshot.and_then(|snapshot| snapshot["activeTurnId"].as_str().map(str::to_string)).is_some_and(|turn| !turn.is_empty())
            };
            busy(runtime.loaded_execution_snapshot(&thread_id)) || busy(runtime.working_snapshot(agent_id).as_ref())
        })
        .map_err(|error| error.to_string())?;
    if loaded_turn {
        return Ok(false);
    }
    let stored = database
        .with(|db| codebot_db::conversation_queries::read_active_turn_id(db.connection(), agent_id, Some(&thread_id)))
        .map_err(failed)?;
    if stored.is_some_and(|turn| !turn.is_empty()) {
        return Ok(false);
    }
    if main && crate::engine_routes::thread_calls::main_context_busy(host, &agent_value).await.map_err(failed)? {
        return Ok(false);
    }
    if let (true, Some(task_id)) = (task, task_id.as_deref())
        && crate::threads::deps::task_busy(host, agent_id, task_id).map_err(failed)?
    {
        return Ok(false);
    }
    Ok(true)
}

fn text(agent: &Agent, key: &str) -> String {
    agent.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}
