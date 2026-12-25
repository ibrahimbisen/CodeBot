//! The provider runtime's hooks in the host: the `hooks:` block of `new ProviderRuntime({...})` in
//! `src/backend/agent-service.ts` (975-1183), over the parts of the host that have them.
//!
//! [`super::runtime::ProviderRuntime::attach_host`] installs them, so the runtime of a host asks the host's agents,
//! turns, queues and attention. `bindClient` is the host's client reader ([`crate::client_reader::bind`], set by
//! `install_parts`).
//!
//! The hooks that ask the state answer at once from any thread. The hooks that change the state run their work on the
//! agent thread ([`AgentHost::spawn`], or [`AgentHost::run`] when the runtime waits for them).
//!
//! Not in the host (each step logs nothing and is skipped; the owners are in `status/agent-prov.md`):
//! `#boot.backfillProviderHistory()` ([`crate::engine_routes::backfill`]), `#warmGenerations.ownerStopped`
//! (RT-WIRE3) and `#profileClients.usesProvider` (none: no profile client in the host). The custom endpoint hooks
//! (`captureConfigRevision`, `endpointsPending`, `onModelsRelisted`, `onProviderActivated`) are
//! [`crate::custom_endpoints`].
//!
//! Owner: AGENT-PROV.
use super::client::ClientHandle;
use super::{BoxFuture, ProviderHooks};
use crate::error::AgentResult;
use crate::host::{AgentHost, ReportedError};
use crate::ports::SharedClient;
use crate::store::Agent;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

/// The hooks of the provider runtime of one host.
pub struct HostProviderHooks {
    host: Weak<AgentHost>,
}

impl HostProviderHooks {
    pub fn new(host: Weak<AgentHost>) -> Self {
        Self { host }
    }

    fn host(&self) -> Option<Arc<AgentHost>> {
        self.host.upgrade()
    }
}

/// `providerForAgent(agent)`.
fn provider_of(agent: &Agent) -> &str {
    agent.get("provider").and_then(Value::as_str).unwrap_or_default()
}

fn id_of(agent: &Agent) -> String {
    crate::store::agent::id(agent).to_string()
}

/// The agents of the store, none when the store did not start.
fn agents(host: &AgentHost) -> Vec<Agent> {
    host.store().map(|store| store.list()).unwrap_or_default()
}

/// `#runsTurn(agentId)`.
fn runs_turn(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    crate::conversation::runs_turn(host, agent_id).unwrap_or(false)
}

/// `#emitError(code, failure)` of a failed step.
fn report(host: &Arc<AgentHost>, code: &str, error: &crate::error::AgentError, agent_id: Option<&str>) {
    host.emit_error(code, &ReportedError::error(error.message.clone(), None), agent_id, None, None);
}

/// `#emitProviderQueues(provider)`: the queue of each agent of `provider` that has queued deliveries.
fn emit_provider_queues(host: &Arc<AgentHost>, provider: &str) {
    for agent in agents(host) {
        if provider_of(&agent) != provider {
            continue;
        }
        let id = id_of(&agent);
        let queued = host.mailbox().with(|store| store.queued_delivery_ids(&id));
        if !queued.is_empty() {
            crate::mailbox::sync::emit_queue(host, &id);
        }
    }
}

/// `#refreshHeldAgents()`.
fn refresh_held_agents(host: &Arc<AgentHost>) {
    if !host.usage_limits().limited_agents().is_empty() {
        crate::status::emit_runtime_snapshot(host);
    }
}

/// `#attention.clearPrompts(client)`, `clearBrowserTakeovers(client)`, `clearApprovals(client)`.
fn clear_attention(host: &Arc<AgentHost>, client: &SharedClient) {
    let name = crate::attention::client_id(host, client);
    let cleared = crate::attention::step(host, |registry, ports| {
        registry.clear_prompts(ports, Some(&name));
        registry.clear_browser_takeovers(ports, Some(&name));
        registry.clear_approvals(ports, Some(&name));
    });
    if let Err(error) = cleared {
        tracing::warn!(error = %error.message, "The requests of a stopped provider could not be cleared.");
    }
}

