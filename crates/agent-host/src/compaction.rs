//! `ContextCompaction` of the agent service (`src/backend/agent/context-compaction.ts`, `agent-service.ts`: 1266): the
//! context budget of each provider thread, the compactions and their display, on the runtime's
//! [`CompactionRunner`]. The runner's timers and tasks run on the agent thread's runtime.
//!
//! - The `compaction.*` ports of the engines are [`register_ports`].
//! - The provider clients reach the runner as [`ProviderRequest`] ([`provider_request`]): the client's id of the port
//!   table is its identity (TS compares client objects).
//! - The hooks of the thread lifecycle (`loadSession`, `rotateSession`, `rotatesSession`) are set by its route
//!   ([`Compaction::set_sessions`]); `compacted` by the channels and messaging parts ([`Compaction::on_compacted`]);
//!   the cache-expiry setting by the core ([`Compaction::set_cache_expiry_enabled`]).
//!
//! Owner: RT-WIRE3.
use crate::host::AgentHost;
use crate::ports::{Answer, PortRequest, SharedClient};
use crate::providers::client::RuntimeClient;
use codebot_runtime::agent_client::{ClientError, ContextCompaction as Mode};
use codebot_runtime::compaction_runner::{
    CompactionHost, CompactionNotice, CompactionOptions, CompactionRunner, CompactionShown, UsageShown,
};
use codebot_runtime::context_budget::{CompactionStatus, TokenComparison};
use codebot_runtime::provider_request::{BoxFuture, ClientId, ProviderDirectory, ProviderRequest};
use codebot_runtime::service_clock::SystemClock;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// `INPUT_LIMITS.agents * INPUT_LIMITS.agentTasks`: the most entries of `threadSnapshot`.
const THREAD_SNAPSHOT_LIMIT: usize = 100 * 100;

/// `loadSession(agentId, client, threadId)` / `rotateSession(agentId, client, threadId)` of the thread lifecycle.
pub type SessionCall<T> =
    Arc<dyn Fn(Arc<AgentHost>, String, SharedClient, String) -> BoxFuture<'static, Result<T, String>> + Send + Sync>;
/// `rotatesSession(agentId, threadId)`.
pub type RotatesSession = Arc<dyn Fn(&Arc<AgentHost>, &str, &str) -> bool + Send + Sync>;
/// `compacted(threadId)` (`channels.contextCompacted`, `messaging.contextCompacted`).
pub type Compacted = Arc<dyn Fn(&Arc<AgentHost>, &str) + Send + Sync>;
/// `compactBeforeCacheExpiry(agentId, threadId)`.
pub type CompactBeforeExpiry = Arc<dyn Fn(&Arc<AgentHost>, &str, &str) + Send + Sync>;

/// The thread lifecycle's part of the runner.
pub struct SessionHooks {
    pub load: SessionCall<bool>,
    pub rotate: SessionCall<Option<String>>,
    pub rotates: RotatesSession,
}

/// The context compaction of one host.
#[derive(Default)]
pub struct Compaction {
    runner: OnceLock<CompactionRunner>,
    pump: CancellationToken,
    sessions: OnceLock<SessionHooks>,
    compacted: Mutex<Vec<Compacted>>,
    cache_expiry_enabled: OnceLock<Arc<dyn Fn() -> bool + Send + Sync>>,
    before_expiry: OnceLock<CompactBeforeExpiry>,
}

/// A provider client as the runner sees it: the async client for the requests, the engine client for the members.
struct ClientRequest {
    id: ClientId,
    provider: String,
    mode: Option<Mode>,
    compacts_on_demand: bool,
    shared: SharedClient,
    client: Arc<dyn RuntimeClient>,
}

impl ProviderRequest for ClientRequest {
    fn client_id(&self) -> ClientId {
        self.id
    }

    fn provider(&self) -> &str {
        &self.provider
    }

    fn context_compaction(&self) -> Option<Mode> {
        self.mode
    }

    fn compacts_on_demand(&self) -> bool {
        self.compacts_on_demand
    }

    fn prompt_cache_ttl_ms(&self, external_thread_id: &str) -> Option<u64> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner).prompt_cache_ttl_ms(external_thread_id)
    }

    fn request<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        timeout: Option<Duration>,
    ) -> BoxFuture<'a, Result<Value, ClientError>> {
        Box::pin(async move {
            self.client
                .request(method, params, timeout)
                .await
                .map_err(|failure| crate::providers::client::engine_error(&self.provider, failure))
        })
    }

    fn notify(&self, method: &str, params: Option<Value>) {
        self.client.notify(method, params);
    }
}

