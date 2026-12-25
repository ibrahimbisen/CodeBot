//! The session settings of an agent's provider session: `SessionSettings` (`src/backend/agent/session-settings.ts`),
//! the `AgentService` methods `readAgentSessionSettings`, `setAgentSessionSetting` and `resetAgentSessionSetting`, and
//! the channels `agent:session-settings:read|set|reset` (`src/main/ipc/agent-handlers.ts`, local branch) with the
//! decoders of `packages/contracts/src/ipc-agent-session-settings.ts`.
//!
//! The flow is generic over [`SettingsPorts`] (the `SessionSettingsOptions` of TS plus the parts of the store, the
//! provider runtime and the thread lifecycle it reads), so the parity test replays the TS class on the same fakes
//! (`tests/session_settings.rs`, recorded by `tools/record-session-settings.ts`). [`HostPorts`] answers them in the
//! agent host.
//!
//! Owner: RT-WIRE3-B.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::ports::SharedClient;
use crate::providers::client::RuntimeClient;
use crate::request::scoped_payload;
use async_trait::async_trait;
use codebot_runtime::js_text::utf16_len;
use codebot_runtime::thread_lifecycle::provider::session_settings_identity;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

pub const READ: &str = "agent:session-settings:read";
pub const SET: &str = "agent:session-settings:set";
pub const RESET: &str = "agent:session-settings:reset";
pub const METHODS: &[&str] = &[READ, SET, RESET];

/// `SESSION_SETTINGS_HOLD_LIMIT_MS`.
pub const HOLD_LIMIT: Duration = Duration::from_secs(5 * 60);

/// `SetAgentSessionSettingInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetInput {
    pub agent_id: String,
    pub setting_id: String,
    /// A string or a boolean.
    pub value: Value,
}

/// `ResetAgentSessionSettingInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResetInput {
    pub agent_id: String,
    pub setting_id: String,
}

fn nonempty(value: Option<&Value>, maximum: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.is_empty() && utf16_len(text) <= maximum)
}

/// `validValue`: a boolean, or a string of at most 4096 UTF-16 units.
fn valid_value(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(_)) => true,
        Some(Value::String(text)) => utf16_len(text) <= 4096,
        _ => false,
    }
}

fn only_keys(object: &Map<String, Value>, keys: &[&str]) -> bool {
    object.keys().all(|key| keys.contains(&key.as_str()))
}

/// `parseSetAgentSessionSetting`.
pub fn parse_set(value: &Value) -> AgentResult<SetInput> {
    let refuse = || AgentError::invalid("Invalid session setting request.");
    let object = value.as_object().ok_or_else(refuse)?;
    if !only_keys(object, &["agentId", "settingId", "value"])
        || !nonempty(object.get("agentId"), 128)
        || !nonempty(object.get("settingId"), 256)
        || !valid_value(object.get("value"))
    {
        return Err(refuse());
    }
    Ok(SetInput {
        agent_id: object["agentId"].as_str().unwrap_or_default().to_string(),
        setting_id: object["settingId"].as_str().unwrap_or_default().to_string(),
        value: object["value"].clone(),
    })
}

/// `parseResetAgentSessionSetting`.
pub fn parse_reset(value: &Value) -> AgentResult<ResetInput> {
    let refuse = || AgentError::invalid("Invalid session setting reset.");
    let object = value.as_object().ok_or_else(refuse)?;
    if !only_keys(object, &["agentId", "settingId"])
        || !nonempty(object.get("agentId"), 128)
        || !nonempty(object.get("settingId"), 256)
    {
        return Err(refuse());
    }
    Ok(ResetInput {
        agent_id: object["agentId"].as_str().unwrap_or_default().to_string(),
        setting_id: object["settingId"].as_str().unwrap_or_default().to_string(),
    })
}

