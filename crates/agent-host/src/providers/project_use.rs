//! `projectProviderUse()` of `src/backend/projects/project-context.ts`: the provider rules of the agents' projects.
//! A project can turn a provider on or off for its agents and leave accounts out of its pool.
//!
//! The project service sets the source. Until it is set, no project has a rule (`NO_PROJECT_PROVIDER_USE`): nothing is
//! blocked, nothing is forced on and every account may be used.
use serde_json::Value;
use std::sync::{Arc, PoisonError, RwLock};

/// `ProjectProviderUseSource`, with the chat runtime of a project chat (`setChatRuntimeSource`).
pub trait ProjectProviderUseSource: Send + Sync {
    /// `block(agentId, provider, accountId)`: the refusal text. `globally_on` is `providerGloballyOn(provider)`.
    fn block(&self, agent_id: &str, provider: &str, account_id: Option<&str>, globally_on: bool) -> Option<String>;
    fn forces_on(&self, agent_id: &str, provider: &str) -> bool;
    fn account_on(&self, agent_id: &str, provider: &str, account_id: &str) -> bool;
    /// `chatRuntimeOverride(agentId, taskId)`: the runtime chosen for a project chat, or `null`.
    fn chat_runtime(&self, agent_id: &str, task_id: &str) -> Value;
}

static SOURCE: RwLock<Option<Arc<dyn ProjectProviderUseSource>>> = RwLock::new(None);

/// `setProjectProviderUseSource(source)`: `None` is `NO_PROJECT_PROVIDER_USE`.
pub fn set_project_provider_use_source(next: Option<Arc<dyn ProjectProviderUseSource>>) {
    *SOURCE.write().unwrap_or_else(PoisonError::into_inner) = next;
}

fn source() -> Option<Arc<dyn ProjectProviderUseSource>> {
    SOURCE.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// `projectProviderUse().block(agentId, provider, accountId)`.
pub fn block(agent_id: &str, provider: &str, account_id: Option<&str>, globally_on: impl FnOnce() -> bool) -> Option<String> {
    source()?.block(agent_id, provider, account_id, globally_on())
}

/// `projectProviderUse().forcesOn(agentId, provider)`.
pub fn forces_on(agent_id: &str, provider: &str) -> bool {
    source().is_some_and(|source| source.forces_on(agent_id, provider))
}

/// `projectProviderUse().accountOn(agentId, provider, accountId)`.
pub fn account_on(agent_id: &str, provider: &str, account_id: &str) -> bool {
    source().is_none_or(|source| source.account_on(agent_id, provider, account_id))
}

/// `chatRuntimeOverride(agentId, taskId)`.
pub fn chat_runtime(agent_id: &str, task_id: &str) -> Value {
    source().map_or(Value::Null, |source| source.chat_runtime(agent_id, task_id))
}

/// `projectProvidersChanged()` of the agent service options: the app's reaction when a project turned a provider on
/// or off (`providerRuntimes.providerUseChanged()`).
pub type ProvidersChanged = Arc<dyn Fn() + Send + Sync>;

static CHANGED: RwLock<Option<ProvidersChanged>> = RwLock::new(None);

/// Sets the reaction of [`providers_changed`].
pub fn set_project_providers_changed(next: Option<ProvidersChanged>) {
    *CHANGED.write().unwrap_or_else(PoisonError::into_inner) = next;
}

/// Calls the app's reaction, if any.
pub fn providers_changed() {
    let changed = CHANGED.read().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(changed) = changed {
        changed();
    }
}