/// The number of a port-table client id (`c12` is 12).
fn client_number(id: &str) -> Option<u64> {
    id.strip_prefix('c').and_then(|number| number.parse().ok())
}

/// A provider client as the runner's [`ProviderRequest`]. `None` when the client has no async client (it stopped).
pub fn provider_request(host: &AgentHost, client: &SharedClient) -> Option<Arc<dyn ProviderRequest>> {
    let id = client_number(&host.ports().client_id(client))?;
    let runtime_client = host.providers().runtime_client(client)?;
    let capabilities = client.lock().unwrap_or_else(PoisonError::into_inner).capabilities().clone();
    Some(Arc::new(ClientRequest {
        id: ClientId(id),
        provider: capabilities.provider.clone(),
        mode: capabilities.context_compaction,
        compacts_on_demand: capabilities.compacts_on_demand,
        shared: Arc::clone(client),
        client: runtime_client,
    }))
}

/// The client of a [`ProviderRequest`] the runner names (its id in the port table).
fn shared_client(host: &AgentHost, client: &dyn ProviderRequest) -> Option<SharedClient> {
    host.ports().client_of_id(&format!("c{}", client.client_id().0))
}

/// `ProviderPort` of the runner: `providers.clientForAgent(agent)` and `providers.isReady()`.
struct Directory(Weak<AgentHost>);

impl ProviderDirectory for Directory {
    fn client_for_agent(&self, agent_id: &str) -> Option<Arc<dyn ProviderRequest>> {
        let host = self.0.upgrade()?;
        let agent = host.store().ok()?.get(agent_id)?;
        let client = host.providers().client_for_agent(&Value::Object(agent))?;
        provider_request(&host, &client)
    }

    fn is_ready(&self) -> bool {
        self.0.upgrade().is_some_and(|host| host.providers().is_ready())
    }
}

const TOKEN_COUNTS_DELAY_MS: f64 = 5_000.0;

/// The hooks of the runner (`ContextCompactionOptions`).
struct Hooks(Weak<AgentHost>);

impl Hooks {
    fn host(&self) -> Option<Arc<AgentHost>> {
        self.0.upgrade()
    }
}

/// `emitError(code, error, agentId, context)` of a compaction notice.
fn emit_notice(host: &Arc<AgentHost>, notice: CompactionNotice) {
    let context = notice.context.map(|context| {
        let mut map = Map::new();
        if let Some(provider) = context.provider {
            map.insert("provider".into(), json!(provider));
        }
        if let Some(turn_id) = context.turn_id {
            map.insert("turnId".into(), json!(turn_id));
        }
        if let Some(severity) = context.severity {
            map.insert("severity".into(), json!(severity));
        }
        map
    });
    let error = crate::host::ReportedError::error(notice.text, None);
    host.emit_error(&notice.code, &error, notice.agent_id.as_deref(), context.as_ref(), None);
}

impl CompactionHost for Hooks {
    fn emit_error(&self, notice: CompactionNotice) {
        if let Some(host) = self.host() {
            emit_notice(&host, notice);
        }
    }

    fn schedule_drain(&self, agent_id: &str) {
        if let Some(host) = self.host() {
            host.schedule_drain(agent_id);
        }
    }

    /// `changed: () => this.#emitRuntimeSnapshot()`.
    fn changed(&self) {
        if let Some(host) = self.host() {
            crate::status::emit_runtime_snapshot(&host);
        }
    }

    fn compacted(&self, thread_id: &str) {
        let Some(host) = self.host() else { return };
        let hooks = host.compaction().compacted.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for hook in hooks {
            hook(&host, thread_id);
        }
    }

    fn compact_before_cache_expiry(&self, agent_id: &str, thread_id: &str) {
        let Some(host) = self.host() else { return };
        match host.compaction().before_expiry.get() {
            Some(hook) => hook(&host, agent_id, thread_id),
            None => tracing::debug!(agent_id, "No compaction before the cache expiry: its hook is not set."),
        }
    }

    fn cache_expiry_enabled(&self) -> bool {
        self.host().and_then(|host| host.compaction().cache_expiry_enabled.get().map(|enabled| enabled())).unwrap_or(true)
    }