/// `onProvidersReady`: the work of the tasks that are gone ends, the unresolved deliveries are settled, then (always)
/// every agent's queue drains and the edit holds wake.
async fn providers_ready(host: &Arc<AgentHost>) -> AgentResult<()> {
    match crate::threads::tasks::end_work_of_gone_tasks(host).await {
        Ok(agent_ids) => {
            for id in agent_ids {
                crate::mailbox::sync::emit_queue(host, &id);
            }
        }
        Err(failure) => report(host, "delivery_reconcile_failed", &failure, None),
    }
    if let Err(failure) = crate::engine_routes::boot::reconcile_unresolved_deliveries(host, None).await {
        report(host, "delivery_reconcile_failed", &failure, None);
    }
    if let Err(failure) = crate::channels::recover::recover(host) {
        tracing::warn!(error = %failure.message, "The open channel work could not be settled.");
    }
    crate::channel_routines::reconcile_all(host);
    crate::engine_routes::backfill::start_event_compaction(host);
    let ids: Vec<String> = agents(host).iter().map(id_of).collect();
    crate::engine_routes::drain::schedule_drains(host, &ids);
    for agent_id in host.mailbox().with(|store| store.agents_with_edit_holds()) {
        crate::mailbox::queue_controls::wake_after_edit_hold(host, &agent_id);
    }
    Ok(())
}

/// `onAgentClientLost(agentId, client)`: as [`provider_lost`], for the own process of one agent. A shared process starts
/// again by itself; an own process starts at the agent's next turn, so the work is settled here.
async fn agent_client_lost(host: Arc<AgentHost>, agent_id: String, client: SharedClient) {
    clear_attention(&host, &client);
    if let Err(error) = crate::engine_routes::boot::orphan_deliveries_of_agent(&host, &agent_id).await {
        tracing::warn!(agent_id, error = %error.message, "The deliveries of a lost process could not be orphaned.");
    }
    host.compaction().client_ended(&host, &client);
    host.idle_sessions().client_stopped(&client);
    host.turns().interrupt_turns_of(&host, client, true).await;
    let mut waiting = vec![agent_id.clone()];
    for requester in requesters_of(&host, &agent_id) {
        if !waiting.contains(&requester) {
            waiting.push(requester);
        }
    }
    if let Err(failure) = crate::engine_routes::boot::reconcile_unresolved_deliveries(&host, None).await {
        report(&host, "delivery_reconcile_failed", &failure, Some(&agent_id));
    } else if let Err(failure) = crate::channels::recover::settle_agent_deliveries(&host, &agent_id) {
        report(&host, "delivery_reconcile_failed", &failure, Some(&agent_id));
    }
    crate::engine_routes::drain::schedule_drains(&host, &waiting);
}

/// The agents that asked for the unfinished deliveries of `agent_id`.
fn requesters_of(host: &Arc<AgentHost>, agent_id: &str) -> Vec<String> {
    let unresolved = host.mailbox().with(|store| store.unresolved_deliveries()).unwrap_or_default();
    unresolved
        .iter()
        .map(|context| &context["delivery"])
        .filter(|delivery| delivery["recipientAgentId"] == agent_id && delivery["sender"]["kind"] == "agent")
        .filter_map(|delivery| delivery["sender"]["agentId"].as_str().map(str::to_string))
        .collect()
}

fn registry_step<T: Send + 'static>(
    host: &Arc<AgentHost>,
    client: &Arc<ClientHandle>,
    step: impl FnOnce(&mut codebot_runtime::thread_registry::ThreadRegistry, &str) -> T,
) -> Option<T> {
    let name = crate::attention::client_id(host, &client.shared());
    host.conversation().with(host, |runtime| step(&mut runtime.registry, &name)).ok()
}

/// `onProviderLost(client)`: the deliveries of the provider's agents become orphans, its compactions, idle sessions and
/// requests end, and its turns stop (the recoverable ones stay recoverable).
async fn provider_lost(host: Arc<AgentHost>, provider: String, client: SharedClient) {
    let own_process: Vec<String> = agents(&host)
        .iter()
        .map(id_of)
        .filter(|id| host.providers().runs_on_own_process(id))
        .collect();
    if let Err(error) = crate::engine_routes::boot::orphan_deliveries_of(&host, &provider, &own_process).await {
        tracing::warn!(provider = provider.as_str(), error = %error.message, "The deliveries of a lost provider could not be orphaned.");
    }
    host.compaction().client_ended(&host, &client);
    host.idle_sessions().client_stopped(&client);
    clear_attention(&host, &client);
    host.turns().interrupt_turns_of(&host, client, true).await;
}