/// `sessionSettingsOverrides(agent)`: the saved values of the agent's provider identity, else `{}`.
pub fn overrides_of(agent: &Value) -> Map<String, Value> {
    agent
        .get("sessionSettingOverrides")
        .and_then(|overrides| overrides.get(session_settings_identity(agent)))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// What `SessionSettings` uses of the agent service (`SessionSettingsOptions` and the store, provider runtime and
/// thread lifecycle members it calls).
#[async_trait]
pub trait SettingsPorts: Send + Sync {
    /// A provider client (`AgentClient`).
    type Client: Send + Sync;
    /// A hold of `drain.holdSessionSettings(agentId)`.
    type Hold: Send;

    /// `drain.holdSessionSettings(agentId)`.
    async fn hold(&self, agent_id: &str) -> AgentResult<Self::Hold>;
    /// The release function of a hold.
    async fn release(&self, hold: Self::Hold);
    /// `yield* drain.taskFor(agentId)?.pipe(Effect.ignore)`.
    async fn wait_drain(&self, agent_id: &str);
    /// `exclusive(run)`: the chain of the custom endpoints, held until the guard drops.
    async fn endpoints_exclusive(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        None
    }
    /// `store.list().find((candidate) => candidate.id === agentId)`.
    fn agent(&self, agent_id: &str) -> Option<Value>;
    /// `busy(agentId)` (`#runsTurn`).
    fn busy(&self, agent_id: &str) -> bool;
    /// `threads.providerContextBusy(agent)`.
    async fn provider_context_busy(&self, agent: &Value) -> AgentResult<bool>;
    /// `providers.ensureAgentClient(agent)`.
    async fn ensure_agent_client(&self, agent: &Value) -> AgentResult<()>;
    /// `providers.clientForAgent(agent)`.
    fn client_for_agent(&self, agent: &Value) -> Option<Self::Client>;
    /// `store.database.activeProviderSession(agent.threadId, agent.provider)?.externalSessionId` (asked only when the
    /// agent has a `threadId`).
    fn active_external_session(&self, agent: &Value) -> Option<String>;
    /// `threads.applyPendingRuntimeRefresh(agent)`.
    async fn apply_pending_runtime_refresh(&self, agent: &Value) -> AgentResult<()>;
    /// `providers.requireReadyClientForAgent(agent)`.
    fn require_ready_client(&self, agent: &Value) -> AgentResult<Self::Client>;
    /// The client has `readSessionSettings`.
    fn reads_settings(&self, client: &Self::Client) -> bool;
    /// The client has `setSessionSetting`.
    fn sets_settings(&self, client: &Self::Client) -> bool;
    /// `threads.ensureThread(agent, client)`.
    async fn ensure_thread(&self, agent: &Value, client: &Self::Client) -> AgentResult<String>;
    /// `client.readSessionSettings(threadId)`: an `AgentSessionSettingsSnapshot`.
    async fn read_settings(&self, client: &Self::Client, thread_id: &str) -> AgentResult<Value>;
    /// `client.setSessionSetting(threadId, id, value)`: the new snapshot.
    async fn set_setting(&self, client: &Self::Client, thread_id: &str, id: &str, value: &Value) -> AgentResult<Value>;
    /// `store.setSessionSettingOverrides(agentId, overrides, resetIdentity)`.
    fn save_overrides(&self, agent_id: &str, overrides: &Value, reset_identity: Option<&str>) -> AgentResult<()>;
    /// `changed(agentId)`: `agent-session-settings-changed`.
    fn changed(&self, agent_id: &str);
    /// `threads.refreshAgentRuntime(agentId)`.
    async fn refresh_agent_runtime(&self, agent_id: &str) -> AgentResult<()>;
    /// `threads.runtimeRefreshPending(agentId)`.
    async fn runtime_refresh_pending(&self, agent_id: &str) -> AgentResult<bool>;
}

/// `#agent(agentId)`.
fn agent<P: SettingsPorts + ?Sized>(ports: &P, agent_id: &str) -> AgentResult<Value> {
    ports.agent(agent_id).ok_or_else(|| AgentError::text("error.agent.selectedGone"))
}

/// `SessionSettings.read(agentId)`.
pub async fn read<P: SettingsPorts + ?Sized>(ports: &P, agent_id: &str) -> AgentResult<Value> {
    with_hold(ports, agent_id, snapshot(ports, agent_id, None)).await
}

/// `SessionSettings.set(input)`.
pub async fn set<P: SettingsPorts + ?Sized>(ports: &P, input: &SetInput) -> AgentResult<Value> {
    with_hold(ports, &input.agent_id, async {
        let current = snapshot(ports, &input.agent_id, None).await?;
        let options = current.get("options").and_then(Value::as_array).cloned().unwrap_or_default();
        let Some(option) = options.iter().find(|candidate| candidate.get("id").and_then(Value::as_str) == Some(&input.setting_id))
        else {
            return Err(AgentError::text("error.provider.sessionSettingUnavailable"));
        };
        if !fits(option, &input.value) {
            return Err(AgentError::text("error.provider.sessionSettingInvalid"));
        }
        save(ports, &input.agent_id, &input.setting_id, Some(&input.value)).await?;
        snapshot(ports, &input.agent_id, Some(&input.setting_id)).await
    })
    .await
}

/// `SessionSettings.reset(input)`.
pub async fn reset<P: SettingsPorts + ?Sized>(ports: &P, input: &ResetInput) -> AgentResult<Value> {
    with_hold(ports, &input.agent_id, async {
        save(ports, &input.agent_id, &input.setting_id, None).await?;
        snapshot(ports, &input.agent_id, None).await
    })
    .await
}

/// The check of `set`: a boolean for a `boolean` option, else a string that is one of the option's choices.
fn fits(option: &Value, value: &Value) -> bool {
    if option.get("type").and_then(Value::as_str) == Some("boolean") {
        return value.is_boolean();
    }
    let Some(text) = value.as_str() else { return false };
    let choices = option.get("options").and_then(Value::as_array);
    choices.is_some_and(|choices| choices.iter().any(|choice| choice.get("value").and_then(Value::as_str) == Some(text)))
}

/// `#withHold(agentId, operation)`: the settings hold of the drain scheduler around the work, which waits for the
/// agent's drain, starts the agent's client when no turn uses it, and runs the operation; at most
/// [`HOLD_LIMIT`], then `error.provider.sessionSettingsTimedOut` (the work is dropped, as TS interrupts it).
/// The operation runs in `#endpoints.runExclusive`.
async fn with_hold<P, F>(ports: &P, agent_id: &str, operation: F) -> AgentResult<Value>
where
    P: SettingsPorts + ?Sized,
    F: std::future::Future<Output = AgentResult<Value>> + Send,
{
    let hold = ports.hold(agent_id).await?;
    let held = async {
        ports.wait_drain(agent_id).await;
        let agent = agent(ports, agent_id)?;
        if !ports.busy(agent_id) && !ports.provider_context_busy(&agent).await? {
            ports.ensure_agent_client(&agent).await?;
        }
        let _endpoints = ports.endpoints_exclusive().await;
        operation.await
    };
    let result = match tokio::time::timeout(HOLD_LIMIT, held).await {
        Ok(result) => result,
        Err(_) => Err(AgentError::text("error.provider.sessionSettingsTimedOut")),
    };
    ports.release(hold).await;
    result
}

/// `#save(agentId, settingId, value)`: the agent's overrides with the value set (or removed, `None`); a reset marks
/// the identity for a fresh session and refreshes the agent's runtime.
async fn save<P: SettingsPorts + ?Sized>(ports: &P, agent_id: &str, setting_id: &str, value: Option<&Value>) -> AgentResult<()> {
    let agent = agent(ports, agent_id)?;
    let identity = session_settings_identity(&agent);
    let mut overrides = agent.get("sessionSettingOverrides").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut values = overrides.get(&identity).and_then(Value::as_object).cloned().unwrap_or_default();
    match value {
        None => {
            values.shift_remove(setting_id);
        }
        Some(value) => {
            values.insert(setting_id.to_string(), value.clone());
        }
    }
    if values.is_empty() {
        overrides.shift_remove(&identity);
    } else {
        overrides.insert(identity.clone(), Value::Object(values));
    }
    let reset_identity = value.is_none().then_some(identity.as_str());
    ports.save_overrides(agent_id, &Value::Object(overrides), reset_identity)?;
    ports.changed(agent_id);
    if value.is_none() {
        ports.refresh_agent_runtime(agent_id).await?;
    }
    Ok(())
}

/// `#read(agentId, applySettingId?)` (`SessionSettings.snapshot`): the provider's settings of the agent's session, with
/// the saved value of `apply_setting_id` applied first when no turn uses the session.
async fn snapshot<P: SettingsPorts + ?Sized>(ports: &P, agent_id: &str, apply_setting_id: Option<&str>) -> AgentResult<Value> {
    let agent = agent(ports, agent_id)?;
    let busy = ports.busy(agent_id) || ports.provider_context_busy(&agent).await?;
    let overrides = overrides_of(&agent);
    let client;
    let mut thread_id = None;
    if busy {
        client = ports.client_for_agent(&agent);
        if agent.get("threadId").and_then(Value::as_str).is_some_and(|thread| !thread.is_empty()) {
            thread_id = ports.active_external_session(&agent);
        }
    } else {
        ports.apply_pending_runtime_refresh(&agent).await?;
        let ready = ports.require_ready_client(&agent)?;
        if ports.reads_settings(&ready) {
            thread_id = Some(ports.ensure_thread(&agent, &ready).await?);
        }
        client = Some(ready);
    }
    let mut snapshot = json!({ "options": [] });
    if let (Some(thread_id), Some(client)) = (thread_id.as_deref().filter(|id| !id.is_empty()), client.as_ref())
        && ports.reads_settings(client)
    {
        snapshot = ports.read_settings(client, thread_id).await?;
        if let Some(apply) = apply_setting_id.filter(|_| !busy && ports.sets_settings(client)) {
            for (id, value) in &overrides {
                if id != apply {
                    continue;
                }
                let option = options(&snapshot).into_iter().find(|option| option.get("id").and_then(Value::as_str) == Some(id));
                let valid = option.as_ref().is_some_and(|option| match option.get("type").and_then(Value::as_str) {
                    Some("boolean") => value.is_boolean(),
                    Some("select") => fits(option, value),
                    _ => false,
                });
                if !valid || option.as_ref().and_then(|option| option.get("currentValue")) == Some(value) {
                    continue;
                }
                snapshot = ports.set_setting(client, thread_id, id, value).await?;
            }
        }
    }
    let options = options(&snapshot);
    let differs = overrides.iter().any(|(id, value)| {
        options.iter().find(|option| option.get("id").and_then(Value::as_str) == Some(id)).and_then(|option| option.get("currentValue"))
            != Some(value)
    });
    let identity = session_settings_identity(&agent);
    let reset_pending = agent
        .get("sessionSettingResets")
        .and_then(Value::as_array)
        .is_some_and(|resets| resets.iter().any(|reset| reset.as_str() == Some(&identity)));
    let pending = differs || ports.runtime_refresh_pending(agent_id).await? || reset_pending;
    let mut result = Map::new();
    result.insert("agentId".into(), json!(agent_id));
    result.insert("providerIdentity".into(), json!(identity));
    result.insert("overrides".into(), Value::Object(overrides));
    result.insert("pending".into(), json!(pending));
    if let Value::Object(snapshot) = snapshot {
        for (key, value) in snapshot {
            result.insert(key, value);
        }
    }
    Ok(Value::Object(result))
}

fn options(snapshot: &Value) -> Vec<Value> {
    snapshot.get("options").and_then(Value::as_array).cloned().unwrap_or_default()
}

// ---------- the agent host ----------

/// A provider client of the host: the engine client and its async client.
pub struct HostClient {
    shared: SharedClient,
    runtime: Option<Arc<dyn RuntimeClient>>,
}

/// [`SettingsPorts`] of the agent host.
pub struct HostPorts(pub Arc<AgentHost>);

impl HostPorts {
    fn client(&self, shared: SharedClient) -> HostClient {
        let runtime = self.0.providers().runtime_client(&shared);
        HostClient { shared, runtime }
    }
}

/// The client has `readSessionSettings` and `setSessionSetting`: in TS every client that `acpClient()` builds
/// (`AcpAgentClient`, `RustAcpFacadeClient`). Of the Rust clients that is the ACP facade client; the Codex and Claude
/// clients are the others (TS `ClaudeAgentClient` has neither member, so its agents show no session settings).
/// AGENT-PROV: replace with a `RuntimeClient` member when it has one.
fn has_session_settings(client: &HostClient) -> bool {
    client.runtime.as_ref().is_some_and(|runtime| provider_has_session_settings(runtime.provider()))
}

fn provider_has_session_settings(provider: &str) -> bool {
    !matches!(provider, "codex" | "claude")
}

#[async_trait]
impl SettingsPorts for HostPorts {
    type Client = HostClient;
    type Hold = crate::engine_routes::drain::SettingsHold;

    async fn hold(&self, agent_id: &str) -> AgentResult<Self::Hold> {
        crate::engine_routes::drain::hold_session_settings(&self.0, agent_id).await
    }

    async fn release(&self, hold: Self::Hold) {
        if let Err(error) = crate::engine_routes::drain::release_session_settings(&self.0, hold).await {
            tracing::warn!(error = %error.message, "The session settings hold was not released.");
        }
    }

    async fn wait_drain(&self, agent_id: &str) {
        if let Some(wait) = crate::engine_routes::drain::task_for(&self.0, Some(agent_id)) {
            wait.await;
        }
    }

    async fn endpoints_exclusive(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Some(self.0.endpoints_exclusive().await)
    }

    fn agent(&self, agent_id: &str) -> Option<Value> {
        self.0.store().ok()?.get(agent_id).map(Value::Object)
    }

    fn busy(&self, agent_id: &str) -> bool {
        crate::conversation::runs_turn(&self.0, agent_id).unwrap_or(false)
    }

    async fn provider_context_busy(&self, agent: &Value) -> AgentResult<bool> {
        crate::engine_routes::thread_calls::provider_context_busy(&self.0, agent).await
    }

    async fn ensure_agent_client(&self, agent: &Value) -> AgentResult<()> {
        self.0.providers().ensure_agent_client(agent).await.map(drop).map_err(AgentError::from)
    }

    fn client_for_agent(&self, agent: &Value) -> Option<Self::Client> {
        self.0.providers().client_for_agent(agent).map(|shared| self.client(shared))
    }

    fn active_external_session(&self, agent: &Value) -> Option<String> {
        let id = agent.get("id").and_then(Value::as_str)?;
        let session = self.0.store().ok()?.active_provider_session(id).ok()??;
        session.get("externalSessionId").and_then(Value::as_str).map(str::to_string)
    }

    async fn apply_pending_runtime_refresh(&self, agent: &Value) -> AgentResult<()> {
        crate::engine_routes::thread_calls::apply_pending_runtime_refresh(&self.0, agent).await
    }

    fn require_ready_client(&self, agent: &Value) -> AgentResult<Self::Client> {
        let shared = self.0.providers().require_ready_client_for_agent(agent).map_err(AgentError::from)?;
        Ok(self.client(shared))
    }

    fn reads_settings(&self, client: &Self::Client) -> bool {
        has_session_settings(client)
    }

    fn sets_settings(&self, client: &Self::Client) -> bool {
        has_session_settings(client)
    }

    async fn ensure_thread(&self, agent: &Value, client: &Self::Client) -> AgentResult<String> {
        crate::engine_routes::thread_calls::ensure_thread(&self.0, agent, &client.shared, None).await
    }

    async fn read_settings(&self, client: &Self::Client, thread_id: &str) -> AgentResult<Value> {
        let runtime = client.runtime.as_ref().ok_or_else(|| AgentError::text("error.provider.sessionSettingUnavailable"))?;
        let params = json!({ "threadId": thread_id });
        runtime
            .request("codebot/sessionSettings/read", params, None)
            .await
            .map_err(|failure| AgentError::from(crate::providers::runtime::ProviderError::Client(failure)))
    }

    async fn set_setting(&self, client: &Self::Client, thread_id: &str, id: &str, value: &Value) -> AgentResult<Value> {
        let runtime = client.runtime.as_ref().ok_or_else(|| AgentError::text("error.provider.sessionSettingUnavailable"))?;
        let params = json!({ "threadId": thread_id, "configId": id, "value": value });
        runtime
            .request("codebot/sessionSettings/set", params, None)
            .await
            .map_err(|failure| AgentError::from(crate::providers::runtime::ProviderError::Client(failure)))
    }

    fn save_overrides(&self, agent_id: &str, overrides: &Value, reset_identity: Option<&str>) -> AgentResult<()> {
        self.0.store()?.set_session_setting_overrides(agent_id, overrides, reset_identity).map(drop)
    }

    fn changed(&self, agent_id: &str) {
        self.0.emit(json!({ "type": "agent-session-settings-changed", "agentId": agent_id }));
    }

    async fn refresh_agent_runtime(&self, agent_id: &str) -> AgentResult<()> {
        crate::engine_routes::thread_calls::refresh_agent_runtime(&self.0, agent_id).await
    }

    async fn runtime_refresh_pending(&self, agent_id: &str) -> AgentResult<bool> {
        crate::engine_routes::thread_calls::runtime_refresh_pending(&self.0, agent_id).await
    }
}

/// The channels (local branch of `scopedHandler`).
pub fn register(registry: &mut codebot_bridge::server::Registry, host: &Arc<AgentHost>) {
    let reader = Arc::clone(host);
    registry.register(READ, move |call| {
        let host = Arc::clone(&reader);
        async move {
            host.remember(&call);
            let agent_id = crate::request::agent_id(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { read(&HostPorts(host), &agent_id).await }).await??)
        }
    });
    let setter = Arc::clone(host);
    registry.register(SET, move |call| {
        let host = Arc::clone(&setter);
        async move {
            host.remember(&call);
            let input = parse_set(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { set(&HostPorts(host), &input).await }).await??)
        }
    });
    let resetter = Arc::clone(host);
    registry.register(RESET, move |call| {
        let host = Arc::clone(&resetter);
        async move {
            host.remember(&call);
            let input = parse_reset(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { reset(&HostPorts(host), &input).await }).await??)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decoders_refuse_as_typescript_does() {
        let set = |value: Value| parse_set(&value).map_err(|error| error.message);
        assert_eq!(set(json!({ "agentId": "a", "settingId": "s", "value": true })).unwrap().value, json!(true));
        assert_eq!(set(json!({ "agentId": "a", "settingId": "s", "value": 1 })).unwrap_err(), "Invalid session setting request.");
        assert_eq!(set(json!({ "agentId": "a", "settingId": "s", "value": "x", "more": 1 })).unwrap_err(), "Invalid session setting request.");
        assert!(set(json!({ "agentId": "a", "settingId": "s", "value": "x".repeat(4097) })).is_err());
        let reset = |value: Value| parse_reset(&value).map_err(|error| error.message);
        assert_eq!(reset(json!({ "agentId": "a", "settingId": "" })).unwrap_err(), "Invalid session setting reset.");
        assert_eq!(reset(json!({ "agentId": "a", "settingId": "s" })).unwrap().setting_id, "s");
    }

    #[test]
    fn only_acp_clients_read_session_settings() {
        assert!(!super::provider_has_session_settings("claude"));
        assert!(!super::provider_has_session_settings("codex"));
        assert!(super::provider_has_session_settings("gemini"));
        assert!(super::provider_has_session_settings("kimi"));
    }
}
