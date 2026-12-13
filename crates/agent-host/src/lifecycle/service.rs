//! The agent store's methods of the shared `AgentService` trait (`crates/app-services/src/agents.rs`): the other channel
//! groups call these (`service.listAgents()`, `service.sharedRoot`, `service.setAvatar(..)`, ...). Each one keeps the
//! TypeScript name, input and result and runs on the agent thread, as the channel handlers do.
//!
//! Owner: AGENT-STORE. `service.rs` has one forwarding line per method.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::Arc;

/// The text of a call that comes while the host is being dropped.
const STOPPED: &str = "The agent service has stopped.";

/// Runs `work` on the agent thread of `host` (the `&self` of the trait).
async fn on_agent_thread<T, F, Fut>(host: &AgentHost, work: F) -> AgentResult<T>
where
    T: Send + 'static,
    F: FnOnce(Arc<AgentHost>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = AgentResult<T>> + 'static,
{
    let host = host.arc().ok_or_else(|| AgentError::new(STOPPED))?;
    host.run(work).await?
}

/// `listAgents()`.
pub async fn list_agents(host: &AgentHost) -> AgentResult<Vec<Value>> {
    on_agent_thread(host, |host| async move {
        Ok(super::list_agents(&host)?.into_iter().map(Value::Object).collect())
    })
    .await
}

/// `listHiddenAgents()` ([`crate::admin::list_hidden_agents`]).
pub async fn list_hidden_agents(host: &AgentHost) -> AgentResult<Value> {
    on_agent_thread(host, |host| async move { crate::admin::list_hidden_agents(&host) }).await
}

/// `sharedRoot`: the agents' shared folder.
pub async fn shared_root(host: &AgentHost) -> AgentResult<PathBuf> {
    on_agent_thread(host, |host| async move { Ok(host.store()?.shared_root().to_path_buf()) }).await
}

/// `agentsLoaded`: the agent store has started (its list is the whole list).
pub fn agents_loaded(host: &AgentHost) -> bool {
    host.store().is_ok()
}

/// `setAvatar(agentId, image)`: the store saves the picture (or removes it), then `agents-changed`.
pub async fn set_avatar(host: &AgentHost, agent_id: &str, image: Option<(String, Vec<u8>)>) -> AgentResult<Value> {
    let agent_id = agent_id.to_string();
    on_agent_thread(host, move |host| async move {
        let store = host.store()?;
        let image = image.as_ref().map(|(mime_type, bytes)| (mime_type.as_str(), bytes.as_slice()));
        let agent = store.set_avatar(&agent_id, image)?;
        super::emit_agents_changed(&host)?;
        Ok(Value::Object(agent))
    })
    .await
}

/// `resolveAvatar(agentId)`: `{ path, mimeType, version }` of the uploaded picture, or none. The TypeScript store throws
/// for an unknown agent; the trait has no error here, so that is none too.
pub async fn resolve_avatar(host: &AgentHost, agent_id: &str) -> Option<Value> {
    let agent_id = agent_id.to_string();
    let resolved = on_agent_thread(host, move |host| async move { host.store()?.resolve_avatar(&agent_id) }).await;
    let avatar = resolved.ok()??;
    Some(json!({ "path": avatar.path.display().to_string(), "mimeType": avatar.mime_type, "version": avatar.version }))
}

/// `setMarketplaceSource(agentId, source)`: the store, then `agents-changed`.
pub async fn set_marketplace_source(host: &AgentHost, agent_id: &str, source: Value) -> AgentResult<Value> {
    let agent_id = agent_id.to_string();
    on_agent_thread(host, move |host| async move {
        let agent = host.store()?.set_marketplace_source(&agent_id, &source)?;
        super::emit_agents_changed(&host)?;
        Ok(Value::Object(agent))
    })
    .await
}

/// `adoptConversationReads(sourceMemberId, targetMemberId)`.
pub async fn adopt_conversation_reads(host: &AgentHost, source_member_id: &str, target_member_id: &str) -> AgentResult<()> {
    let (source, target) = (source_member_id.to_string(), target_member_id.to_string());
    on_agent_thread(host, move |host| async move { crate::reads::adopt_conversation_reads(&host, &source, &target) }).await
}

/// `notifyAgentsChanged()`: the held requests that an agent's new access now grants are answered, then
/// `agents-changed`.
pub async fn notify_agents_changed(host: &AgentHost) {
    let notified = on_agent_thread(host, |host| async move {
        crate::attention::step(&host, |registry, ports| registry.answer_granted_requests(ports))?;
        super::emit_agents_changed(&host)
    })
    .await;
    if let Err(error) = notified {
        tracing::warn!(error = %error.message, "The agents-changed event was not sent.");
    }
}

/// `deleteAgent(agentId)` ([`super::removal::delete_agent`]): the agent and its data, not its sidebar place.
pub async fn delete_agent(host: &AgentHost, agent_id: &str) -> AgentResult<()> {
    let agent_id = agent_id.to_string();
    on_agent_thread(host, move |host| async move { super::removal::delete_agent(&host, &agent_id).await }).await
}

/// `updateAgent(input, initiatingAgentId, queueWhileBusy)`: `#applyAgentUpdate(#withAccountModel(input), ..)` (the
/// update path of AGENT-PROV), then `#modelChosen(before, after)`.
pub async fn update_agent(
    host: &AgentHost,
    input: Value,
    initiating_agent_id: Option<&str>,
    queue_while_busy: bool,
) -> AgentResult<Value> {
    let initiating = initiating_agent_id.map(str::to_string);
    on_agent_thread(host, move |host| async move {
        let input = match input {
            Value::Object(fields) => fields,
            _ => Map::new(),
        };
        Ok(Value::Object(update(&host, input, initiating.as_deref(), queue_while_busy).await?))
    })
    .await
}

/// `AgentService.updateAgent(input, initiatingAgentId, queueWhileBusy)` on the agent thread, in
/// `endpoints.runExclusive`.
pub async fn update(
    host: &Arc<AgentHost>,
    input: Map<String, Value>,
    initiating_agent_id: Option<&str>,
    queue_while_busy: bool,
) -> AgentResult<crate::store::Agent> {
    let _endpoints = host.endpoints_exclusive().await;
    let agent_id = input.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
    let before = host.store()?.get(&agent_id);
    let input = crate::providers::agent_update::with_account_model(host, input)?;
    let after =
        crate::providers::agent_update::apply_agent_update(host, input, initiating_agent_id, None, queue_while_busy)
            .await?;
    model_chosen(host, before.as_ref(), &after);
    Ok(after)
}

/// `#modelChosen(before, after)`: when the chosen model (the pending runtime, else the agent's model) changed, the
/// usage-limit gate learns the new limit.
fn model_chosen(host: &AgentHost, before: Option<&crate::store::Agent>, after: &crate::store::Agent) {
    use crate::providers::failover::{agent_model_choice, same_model_choice, usage_limit_of};
    let chosen = |agent: &crate::store::Agent| -> Value {
        match agent.get("pendingRuntime") {
            Some(pending) if !pending.is_null() => pending.clone(),
            _ => agent_model_choice(&Value::Object(agent.clone())),
        }
    };
    let Some(before) = before else { return };
    let after_choice = chosen(after);
    if !same_model_choice(&chosen(before), &after_choice) {
        host.usage_limits().chosen(crate::store::agent::id(after), &usage_limit_of(&after_choice));
    }
}
