//! `CustomEndpoints` (`src/backend/agent/custom-endpoints.ts`): the models of the saved custom endpoints, the lock
//! that a custom endpoint change, a provider switch off and the model moves of the agents share, and the moves of the
//! agents off the models that an endpoint change removes.
//!
//! Not ported: `#warmGenerations.stopIdle` of `stopProfileClients` (no warm generations in the host) and
//! `logUnlistedEndpoints` of `onProviderActivated` (a log line only).
use crate::error::{AgentError, AgentResult};
use crate::host::{AgentHost, ReportedError};
use crate::providers::model_choice::{PICKER_PROVIDERS, custom_agent_id_of_model, new_agent_starting_model, preference, provider_available};
use crate::providers::runtime::provider_for_agent;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::OwnedMutexGuard;

const HARNESSES: [&str; 2] = ["opencode", "pi"];
const DEFAULT_HARNESS: &str = "opencode";
const DEFAULT_AGENT_PROVIDER: &str = "codex";
const REASONING_EFFORTS: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const PARTIAL_LIST_AT_START: [&str; 4] = ["grok", "opencode", "mistral", "acp"];
const PARTIAL_LIST_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Default)]
struct State {
    released: HashMap<String, HashMap<String, u64>>,
    revision: u64,
    committed_revision: u64,
    pending_moves: HashMap<String, PendingMove>,
    unlisted_at_last_start: HashMap<String, String>,
}

#[derive(Clone)]
struct PendingMove {
    endpoint_id: String,
    harness: String,
}

type Released = HashMap<String, Option<u64>>;

/// The endpoint state of one host.
#[derive(Default)]
pub struct CustomEndpoints {
    chain: Arc<tokio::sync::Mutex<()>>,
    state: Mutex<State>,
}

struct SavedEndpoint {
    id: String,
    name: String,
    harness: String,
    model_ids: Vec<String>,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn choice_key(provider: &str, model: &str) -> String {
    format!("{provider}\u{0}{model}")
}

fn is_reasoning_effort(value: &str) -> bool {
    REASONING_EFFORTS.contains(&value)
}

fn saves_model(saved: &[String], id: &str) -> bool {
    if saved.iter().any(|saved| saved == id) {
        return true;
    }
    match id.rfind('/') {
        Some(separator) if separator > 0 => {
            is_reasoning_effort(&id[separator + 1..]) && saved.iter().any(|saved| saved == &id[..separator])
        }
        _ => false,
    }
}

fn endpoint_of_model(model: &str) -> Option<&str> {
    model.find('/').filter(|separator| *separator > 0).map(|separator| &model[..separator])
}

fn is_agent_model(value: &str) -> bool {
    let length = value.encode_utf16().count();
    (1..=160).contains(&length)
        && value.starts_with(|first: char| first.is_ascii_alphanumeric())
        && value.chars().all(|letter| letter.is_ascii_alphanumeric() || "._:/[],=-".contains(letter))
}

fn composed_custom_model_id(provider_id: &str, model_id: &str) -> String {
    let plain = format!("{provider_id}/{model_id}");
    let escapable = |letter: char| letter.is_ascii_alphanumeric() || "._:/[],!#$%&()*+;<>?@^{|}~=-".contains(letter);
    if is_agent_model(&plain) || !model_id.chars().all(escapable) {
        return plain;
    }
    let escaped: String = model_id
        .chars()
        .map(|letter| if "!#$%&()*+;<>?@^{|}~=".contains(letter) { format!("={:X}", letter as u32) } else { letter.to_string() })
        .collect();
    format!("{provider_id}/{escaped}")
}

/// `savedCustomModelId(endpointId, harness, modelId)`.
fn saved_custom_model_id(endpoint_id: &str, harness: &str, model_id: &str) -> String {
    if harness == "pi" {
        codebot_providers::pi::client::encoded_model_id(&format!("{endpoint_id}/"), model_id)
    } else {
        composed_custom_model_id(endpoint_id, model_id)
    }
}

fn listed_model_ids(endpoint_id: &str, harness: &str, model_ids: &[String]) -> Vec<String> {
    model_ids.iter().map(|model_id| saved_custom_model_id(endpoint_id, harness, model_id)).collect()
}

fn saved_endpoints(host: &AgentHost) -> Vec<SavedEndpoint> {
    let context = host.providers().context();
    HARNESSES
        .iter()
        .flat_map(|harness| context.custom_providers(harness))
        .filter_map(|endpoint| {
            let id = text(&endpoint, "id")?.to_owned();
            let harness = text(&endpoint, "harness").unwrap_or(DEFAULT_HARNESS).to_owned();
            let model_ids = endpoint
                .get("models")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|model| text(model, "id").map(str::to_owned))
                .collect();
            let name = text(&endpoint, "name").unwrap_or(&id).to_owned();
            Some(SavedEndpoint { id, name, harness, model_ids })
        })
        .collect()
}