/// `onClientStopped(client)`.
async fn client_stopped(host: Arc<AgentHost>, client: SharedClient) {
    clear_attention(&host, &client);
    host.compaction().client_ended(&host, &client);
    host.idle_sessions().client_stopped(&client);
    host.turns().interrupt_turns_of(&host, client, false).await;
}

impl ProviderHooks for HostProviderHooks {
    fn on_providers_ready(&self) -> BoxFuture<Result<(), String>> {
        let host = self.host();
        Box::pin(async move {
            let Some(host) = host else { return Ok(()) };
            // Not awaited: a drain request holds the agent engine lock while it starts a provider client, and the
            // start calls this hook; `providers_ready` asks boot recovery for that same lock. Waiting here made
            // the drain and the recovery wait for each other until the lock wait ended (180 s, log 2026-12-15
            // 21:53:55 to 21:56:55). Its errors are reported inside (`delivery_reconcile_failed`).
            host.spawn(|host| async move {
                if let Err(failure) = providers_ready(&host).await {
                    tracing::warn!(error = %failure.message, "The work after the providers were ready failed.");
                }
            });
            Ok(())
        })
    }

    fn on_provider_lost(&self, client: &Arc<ClientHandle>) {
        let Some(host) = self.host() else { return };
        let provider = client.provider().to_string();
        let shared = client.shared();
        host.spawn(move |host| provider_lost(host, provider, shared));
    }

    fn on_client_stopped(&self, client: &Arc<ClientHandle>) -> BoxFuture<()> {
        let host = self.host();
        let shared = client.shared();
        Box::pin(async move {
            let Some(host) = host else { return };
            let _ = host.run(move |host| client_stopped(host, shared)).await;
        })
    }

    fn on_agent_client_lost(&self, agent_id: &str, client: &Arc<ClientHandle>) {
        let Some(host) = self.host() else { return };
        let (agent_id, shared) = (agent_id.to_string(), client.shared());
        host.spawn(move |host| agent_client_lost(host, agent_id, shared));
    }

    fn on_account_signed_in(&self, provider: &str, account_id: &str) {
        let Some(host) = self.host() else { return };
        let (provider, account_id) = (provider.to_string(), account_id.to_string());
        host.spawn(move |host| async move { host.usage_limits().credential_changed(&provider, Some(&account_id)) });
    }

    fn after_idle_check(&self) -> BoxFuture<()> {
        let host = self.host();
        Box::pin(async move {
            let Some(host) = host else { return };
            let _ = host.run(|host| async move { crate::lifecycle::removal::delete_released_folders(&host).await }).await;
        })
    }

    fn release_person_waits(&self, provider: &str) {
        let Some(host) = self.host() else { return };
        let provider = provider.to_string();
        host.spawn(move |host| async move {
            if let Err(error) = crate::attention::step(&host, |registry, ports| registry.detach_prompts_of(ports, &provider)) {
                tracing::warn!(error = %error.message, "The questions of a provider could not leave their turns.");
            }
        });
    }

    fn end_dropped_turns(&self, provider: &str) {
        let Some(host) = self.host() else { return };
        let provider = provider.to_string();
        host.spawn(move |host| async move {
            if let Err(error) = crate::delivery::end_dropped_turns(&host, &provider).await {
                tracing::warn!(error = %error.message, "The turns that a provider does not run could not end.");
            }
        });
    }

    fn unload_client_threads(&self, client: &Arc<ClientHandle>) {
        let Some(host) = self.host() else { return };
        registry_step(&host, client, |registry, name| registry.unload_client_threads(name));
    }

    fn client_threads(&self, client: &Arc<ClientHandle>) -> Vec<String> {
        let Some(host) = self.host() else { return Vec::new() };
        registry_step(&host, client, |registry, name| registry.client_threads(name)).unwrap_or_default()
    }

    fn is_stopping(&self) -> bool {
        self.host().is_some_and(|host| host.is_stopping())
    }

    fn is_provider_busy(&self, provider: &str) -> bool {
        let Some(host) = self.host() else { return false };
        host.providers().profile_clients().uses_provider(provider)
            || crate::engine_routes::drain::has_starting_deliveries(&host, provider).unwrap_or(false)
            || agents(&host).iter().any(|agent| provider_of(agent) == provider && runs_turn(&host, &id_of(agent)))
    }