    fn is_stopping(&self) -> bool {
        self.host().is_none_or(|host| host.is_stopping())
    }

    fn rotates_session(&self, agent_id: &str, thread_id: &str) -> bool {
        let Some(host) = self.host() else { return false };
        host.compaction().sessions.get().is_some_and(|sessions| (sessions.rotates)(&host, agent_id, thread_id))
    }

    /// `agentWorkingDirectory(agent)`: the workspace of the agent's project, else the agent's.
    fn working_directory(&self, agent_id: &str) -> Option<String> {
        let host = self.host()?;
        let agent = Value::Object(host.store().ok()?.get(agent_id)?);
        crate::engine_routes::workspace::agent_working_directory(&host, &agent).as_str().map(str::to_string)
    }

    fn new_compaction_id(&self) -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn load_session<'a>(
        &'a self,
        agent_id: &'a str,
        client: &'a dyn ProviderRequest,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        let call = self.host().and_then(|host| {
            let load = Arc::clone(&host.compaction().sessions.get()?.load);
            let shared = shared_client(&host, client)?;
            Some(load(host, agent_id.to_string(), shared, thread_id.to_string()))
        });
        Box::pin(async move {
            match call {
                Some(call) => call.await,
                None => Err("The thread lifecycle cannot load the session.".into()),
            }
        })
    }

    fn rotate_session<'a>(
        &'a self,
        agent_id: &'a str,
        client: &'a dyn ProviderRequest,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        let call = self.host().and_then(|host| {
            let rotate = Arc::clone(&host.compaction().sessions.get()?.rotate);
            let shared = shared_client(&host, client)?;
            Some(rotate(host, agent_id.to_string(), shared, thread_id.to_string()))
        });
        Box::pin(async move {
            match call {
                Some(call) => call.await,
                None => Err("The thread lifecycle cannot rotate the session.".into()),
            }
        })
    }
}

/// One `AgentContextState`: the display of an external thread under the app's thread id.
fn context_state(agent_id: &str, thread_id: &str, usage: Option<UsageShown>, compaction: Option<CompactionShown>) -> Value {
    json!({
        "agentId": agent_id,
        "threadId": thread_id,
        "usage": usage.as_ref().map_or(Value::Null, UsageShown::to_json),
        "compaction": compaction.as_ref().map_or(Value::Null, CompactionShown::to_json),
    })
}

impl Compaction {
    /// Makes the runner and starts its timer pump on the agent thread's runtime (at the host setup).
    pub fn start(&self, host: &Arc<AgentHost>) {
        let Some(runtime) = host.agent_runtime().cloned() else {
            tracing::error!("The context compaction has no agent runtime.");
            return;
        };
        let weak = Arc::downgrade(host);
        let runner = {
            let _entered = runtime.enter();
            CompactionRunner::new(
                Arc::new(Hooks(weak.clone())),
                Arc::new(Directory(weak)),
                Arc::new(SystemClock),
                CompactionOptions { usage_change_delay_ms: Some(TOKEN_COUNTS_DELAY_MS), ..CompactionOptions::default() },
            )
        };
        if self.runner.set(runner.clone()).is_err() {
            return;
        }
        let pump = self.pump.clone();
        runtime.spawn(async move { runner.run(pump).await });
    }

    /// The runner, when it started.
    pub fn runner(&self) -> Option<&CompactionRunner> {
        self.runner.get()
    }

    /// Sets the thread lifecycle's hooks (`loadSession`, `rotateSession`, `rotatesSession`).
    pub fn set_sessions(&self, hooks: SessionHooks) {
        if self.sessions.set(hooks).is_err() {
            tracing::warn!("The session hooks of the context compaction were already set.");
        }
    }

    /// Adds a `compacted(threadId)` listener (the channels, the messaging links).
    pub fn on_compacted(&self, hook: Compacted) {
        self.compacted.lock().unwrap_or_else(PoisonError::into_inner).push(hook);
    }

    /// Sets the setting `cacheExpiryCompaction` (`() => enabled`).
    pub fn set_cache_expiry_enabled(&self, enabled: Arc<dyn Fn() -> bool + Send + Sync>) {
        if self.cache_expiry_enabled.set(enabled).is_err() {
            tracing::warn!("The cache-expiry setting of the context compaction was already set.");
        }
    }