/// An endpoint as `customEndpoints()` of the tool router lists it; `loading`: its harness still has to read the last change.
pub(crate) struct ListedEndpoint {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) harness: String,
    pub(crate) loading: bool,
}

pub(crate) fn listed(host: &AgentHost) -> Vec<ListedEndpoint> {
    let endpoints = host.endpoints();
    saved_endpoints(host)
        .into_iter()
        .map(|saved| ListedEndpoint { loading: endpoints.waits(&saved.harness, &saved.id), id: saved.id, name: saved.name, harness: saved.harness })
        .collect()
}

/// `hooks.endpointHarness(endpointId)`.
fn endpoint_harness(host: &AgentHost, endpoint_id: &str) -> Option<String> {
    saved_endpoints(host).into_iter().find(|endpoint| endpoint.id == endpoint_id).map(|endpoint| endpoint.harness)
}

fn agents(host: &AgentHost) -> Vec<Value> {
    host.store().map(|store| store.list().into_iter().map(Value::Object).collect()).unwrap_or_default()
}

fn agent_id(agent: &Value) -> String {
    text(agent, "id").unwrap_or_default().to_owned()
}

fn agent_model(agent: &Value) -> &str {
    text(agent, "model").unwrap_or_default()
}

fn failure(error: &AgentError) -> ReportedError {
    ReportedError::from(error)
}