    fn is_provider_busy_apart_from(&self, provider: &str, agent_id: &str) -> Option<bool> {
        let host = self.host()?;
        Some(host.providers().profile_clients().uses_provider(provider) || agents(&host).iter().any(|agent| {
            let id = id_of(agent);
            id != agent_id
                && provider_of(agent) == provider
                && (runs_turn(&host, &id)
                    || host
                        .mailbox()
                        .with(|store| store.starting_deliveries_for_agent(&id, None))
                        .is_ok_and(|starting| !starting.is_empty()))
        }))
    }

    fn is_agent_busy(&self, agent_id: &str) -> bool {
        self.host().is_some_and(|host| runs_turn(&host, agent_id))
    }

    fn agent_name(&self, agent_id: &str) -> Option<String> {
        let host = self.host()?;
        let agent = agents(&host).into_iter().find(|agent| id_of(agent) == agent_id)?;
        agent.get("name").and_then(serde_json::Value::as_str).map(str::to_owned)
    }

    fn agent_accounts(&self, provider: &str) -> Vec<String> {
        self.host().map_or_else(Vec::new, |host| {
            agents(&host)
                .iter()
                .filter(|agent| provider_of(agent) == provider)
                .map(|agent| super::account_use::account_of(agent))
                .filter(|account| !super::person_accounts::owned_by_person(account))
                .collect()
        })
    }

    fn is_provider_assigned(&self, provider: &str) -> bool {
        self.host().is_some_and(|host| {
            agents(&host).iter().any(|agent| {
                provider_of(agent) == provider && !super::project_use::forces_on(&id_of(agent), provider)
            })
        })
    }

    fn shared_root(&self) -> PathBuf {
        self.host()
            .and_then(|host| host.store().ok().map(|store| store.shared_root().to_path_buf()))
            .unwrap_or_default()
    }

    fn on_provider_resumed(&self, provider: &str) {
        let Some(host) = self.host() else { return };
        let provider = provider.to_string();
        host.spawn(move |host| async move {
            crate::engine_routes::drain::provider_resumed(&host, &provider);
            let ids: Vec<String> =
                agents(&host).iter().filter(|agent| provider_of(agent) == provider).map(id_of).collect();
            crate::engine_routes::drain::schedule_drains(&host, &ids);
            crate::engine_routes::limits::retry_held_moves(&host);
            emit_provider_queues(&host, &provider);
        });
    }

    fn on_provider_held(&self, provider: &str) {
        let Some(host) = self.host() else { return };
        let provider = provider.to_string();
        host.spawn(move |host| async move { emit_provider_queues(&host, &provider) });
    }

    fn on_accounts_changed(&self) {
        let Some(host) = self.host() else { return };
        host.spawn(|host| async move { crate::engine_routes::limits::retry_held_moves(&host) });
    }

    fn on_account_models_listed(&self, provider: &str, account_id: &str) {
        let Some(host) = self.host() else { return };
        let (provider, account_id) = (provider.to_owned(), account_id.to_owned());
        host.spawn(move |host| async move {
            crate::providers::unlisted_models::move_account_agents_off_unlisted_models(&host, &provider, &account_id).await;
        });
    }

    fn capture_config_revision(&self) -> u64 {
        self.host().map_or(0, |host| host.endpoints().committed_revision())
    }

    fn endpoints_pending(&self, harness: &str) -> Option<bool> {
        let host = self.host()?;
        Some(host.endpoints().pending(&host, harness))
    }

    fn on_models_relisted(&self, provider: &str, config_revision: u64) {
        let Some(host) = self.host() else { return };
        if super::drivers::is_custom_provider_harness(provider) {
            host.endpoints().clear_released(&host, provider, config_revision);
        }
    }

    fn on_provider_activated(&self, provider: &str, config_revision: u64) -> BoxFuture<Result<(), String>> {
        if let Some(host) = self.host() {
            let provider = provider.to_owned();
            host.spawn(move |host| async move {
                crate::custom_endpoints::provider_activated(&host, &provider, config_revision).await;
            });
        }
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_providers_unready(&self) {
        let Some(host) = self.host() else { return };
        host.spawn(|host| async move { refresh_held_agents(&host) });
    }

    fn clear_loaded_threads(&self) {
        let Some(host) = self.host() else { return };
        if let Err(error) = host.conversation().with(&host, |runtime| runtime.clear_loaded_threads()) {
            tracing::debug!(error = error.as_str(), "The loaded threads were not cleared: no conversation yet.");
        }
    }
}