    /// Sets `compactBeforeCacheExpiry(agentId, threadId)`.
    pub fn set_compact_before_cache_expiry(&self, hook: CompactBeforeExpiry) {
        if self.before_expiry.set(hook).is_err() {
            tracing::warn!("The cache-expiry compaction hook was already set.");
        }
    }

    /// `mayDrain(agentId)`.
    pub fn may_drain(&self, agent_id: &str) -> bool {
        self.runner().is_none_or(|runner| runner.may_drain(agent_id))
    }

    /// `heldThreads(agentId)`.
    pub fn held_threads(&self, agent_id: &str) -> Vec<String> {
        self.runner().map(|runner| runner.held_threads(agent_id)).unwrap_or_default()
    }

    /// `forgetThread(threadId)`.
    pub fn forget_thread(&self, thread_id: &str) {
        if let Some(runner) = self.runner() {
            runner.forget_thread(thread_id);
        }
    }

    /// `endThread(threadId)`.
    pub fn end_thread(&self, thread_id: &str) {
        if let Some(runner) = self.runner() {
            runner.end_thread(thread_id);
        }
    }

    /// `forgetAgent(agentId)`.
    pub fn forget_agent(&self, agent_id: &str) {
        if let Some(runner) = self.runner() {
            runner.forget_agent(agent_id);
        }
    }

    /// `clientEnded(client)`.
    pub fn client_ended(&self, host: &AgentHost, client: &SharedClient) {
        if let (Some(runner), Some(id)) = (self.runner(), client_number(&host.ports().client_id(client))) {
            runner.client_ended(ClientId(id));
        }
    }

    /// `snapshot()`: the display of each agent's active main session.
    pub fn snapshot(&self, host: &Arc<AgentHost>) -> Vec<Value> {
        let (Some(runner), Ok(store)) = (self.runner(), host.store()) else { return Vec::new() };
        let mut states = Vec::new();
        for agent in store.list() {
            let text = |key: &str| agent.get(key).and_then(Value::as_str).filter(|text| !text.is_empty());
            let (Some(agent_id), Some(thread_id)) = (text("id"), text("threadId")) else { continue };
            let provider = text("provider").unwrap_or_default();
            let Some(external) = active_session(host, thread_id, provider) else { continue };
            if let Some((usage, compaction)) = runner.display(&external) {
                states.push(context_state(agent_id, thread_id, usage, compaction));
            }
        }
        states
    }

    /// `threadSnapshot(threads)`: the display of each `(agentId, threadId)`; a handoff client shows no
    /// `autoCompactAt`.
    pub fn thread_snapshot(&self, host: &Arc<AgentHost>, threads: &[(String, String)]) -> Vec<Value> {
        let Some(runner) = self.runner() else { return Vec::new() };
        if runner.displays_nothing() {
            return Vec::new();
        }
        let Ok(store) = host.store() else { return Vec::new() };
        let mut states = Vec::new();
        for (agent_id, thread_id) in threads {
            let Some(agent) = store.get(agent_id) else { continue };
            let provider = agent.get("provider").and_then(Value::as_str).unwrap_or_default();
            let Some(external) = active_session(host, thread_id, provider) else { continue };
            let Some((usage, compaction)) = runner.display(&external) else { continue };
            let handoff = host
                .providers()
                .client_for_agent(&Value::Object(agent.clone()))
                .is_some_and(|client| {
                    let guard = client.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.capabilities().context_compaction == Some(Mode::Handoff)
                });
            let usage = usage.map(|usage| if handoff { UsageShown { auto_compact_at: None, ..usage } } else { usage });
            states.push(context_state(agent_id, thread_id, usage, compaction));
            if states.len() == THREAD_SNAPSHOT_LIMIT {
                break;
            }
        }
        states
    }

    /// `dispose()`: the runner forgets its state and the pump stops.
    pub fn dispose(&self) {
        if let Some(runner) = self.runner() {
            runner.dispose();
        }
        self.pump.cancel();
    }
}

impl Drop for Compaction {
    /// The pump ends with the host.
    fn drop(&mut self) {
        self.pump.cancel();
    }
}