impl CustomEndpoints {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `#chain.withPermit`: the guard holds the chain until it drops.
    pub async fn exclusive(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.chain).lock_owned().await
    }

    fn released_empty(&self) -> bool {
        self.state().released.values().all(HashMap::is_empty)
    }

    fn released_at(&self, model_id: &str, provider: &str) -> Option<u64> {
        if !HARNESSES.contains(&provider) {
            return None;
        }
        let endpoint = endpoint_of_model(model_id)?;
        self.state().released.get(provider)?.get(endpoint).copied()
    }

    /// `serves(modelId, provider)`.
    pub fn serves(&self, model_id: &str, provider: &str) -> bool {
        self.released_at(model_id, provider).is_none()
    }

    /// `servesClient(modelId, provider, configRevision)`.
    pub fn serves_client(&self, host: &AgentHost, model_id: &str, provider: &str, config_revision: Option<u64>) -> bool {
        let Some(released_at) = self.released_at(model_id, provider) else { return true };
        let endpoint = model_id.find('/').map_or(model_id, |separator| &model_id[..separator]);
        if endpoint_harness(host, endpoint).as_deref() != Some(provider) {
            return false;
        }
        config_revision.unwrap_or_else(|| self.committed_revision()) >= released_at
    }

    /// `pending(harness)`.
    pub fn pending(&self, host: &AgentHost, harness: &str) -> bool {
        let ids: Vec<String> = self.state().released.get(harness).map(|released| released.keys().cloned().collect()).unwrap_or_default();
        ids.iter().any(|id| endpoint_harness(host, id).as_deref() == Some(harness))
    }

    /// `waits(harness, providerId)`.
    pub fn waits(&self, harness: &str, provider_id: &str) -> bool {
        self.state().released.get(harness).is_some_and(|released| released.contains_key(provider_id))
    }

    /// `committedRevision()`.
    pub fn committed_revision(&self) -> u64 {
        self.state().committed_revision
    }

    fn release(&self, host: &AgentHost, provider_id: &str, harness: &str) -> (Released, u64) {
        let saved = endpoint_harness(host, provider_id).unwrap_or_else(|| harness.to_owned());
        let mut state = self.state();
        state.revision += 1;
        let revision = state.revision;
        let previous: Released = HARNESSES
            .iter()
            .map(|target| (target.to_string(), state.released.get(*target).and_then(|released| released.get(provider_id).copied())))
            .collect();
        for target in [harness.to_owned(), saved].into_iter().collect::<HashSet<_>>() {
            state.released.entry(target).or_default().insert(provider_id.to_owned(), revision);
        }
        (previous, revision)
    }

    fn restore(&self, provider_id: &str, previous: &Released) {
        let mut state = self.state();
        for harness in HARNESSES {
            let released = state.released.entry(harness.to_owned()).or_default();
            match previous.get(harness).copied().flatten() {
                Some(revision) => released.insert(provider_id.to_owned(), revision),
                None => released.remove(provider_id),
            };
        }
    }

    fn commit(&self, revision: u64) {
        self.state().committed_revision = revision;
    }

    /// `clearReleased(harness, configRevision)`.
    pub fn clear_released(&self, host: &Arc<AgentHost>, harness: &str, config_revision: u64) {
        let changed = {
            let mut state = self.state();
            let Some(released) = state.released.get_mut(harness) else { return };
            let before = released.len();
            released.retain(|_, revision| *revision > config_revision);
            released.len() != before
        };
        if changed {
            models_changed(host);
        }
    }

    fn pending_move(&self, host: &AgentHost, agent: &Value) -> Option<PendingMove> {
        let id = agent_id(agent);
        let pending = self.state().pending_moves.get(&id).cloned()?;
        let applies = provider_for_agent(agent) != pending.harness
            && endpoint_of_model(agent_model(agent)) == Some(pending.endpoint_id.as_str())
            && endpoint_harness(host, &pending.endpoint_id).as_deref() == Some(pending.harness.as_str());
        if applies {
            return Some(pending);
        }
        self.state().pending_moves.remove(&id);
        None
    }

    /// `#pendingMove(agent) !== null`.
    pub fn has_pending_move(&self, host: &AgentHost, agent: &Value) -> bool {
        self.pending_move(host, agent).is_some()
    }

    fn waiting_for(&self, host: &AgentHost, harness: &str) -> Vec<Value> {
        agents(host).into_iter().filter(|agent| self.pending_move(host, agent).is_some_and(|pending| pending.harness == harness)).collect()
    }

    /// `waitsForHarness(harness)`.
    pub fn waits_for_harness(&self, host: &AgentHost, harness: &str) -> bool {
        !self.waiting_for(host, harness).is_empty()
    }

    fn record_moves(&self, host: &AgentHost, endpoint_id: &str, from: &str, harness: &str) {
        let moved: Vec<String> = agents(host)
            .iter()
            .filter(|agent| provider_for_agent(agent) == from && endpoint_of_model(agent_model(agent)) == Some(endpoint_id))
            .map(agent_id)
            .collect();
        let mut state = self.state();
        for id in moved {
            state.pending_moves.insert(id, PendingMove { endpoint_id: endpoint_id.to_owned(), harness: harness.to_owned() });
        }
    }

    /// `moveAgentsOffModelsUnlistedTwice(provider)`: the agents whose model was off the list at the last start too.
    pub fn unlisted_twice(&self, host: &AgentHost, provider: &str, unlisted: &HashMap<String, String>) -> HashSet<String> {
        let mut twice = HashSet::new();
        let ids: Vec<String> = agents(host).iter().filter(|agent| provider_for_agent(agent) == provider).map(agent_id).collect();
        let mut state = self.state();
        for id in ids {
            match unlisted.get(&id) {
                None => {
                    state.unlisted_at_last_start.remove(&id);
                }
                Some(model) if state.unlisted_at_last_start.get(&id) == Some(model) => {
                    twice.insert(id);
                }
                Some(model) => {
                    state.unlisted_at_last_start.insert(id, model.clone());
                }
            }
        }
        twice
    }
}

