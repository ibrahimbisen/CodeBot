//! The boot route: `#boot` of `AgentService` (the TypeScript `BootRecovery` of `src/backend/agent/boot-recovery.ts`)
//! over the Rust boot engine (`runtime:boot.*`), and the hooks of its constructor in `agent-service.ts` that are
//! AgentService code.
//!
//! The TypeScript methods are synchronous (`recoverPersistedTurns`, `orphanDeliveriesOf`, ...) or Effects
//! (`reconcileUnresolvedDeliveries`); here each is an engine request that the caller waits for, except the read
//! `hasOrphanedOwnChatDelivery`, which reads the boot state at once
//! ([`codebot_runtime::host_ports::engines::Engines::boot_read`]): a drain port asks it while the drain request holds
//! the engine lock that boot recovery shares.
//!
//! Owner: AGENT-ENGINES.
use super::workspace::session_working_folder;
use super::{InlinePorts, port_now, reply_result, start_engines};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::ports::Answer;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// One `runtime:boot.<method>` request.
async fn request(host: &Arc<AgentHost>, method: &str, params: Value) -> AgentResult<Value> {
    start_engines(host).await?;
    // The boot engine holds the agent engine, as a drain request does (see `drain::ask`).
    let _engine = super::drain::agent_engine_busy(host);
    let reply = host
        .engine_call(&format!("runtime:boot.{method}"), params)
        .await
        .map_err(|error| AgentError::new(error.message))?;
    reply_result(host, "boot", method, &reply)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
}

/// `recoverPersistedTurns()`: every unresolved message counts as orphaned, and the turns that the database still
/// shows active are closed (at the app's start).
pub async fn recover_persisted_turns(host: &Arc<AgentHost>) -> AgentResult<()> {
    request(host, "recoverPersistedTurns", json!({ "now": now_ms() })).await.map(drop)
}

/// `orphanDeliveriesOf(provider, runsOnOwnProcess)`: `own_process_agents` are the agents for which
/// `runsOnOwnProcess(agentId)` is true.
pub async fn orphan_deliveries_of(host: &Arc<AgentHost>, provider: &str, own_process_agents: &[String]) -> AgentResult<()> {
    request(host, "orphanDeliveriesOf", json!({ "provider": provider, "ownProcessAgents": own_process_agents }))
        .await
        .map(drop)
}

/// `orphanDeliveriesOfAgent(agentId)`.
pub async fn orphan_deliveries_of_agent(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    request(host, "orphanDeliveriesOfAgent", json!({ "agentId": agent_id })).await.map(drop)
}

/// `reconcileUnresolvedDeliveries(ownChatAgentId?)`.
pub async fn reconcile_unresolved_deliveries(host: &Arc<AgentHost>, own_chat_agent: Option<&str>) -> AgentResult<()> {
    let mut folders = Map::new();
    for agent in host.store()?.list() {
        let agent = Value::Object(agent);
        if let (Some(id), Some(folder)) = (agent["id"].as_str(), session_working_folder(host, &agent)) {
            folders.insert(id.to_string(), json!(folder));
        }
    }
    let params = json!({ "ownChatAgent": own_chat_agent, "now": now_ms(), "workingFolders": folders });
    request(host, "reconcileUnresolvedDeliveries", params).await.map(drop)
}

/// `hasOrphanedOwnChatDelivery(agentId)`, at once (on the agent thread; from another thread it waits for it).
pub fn has_orphaned_own_chat_delivery(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    let agent = agent_id.to_string();
    host.run_blocking(move |host| {
        let engines = host.engines()?;
        engines
            .boot_read(&mut InlinePorts { host: &host, scope: "boot" }, |boot, ports| boot.has_orphaned_own_chat_delivery(ports, &agent))
            .map_err(|error| AgentError::new(super::drain::turn_error_text(error)))
    })?
}

/// Registers the boot scope's answers of this route: the hooks that are AgentService code.
pub(super) fn register_hooks(host: &Arc<AgentHost>) {
    let ports = host.ports();
    let scope = "boot";
    let weak = Arc::downgrade(host);
    ports.answer(scope, "hooks.emitError", port_now(&weak, |host, request| {
        super::drain::emit_error_port(host, request);
        Ok(Value::Null)
    }));
    ports.answer(scope, "hooks.turnFailed", port_now(&weak, |host, request| {
        let text = |index: usize| request.arg(index).as_str().unwrap_or_default();
        host.turns().mark_failed_turn(host, text(0), text(1));
        Ok(Value::Null)
    }));
    let weak = Arc::downgrade(host);
    ports.answer_async(scope, "hooks.continuesAfterProviderExit", move |request| {
        let weak = weak.clone();
        let text = |index: usize| request.arg(index).as_str().unwrap_or_default().to_string();
        let (agent_id, turn_id) = (text(0), text(1));
        let delivery_ids: Vec<String> =
            request.arg(2).as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        Answer::Later(Box::pin(async move {
            let host = weak.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message)?;
            let continues = host.turns().continues_after_provider_exit(&host, &agent_id, &turn_id, &delivery_ids).await;
            Ok(json!(continues))
        }))
    });
}