/// `store.database.activeProviderSession(threadId, provider)?.externalSessionId`.
pub(crate) fn active_session(host: &AgentHost, thread_id: &str, provider: &str) -> Option<String> {
    let session = host
        .with_db(|db| codebot_db::thread_misc::ProviderSessions::new(db).active(thread_id, provider))
        .ok()?
        .ok()??;
    session.get("externalSessionId").and_then(Value::as_str).map(str::to_string)
}

const STOPPED: &str = "The agent service has stopped.";
const NOT_STARTED: &str = "The context compaction did not start.";

fn status_of(value: &Value) -> CompactionStatus {
    match value.as_str() {
        Some("running") => CompactionStatus::Running,
        Some("completed") => CompactionStatus::Completed,
        _ => CompactionStatus::Failed,
    }
}

/// `comparison = "context"`.
fn comparison_of(value: &Value) -> TokenComparison {
    if value.as_str() == Some("none") { TokenComparison::None } else { TokenComparison::Context }
}

/// The runner's [`ProviderRequest`] of a client argument.
fn client_of(host: &AgentHost, request: &PortRequest<'_>, index: usize) -> Result<Arc<dyn ProviderRequest>, String> {
    let client = request.client_arg(index)?;
    provider_request(host, &client).ok_or_else(|| "The client of the compaction has stopped.".to_string())
}