/// `hooks.modelsChanged()`: the renderer gets the new status.
fn models_changed(host: &Arc<AgentHost>) {
    host.emit(json!({ "type": "status", "status": host.providers().status() }));
}

/// `hooks.stopProfileClients()`.
fn stop_profile_clients(host: &AgentHost) {
    host.providers().profile_clients().cancel_endpoint_clients();
}

/// `available()`: the listed models without the models of a released endpoint, and without the models that the
/// provider lists for a saved endpoint but the endpoint does not save (unless an agent or the preference uses one).
pub fn available(host: &AgentHost) -> Vec<Value> {
    let listed = host.providers().list_models();
    let endpoints = host.endpoints();
    let added = added_endpoint_models(host, &listed);
    if added.is_empty() && endpoints.released_empty() {
        return listed;
    }
    listed
        .into_iter()
        .enumerate()
        .filter(|(index, option)| {
            !added.contains(index) && endpoints.serves(text(option, "id").unwrap_or_default(), text(option, "provider").unwrap_or_default())
        })
        .map(|(_, option)| option)
        .collect()
}

fn added_endpoint_models(host: &AgentHost, listed: &[Value]) -> HashSet<usize> {
    let mut added = HashSet::new();
    let saved = saved_endpoints(host);
    if saved.is_empty() {
        return added;
    }
    let mut in_use: Option<HashSet<String>> = None;
    for (index, option) in listed.iter().enumerate() {
        let provider = text(option, "provider").unwrap_or_default();
        if !HARNESSES.contains(&provider) {
            continue;
        }
        let id = text(option, "id").unwrap_or_default();
        let Some(endpoint_id) = endpoint_of_model(id) else { continue };
        let Some(endpoint) = saved.iter().find(|endpoint| endpoint.id == endpoint_id) else { continue };
        if endpoint.harness != provider {
            continue;
        }
        if saves_model(&listed_model_ids(endpoint_id, &endpoint.harness, &endpoint.model_ids), id) {
            continue;
        }
        let in_use = in_use.get_or_insert_with(|| models_in_use(host));
        if !in_use.contains(&choice_key(provider, id)) {
            added.insert(index);
        }
    }
    added
}

fn models_in_use(host: &AgentHost) -> HashSet<String> {
    let mut keys = HashSet::new();
    let preference = preference(host);
    if let Some(model) = &preference.model {
        keys.insert(choice_key(&preference.provider, model));
    }
    for agent in agents(host) {
        keys.insert(choice_key(&provider_for_agent(&agent), agent_model(&agent)));
        let backups = agent.pointer("/backupModels/order").and_then(Value::as_array).cloned().unwrap_or_default();
        let choices = [agent.get("usageLimitReturn").cloned(), agent.get("pendingRuntime").cloned()].into_iter().flatten().chain(backups);
        for choice in choices {
            if let (Some(provider), Some(model)) = (text(&choice, "provider"), text(&choice, "model")) {
                keys.insert(choice_key(provider, model));
            }
        }
    }
    keys
}

fn has_work_in_flight(host: &Arc<AgentHost>, agent: &Value) -> bool {
    let id = agent_id(agent);
    if host.mailbox().with(|mailbox| mailbox.has_unfinished_delivery(&id)) {
        return true;
    }
    let working = host
        .conversation()
        .with(host, |runtime| runtime.working_snapshot(&id).and_then(|snapshot| snapshot.get("activeTurnId").cloned()))
        .ok()
        .flatten()
        .is_some_and(|turn| !turn.is_null());
    if working {
        return true;
    }
    let thread = text(agent, "threadId").filter(|thread| !thread.is_empty());
    thread.is_some_and(|thread| crate::conversation::turn_active(host, &id, Some(thread)).unwrap_or(false))
}

fn move_input(agent: &Value, fallback: &Value) -> Map<String, Value> {
    let mut input = Map::new();
    input.insert("agentId".into(), json!(agent_id(agent)));
    input.insert("provider".into(), fallback.get("provider").cloned().unwrap_or(Value::Null));
    input.insert("model".into(), fallback.get("id").cloned().unwrap_or(Value::Null));
    if let Some(effort) = fallback.get("defaultReasoningEffort") {
        input.insert("reasoningEffort".into(), effort.clone());
    }
    input
}

async fn apply_update(host: &Arc<AgentHost>, input: Map<String, Value>, queue_while_busy: bool) -> AgentResult<crate::store::Agent> {
    Box::pin(crate::providers::agent_update::apply_agent_update(host, input, None, None, queue_while_busy)).await
}

fn runs_as(agent: &Value, other: &Value) -> bool {
    provider_for_agent(agent) == provider_for_agent(other)
        && agent_model(agent) == agent_model(other)
        && ["reasoningEffort", "pendingRuntime"].iter().all(|key| agent.get(*key).unwrap_or(&Value::Null) == other.get(*key).unwrap_or(&Value::Null))
}

fn still_as_moved<'a>(before: &'a [Value], moved: &[Value], now: &[Value]) -> Vec<&'a Value> {
    let of = |list: &[Value], agent: &Value| list.iter().find(|other| agent_id(other) == agent_id(agent)).cloned();
    let as_moved = |agent: &&Value| {
        let (Some(moved), Some(current)) = (of(moved, agent), of(now, agent)) else { return false };
        !runs_as(agent, &moved) && runs_as(&moved, &current)
    };
    before.iter().filter(as_moved).collect()
}

async fn move_back(host: &Arc<AgentHost>, before: &[Value], moved: &[Value]) {
    for agent in still_as_moved(before, moved, &agents(host)) {
        let mut own = json!({ "provider": provider_for_agent(agent), "id": agent_model(agent) });
        if let Some(effort) = agent.get("reasoningEffort").filter(|effort| !effort.is_null()) {
            own["defaultReasoningEffort"] = effort.clone();
        }
        if let Err(error) = apply_update(host, move_input(agent, &own), true).await {
            host.emit_error("agent_model_fallback_failed", &failure(&error), Some(&agent_id(agent)), None, None);
        }
    }
}

fn harness_fallback(host: &AgentHost, harness: &str, remaining: &[Value]) -> Option<Value> {
    let preference = preference(host);
    new_agent_starting_model(harness, remaining, &preference)
        .or_else(|| {
            provider_available(host, DEFAULT_AGENT_PROVIDER)
                .then(|| new_agent_starting_model(DEFAULT_AGENT_PROVIDER, remaining, &preference))
                .flatten()
        })
        .cloned()
}

fn built_in_fallback(host: &AgentHost) -> Option<Value> {
    let remaining = available(host);
    let preference = preference(host);
    let providers = std::iter::once(preference.provider.as_str()).chain(PICKER_PROVIDERS.iter().copied().filter(|provider| *provider != preference.provider));
    for provider in providers {
        if provider == "acp" || !provider_available(host, provider) {
            continue;
        }
        if let Some(model) = new_agent_starting_model(provider, &remaining, &preference) {
            return Some(model.clone());
        }
    }
    None
}

/// `#moveAgents(affected, harness, fallback)`.
async fn move_agents(host: &Arc<AgentHost>, affected: &[Value], harness: &str, fallback: &Value) -> AgentResult<()> {
    if text(fallback, "provider") != Some(harness) && affected.iter().any(|agent| has_work_in_flight(host, agent)) {
        return Err(AgentError::text("error.provider.endpointRemoveBusy"));
    }
    for agent in affected {
        apply_update(host, move_input(agent, fallback), false).await?;
    }
    Ok(())
}