/// The `compaction.*` ports of the engines in `scope` (`deps.compaction`).
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let answer = |name: &str, handler: fn(&Arc<AgentHost>, &CompactionRunner, &mut PortRequest<'_>) -> Result<Value, String>| {
        let host = weak.clone();
        ports.answer(scope, name, move |request| {
            let host = host.upgrade().ok_or(STOPPED)?;
            let runner = host.compaction().runner().cloned().ok_or(NOT_STARTED)?;
            handler(&host, &runner, request)
        });
    };
    let text = |request: &PortRequest<'_>, index: usize| request.str_arg(index).map(str::to_string);

    answer("compaction.mayDrain", |_, runner, request| Ok(json!(runner.may_drain(request.str_arg(0)?))));
    answer("compaction.heldThreads", |_, runner, request| Ok(json!(runner.held_threads(request.str_arg(0)?))));
    answer("compaction.forgetThread", |_, runner, request| {
        runner.forget_thread(request.str_arg(0)?);
        Ok(Value::Null)
    });
    answer("compaction.requested", |_, runner, request| Ok(json!(runner.requested(request.str_arg(0)?))));
    answer("compaction.isCompactionTurn", |_, runner, request| {
        Ok(json!(runner.is_compaction_turn(request.str_arg(0)?, request.str_arg(1)?)))
    });
    answer("compaction.usedPercent", |_, runner, request| {
        Ok(runner.used_percent(request.str_arg(0)?).map_or(Value::Null, |percent| json!(percent)))
    });
    answer("compaction.retrying", |_, runner, request| Ok(json!(runner.retrying(request.str_arg(0)?))));
    answer("compaction.repeatsCompaction", |_, runner, request| {
        Ok(json!(runner.repeats_compaction(request.str_arg(0)?)))
    });
    answer("compaction.runTimeoutMs", |_, runner, _| Ok(codebot_runtime::usage_limit_gate::num(runner.run_timeout_ms())));
    answer("compaction.beginTurn", |_, runner, request| {
        runner.begin_turn(request.str_arg(0)?);
        Ok(Value::Null)
    });
    answer("compaction.threadTurnEnded", |_, runner, request| {
        runner.thread_turn_ended(request.str_arg(0)?);
        Ok(Value::Null)
    });
    answer("compaction.markCompacted", |_, runner, request| {
        runner.mark_compacted(request.str_arg(0)?);
        Ok(Value::Null)
    });
    answer("compaction.abandonCompaction", |_, runner, request| {
        runner.abandon_compaction(request.str_arg(0)?);
        Ok(Value::Null)
    });
    answer("compaction.expectInput", |_, runner, request| {
        let characters = request.arg(1).as_f64().unwrap_or(0.0);
        runner.expect_input(request.str_arg(0)?, characters);
        Ok(Value::Null)
    });
    answer("compaction.observeCompaction", |_, runner, request| {
        runner.observe_compaction(request.str_arg(0)?, status_of(request.arg(1)), comparison_of(request.arg(2)));
        Ok(Value::Null)
    });
    answer("compaction.observeUsage", |_, runner, request| {
        let thread = request.str_arg(0)?.to_string();
        let used = request.arg(1).as_f64().unwrap_or(0.0);
        let window = request.arg(2).as_f64().unwrap_or(0.0);
        let native_managed = request.arg(3).as_bool().unwrap_or(false);
        let auto_compact_at = request.arg(4).as_f64();
        let estimated = request.arg(5).as_bool().unwrap_or(false);
        let categories = Some(request.arg(6).clone()).filter(|categories| !categories.is_null());
        runner.observe_usage(&thread, used, window, native_managed, auto_compact_at, estimated, categories);
        Ok(Value::Null)
    });
    answer("compaction.updateBudget", |_, runner, request| {
        let agent = request.arg(2).as_str().map(str::to_string);
        runner.update_budget(request.str_arg(0)?, request.arg(1), agent.as_deref());
        Ok(Value::Null)
    });
    answer("compaction.claimTurn", |_, runner, request| {
        Ok(json!(runner.claim_turn(request.str_arg(0)?, request.str_arg(1)?, request.str_arg(2)?)))
    });
    answer("compaction.providerRetried", |_, runner, request| {
        Ok(json!(runner.provider_retried(request.str_arg(0)?, request.str_arg(1)?, request.str_arg(2)?)))
    });
    answer("compaction.dropReservation", |_, runner, request| {
        runner.drop_reservation(request.str_arg(0)?, request.str_arg(1)?, request.str_arg(2)?);
        Ok(Value::Null)
    });
    answer("compaction.finish", |_, runner, request| {
        let completed = request.arg(2).as_str() == Some("completed");
        runner.finish(request.str_arg(0)?, request.str_arg(1)?, completed);
        Ok(Value::Null)
    });
    // `reserve(agentId, threadId, manual = false, turnId = null, reason)`.
    answer("compaction.reserve", |_, runner, request| {
        let (agent, thread) = (request.str_arg(0)?.to_string(), request.str_arg(1)?.to_string());
        let manual = request.arg(2).as_bool().unwrap_or(false);
        let turn = request.arg(3).as_str().map(str::to_string);
        let reason = request.arg(4).as_str().map(str::to_string);
        Ok(json!(runner.reserve(&agent, &thread, manual, turn.as_deref(), reason.as_deref())))
    });
    answer("compaction.threadIdle", |host, runner, request| {
        let client = client_of(host, request, 2)?;
        runner.thread_idle(request.str_arg(0)?, request.str_arg(1)?, client.as_ref());
        Ok(Value::Null)
    });
    answer("compaction.holdForRefusal", |host, runner, request| {
        let client = client_of(host, request, 2)?;
        runner.hold_for_refusal(request.str_arg(0)?, request.str_arg(1)?, client.as_ref());
        Ok(Value::Null)
    });
    // `request(agentId, threadId)`: the compaction runs before the engine goes on (TypeScript awaits it).
    let host_of_request = weak.clone();
    ports.answer_async(scope, "compaction.request", move |request| {
        let Some(host) = host_of_request.upgrade() else { return Answer::Now(Err(STOPPED.into())) };
        let Some(runner) = host.compaction().runner().cloned() else { return Answer::Now(Err(NOT_STARTED.into())) };
        let read = text(request, 0).and_then(|agent| Ok((agent, text(request, 1)?)));
        let (agent, thread) = match read {
            Ok(read) => read,
            Err(error) => return Answer::Now(Err(error)),
        };
        Answer::Later(Box::pin(async move {
            runner.request(&agent, &thread).await;
            Ok(Value::Null)
        }))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_id_of_the_port_table_is_its_number() {
        assert_eq!(client_number("c12"), Some(12));
        assert_eq!(client_number("12"), None);
        assert_eq!(client_number("cx"), None);
    }

    #[test]
    fn a_status_and_a_comparison_read_as_typescript_passes_them() {
        assert!(matches!(status_of(&json!("completed")), CompactionStatus::Completed));
        assert!(matches!(status_of(&json!("interrupted")), CompactionStatus::Failed));
        assert!(matches!(comparison_of(&Value::Null), TokenComparison::Context));
        assert!(matches!(comparison_of(&json!("none")), TokenComparison::None));
    }

    #[test]
    fn a_context_state_has_the_app_thread_and_null_parts() {
        assert_eq!(
            context_state("a", "t", None, None),
            json!({ "agentId": "a", "threadId": "t", "usage": null, "compaction": null })
        );
    }
}