/// `#moveOffRemovedModels(providerId, removed)`.
async fn move_off_removed_models(host: &Arc<AgentHost>, provider_id: &str, removed: &[String]) -> AgentResult<()> {
    if removed.is_empty() {
        return Ok(());
    }
    let prefix = format!("{provider_id}/");
    let removed_ids: HashSet<String> = HARNESSES.iter().flat_map(|harness| listed_model_ids(provider_id, harness, removed)).collect();
    let remaining: Vec<Value> =
        available(host).into_iter().filter(|option| !removed_ids.contains(text(option, "id").unwrap_or_default())).collect();
    for harness in HARNESSES {
        let affected: Vec<Value> = agents(host)
            .into_iter()
            .filter(|agent| provider_for_agent(agent) == harness && removed_ids.contains(agent_model(agent)))
            .collect();
        if affected.is_empty() {
            continue;
        }
        let fallback = remaining
            .iter()
            .find(|option| text(option, "provider") == Some(harness) && text(option, "id").is_some_and(|id| id.starts_with(&prefix)))
            .cloned()
            .or_else(|| harness_fallback(host, harness, &remaining));
        let Some(fallback) = fallback else { continue };
        move_agents(host, &affected, harness, &fallback).await?;
    }
    Ok(())
}

/// `#releaseModels(removedId)`.
async fn release_models(host: &Arc<AgentHost>, removed_id: &str) -> AgentResult<()> {
    let endpoints = host.endpoints();
    let remaining = available(host);
    for harness in HARNESSES {
        let affected: Vec<Value> = agents(host)
            .into_iter()
            .filter(|agent| {
                provider_for_agent(agent) == harness
                    && (!endpoints.serves(agent_model(agent), harness)
                        || endpoints.pending_move(host, agent).is_some_and(|pending| pending.endpoint_id == removed_id))
            })
            .collect();
        if affected.is_empty() {
            continue;
        }
        let Some(fallback) = harness_fallback(host, harness, &remaining) else { continue };
        move_agents(host, &affected, harness, &fallback).await?;
    }
    Ok(())
}

/// `save(providerId, harness, persist)`: runs on the agent thread while the caller holds the chain.
pub async fn save<T, E, F>(host: &Arc<AgentHost>, provider_id: &str, harness: &str, persist: F) -> Result<T, E>
where
    E: From<AgentError>,
    F: std::future::Future<Output = Result<T, E>>,
{
    let endpoints = host.endpoints();
    let (previous, revision) = endpoints.release(host, provider_id, harness);
    models_changed(host);
    stop_profile_clients(host);
    match persist.await {
        Ok(value) => {
            endpoints.commit(revision);
            Ok(value)
        }
        Err(error) => {
            endpoints.restore(provider_id, &previous);
            models_changed(host);
            Err(error)
        }
    }
}

/// `update(providerId, harness, removedModelIds, persist)`: runs on the agent thread while the caller holds the chain.
pub async fn update<T, E, F>(host: &Arc<AgentHost>, provider_id: &str, harness: &str, removed: &[String], persist: F) -> Result<T, E>
where
    E: From<AgentError>,
    F: std::future::Future<Output = Result<T, E>>,
{
    move_off_removed_models(host, provider_id, removed).await?;
    let endpoints = host.endpoints();
    let from = endpoint_harness(host, provider_id);
    let (previous, revision) = endpoints.release(host, provider_id, harness);
    models_changed(host);
    stop_profile_clients(host);
    match persist.await {
        Ok(value) => {
            endpoints.commit(revision);
            if let Some(from) = from.filter(|from| from != harness) {
                endpoints.record_moves(host, provider_id, &from, harness);
            }
            Ok(value)
        }
        Err(error) => {
            endpoints.restore(provider_id, &previous);
            models_changed(host);
            Err(error)
        }
    }
}

/// `remove(providerId, persist)`: runs on the agent thread while the caller holds the chain.
pub async fn remove<T, E, F>(host: &Arc<AgentHost>, provider_id: &str, persist: F) -> Result<T, E>
where
    E: From<AgentError>,
    F: std::future::Future<Output = Result<T, E>>,
{
    let endpoints = host.endpoints();
    let harness = endpoint_harness(host, provider_id).unwrap_or_else(|| DEFAULT_HARNESS.to_owned());
    let before = agents(host);
    let (previous, revision) = endpoints.release(host, provider_id, &harness);
    models_changed(host);
    stop_profile_clients(host);
    let mut moved = Vec::new();
    let result: Result<T, E> = async {
        let released = release_models(host, provider_id).await;
        moved = agents(host);
        released?;
        persist.await
    }
    .await;
    match result {
        Ok(value) => {
            endpoints.commit(revision);
            Ok(value)
        }
        Err(error) => {
            endpoints.restore(provider_id, &previous);
            models_changed(host);
            move_back(host, &before, &moved).await;
            Err(error)
        }
    }
}

/// `saveCustomAgent(persist)`: runs while the caller holds the chain.
pub async fn save_custom_agent<T, E, F>(host: &Arc<AgentHost>, persist: F) -> Result<T, E>
where
    F: std::future::Future<Output = Result<T, E>>,
{
    stop_profile_clients(host);
    persist.await
}

/// `removeCustomAgent(customAgentId, persist)`: the agents of the custom agent move to a built-in model first. Runs on
/// the agent thread while the caller holds the chain.
pub async fn remove_custom_agent<T, E, F>(host: &Arc<AgentHost>, custom_agent_id: &str, persist: F) -> Result<T, E>
where
    E: From<AgentError>,
    F: std::future::Future<Output = Result<T, E>>,
{
    stop_profile_clients(host);
    let affected: Vec<Value> = agents(host)
        .into_iter()
        .filter(|agent| provider_for_agent(agent) == "acp" && custom_agent_id_of_model(agent_model(agent)) == Some(custom_agent_id))
        .collect();
    let fallback = if affected.is_empty() { None } else { built_in_fallback(host) };
    if fallback.is_some() && affected.iter().any(|agent| has_work_in_flight(host, agent)) {
        return Err(AgentError::text("error.provider.customAgentRemoveBusy").into());
    }
    let mut moved = Vec::new();
    let result: Result<T, E> = async {
        let mut left = Ok(());
        for (agent, fallback) in affected.iter().filter_map(|agent| Some((agent, fallback.as_ref()?))) {
            left = apply_update(host, move_input(agent, fallback), false).await.map(|_| ());
            if left.is_err() {
                break;
            }
        }
        moved = agents(host);
        left?;
        persist.await
    }
    .await;
    if result.is_err() {
        move_back(host, &affected, &moved).await;
    }
    result
}

/// `moveAgentsToHarness(harness)`: the agents of an endpoint that changed its harness move to the same model there.
async fn move_agents_to_harness(host: &Arc<AgentHost>, harness: &str) {
    let endpoints = host.endpoints();
    let models: Vec<Value> = available(host).into_iter().filter(|model| text(model, "provider") == Some(harness)).collect();
    for agent in endpoints.waiting_for(host, harness) {
        let moved = model_on_harness(host, &agent, harness);
        let Some(target) = models.iter().find(|model| text(model, "id") == Some(moved.as_str())) else { continue };
        let id = agent_id(&agent);
        endpoints.state().pending_moves.remove(&id);
        let mut input = move_input(&agent, target);
        input.insert("provider".into(), json!(harness));
        if let Err(error) = apply_update(host, input, true).await {
            host.emit_error("agent_model_fallback_failed", &failure(&error), Some(&id), None, None);
        }
    }
}

fn model_on_harness(host: &AgentHost, agent: &Value, harness: &str) -> String {
    let model = agent_model(agent).to_owned();
    let from = provider_for_agent(agent);
    let Some(endpoint_id) = endpoint_of_model(&model) else { return model };
    let saved = saved_endpoints(host);
    let Some(endpoint) = saved.iter().find(|endpoint| endpoint.id == endpoint_id) else { return model };
    if !HARNESSES.contains(&from.as_str()) {
        return model;
    }
    match endpoint.model_ids.iter().find(|model_id| saved_custom_model_id(endpoint_id, &from, model_id) == model) {
        Some(id) => saved_custom_model_id(endpoint_id, harness, id),
        None => model,
    }
}

/// `abandonMovesTo(harness)`: the harness did not start; the waiting agents leave their unlisted models.
async fn abandon_moves_to(host: &Arc<AgentHost>, harness: &str) {
    let endpoints = host.endpoints();
    let _chain = endpoints.exclusive().await;
    let mut dropped: Vec<(String, HashSet<String>)> = Vec::new();
    for agent in endpoints.waiting_for(host, harness) {
        let id = agent_id(&agent);
        endpoints.state().pending_moves.remove(&id);
        let provider = provider_for_agent(&agent);
        match dropped.iter_mut().find(|(known, _)| *known == provider) {
            Some((_, ids)) => {
                ids.insert(id);
            }
            None => dropped.push((provider, HashSet::from([id]))),
        }
    }
    for (provider, ids) in dropped {
        crate::providers::unlisted_models::move_agents_off_unlisted_models(host, &provider, Some(&ids)).await;
    }
}

/// `startHarnessForMovedAgents(harness)`: the harness starts for the agents that wait to move there.
pub fn start_harness_for_moved_agents(host: &Arc<AgentHost>, harness: &str) {
    if !host.endpoints().waits_for_harness(host, harness) {
        return;
    }
    let harness = harness.to_owned();
    host.spawn(move |host| async move {
        if let Err(error) = host.providers().ensure_provider(&harness).await {
            host.emit_error("agent_model_fallback_failed", &ReportedError::from(&AgentError::from(error)), None, None, None);
            abandon_moves_to(&host, &harness).await;
        }
    });
}

/// `onProviderActivated(provider, configRevision)` of the provider runtime's hooks.
pub async fn provider_activated(host: &Arc<AgentHost>, provider: &str, config_revision: u64) {
    let endpoints = host.endpoints();
    if HARNESSES.contains(&provider) {
        endpoints.clear_released(host, provider, config_revision);
    }
    let partial = PARTIAL_LIST_AT_START.contains(&provider);
    let mut list_confirmed = true;
    if partial {
        let client = host.providers().current_client(provider);
        tokio::time::sleep(PARTIAL_LIST_RECHECK).await;
        let fresh = host.providers().refresh_models().await;
        let same = match (&client, host.providers().current_client(provider)) {
            (Some(before), Some(now)) => Arc::ptr_eq(before, &now),
            (None, None) => true,
            _ => false,
        };
        list_confirmed = fresh.contains(provider) && same;
    }
    let _chain = endpoints.exclusive().await;
    if HARNESSES.contains(&provider) {
        move_agents_to_harness(host, provider).await;
    }
    if !list_confirmed {
        return;
    }
    if partial {
        crate::providers::unlisted_models::move_agents_off_models_unlisted_twice(host, provider).await;
    } else {
        crate::providers::unlisted_models::move_agents_off_unlisted_models(host, provider, None).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_agent_that_kept_the_model_of_the_failed_change_moves_back() {
        let agent = |id: &str, model: &str, effort: &str| json!({ "id": id, "provider": "claude", "model": model, "reasoningEffort": effort });
        let before = [agent("a", "own", "high"), agent("b", "own", "high"), agent("c", "own", "high"), agent("d", "other", "low")];
        let moved = [agent("a", "sonnet", "medium"), agent("b", "sonnet", "medium"), agent("c", "sonnet", "medium"), agent("d", "other", "low")];
        let now = [agent("a", "sonnet", "medium"), agent("b", "opus", "medium"), agent("c", "sonnet", "low"), agent("d", "opus", "low")];
        let back: Vec<String> = still_as_moved(&before, &moved, &now).into_iter().map(agent_id).collect();
        assert_eq!(back, ["a"]);
    }
}
