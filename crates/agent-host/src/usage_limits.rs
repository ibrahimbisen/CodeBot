//! `UsageLimitGate` of the agent service (`src/backend/agent/usage-limit-gate.ts`, `agent-service.ts`: 1830): the
//! usage limits and provider failures that hold an agent's model, on the recorded state machine of codebot-runtime
//! ([`UsageGateRunner`]). The runner's timers and usage reads run on the agent thread's runtime, so its hooks run there,
//! as the TypeScript gate's did in the event loop.
//!
//! - The `usageLimits.*` ports of the engines (the turn loop and the drain scheduler) are [`register_ports`].
//! - The hooks: `emit` and `emitRuntimeSnapshot` (the host), `scheduleDrain` ([`AgentHost::schedule_drain`]),
//!   `readUsage` (the providers part sets it with [`UsageLimits::set_read_usage`]), and `held` / `released` (the
//!   failover and queue work of `agent-service.ts`, set with [`UsageLimits::set_held`] and
//!   [`UsageLimits::set_released`]). With no hook set, `held` and `released` schedule the drains that TypeScript
//!   schedules, and a usage read answers `null` (the gate then keeps its own timers).
//!
//! Owner: RT-WIRE3.
use crate::host::AgentHost;
use crate::ports::PortRequest;
use codebot_runtime::provider_request::BoxFuture;
use codebot_runtime::service_clock::SystemClock;
use codebot_runtime::usage_gate_runner::{UsageGateHost, UsageGateRunner};
use codebot_runtime::usage_limit_gate::{Agent, LimitKey};
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock, Weak};
use tokio_util::sync::CancellationToken;

/// `hooks.readUsage(provider, model, accountId)`: the provider's usage (`null` when it has none); `Err` is a failed
/// read (`UsageReadFailed`), which counts as `null`.
pub type ReadUsage =
    Arc<dyn Fn(&Arc<AgentHost>, &LimitKey) -> BoxFuture<'static, Result<Option<Value>, String>> + Send + Sync>;
/// `hooks.held(agentIds)`: the agents whose model a limit now holds.
pub type Held = Arc<dyn Fn(&Arc<AgentHost>, &[String]) + Send + Sync>;
/// `hooks.released(limit)`: a limit ended.
pub type Released = Arc<dyn Fn(&Arc<AgentHost>, &LimitKey) + Send + Sync>;

/// The usage-limit gate of one host.
#[derive(Default)]
pub struct UsageLimits {
    runner: OnceLock<UsageGateRunner>,
    pump: CancellationToken,
    read_usage: OnceLock<ReadUsage>,
    held: OnceLock<Held>,
    released: OnceLock<Released>,
}

/// [`UsageGateHost`] of a host.
struct GateHost(Weak<AgentHost>);

impl UsageGateHost for GateHost {
    /// `store.list()`.
    fn agents(&self) -> Vec<Agent> {
        let Some(host) = self.0.upgrade() else { return Vec::new() };
        let Ok(store) = host.store() else { return Vec::new() };
        store.list().into_iter().map(|agent| Agent::from_json(&Value::Object(agent))).collect()
    }

    fn emit_usage_limit_reached(&self, agent_id: &str, provider: &str, resets_at: Option<f64>, agent_count: usize) {
        let Some(host) = self.0.upgrade() else { return };
        host.emit(json!({
            "type": "usage-limit-reached",
            "agentId": agent_id,
            "provider": provider,
            "resetsAt": resets_at.map_or(Value::Null, codebot_runtime::usage_limit_gate::num),
            "agentCount": agent_count,
        }));
    }

    fn emit_runtime_snapshot(&self) {
        if let Some(host) = self.0.upgrade() {
            crate::status::emit_runtime_snapshot(&host);
        }
    }

    fn schedule_drain(&self, agent_id: &str) {
        if let Some(host) = self.0.upgrade() {
            host.schedule_drain(agent_id);
        }
    }

    fn held(&self, agent_ids: &[String]) {
        let Some(host) = self.0.upgrade() else { return };
        match host.usage_limits().held.get() {
            Some(held) => held(&host, agent_ids),
            None => agent_ids.iter().for_each(|agent_id| host.schedule_drain(agent_id)),
        }
    }

    fn released(&self, limit: &LimitKey) {
        let Some(host) = self.0.upgrade() else { return };
        match host.usage_limits().released.get() {
            Some(released) => released(&host, limit),
            None => released_drains(&host, limit),
        }
    }

    fn read_usage(&self, _read_id: u64, limit: &LimitKey) -> BoxFuture<'static, Result<Option<Value>, String>> {
        let Some(host) = self.0.upgrade() else { return Box::pin(async { Ok(None) }) };
        match host.usage_limits().read_usage.get() {
            Some(read) => read(&host, limit),
            None => Box::pin(async { Ok(None) }),
        }
    }
}

/// The drains of `released`: each agent that waits to return to the released model.
pub fn released_drains(host: &Arc<AgentHost>, limit: &LimitKey) {
    let Ok(store) = host.store() else { return };
    for agent in store.list() {
        let returns = agent.get("usageLimitReturn").filter(|choice| choice.is_object());
        let waits = returns.is_some_and(|choice| {
            choice.get("provider").and_then(Value::as_str) == Some(limit.provider.as_str())
                && choice.get("model").and_then(Value::as_str) == Some(limit.model.as_str())
        });
        if waits && let Some(agent_id) = agent.get("id").and_then(Value::as_str) {
            host.schedule_drain(agent_id);
        }
    }
}

/// A limit as the runtime snapshot shows it (`providerAccountId` only for an account).
fn model_entry(limit: LimitKey) -> Value {
    let mut entry = Map::new();
    entry.insert("provider".into(), json!(limit.provider));
    entry.insert("model".into(), json!(limit.model));
    if let Some(account) = limit.account_id.filter(|account| !account.is_empty()) {
        entry.insert("providerAccountId".into(), json!(account));
    }
    Value::Object(entry)
}

impl UsageLimits {
    /// Makes the gate and starts its timer pump on the agent thread's runtime (at the host setup).
    pub fn start(&self, host: &Arc<AgentHost>) {
        let Some(runtime) = host.agent_runtime().cloned() else {
            tracing::error!("The usage-limit gate has no agent runtime.");
            return;
        };
        let runner = {
            let _entered = runtime.enter();
            UsageGateRunner::new(Arc::new(GateHost(Arc::downgrade(host))), Arc::new(SystemClock))
        };
        if self.runner.set(runner.clone()).is_err() {
            return;
        }
        let pump = self.pump.clone();
        runtime.spawn(async move { runner.run(pump).await });
    }

    /// The gate, when it started.
    pub fn runner(&self) -> Option<&UsageGateRunner> {
        self.runner.get()
    }

    /// Sets `hooks.readUsage` (the providers part).
    pub fn set_read_usage(&self, hook: ReadUsage) {
        if self.read_usage.set(hook).is_err() {
            tracing::warn!("The usage read of the usage-limit gate was already set.");
        }
    }

    /// Sets `hooks.held`.
    pub fn set_held(&self, hook: Held) {
        if self.held.set(hook).is_err() {
            tracing::warn!("The held hook of the usage-limit gate was already set.");
        }
    }

    /// Sets `hooks.released`.
    pub fn set_released(&self, hook: Released) {
        if self.released.set(hook).is_err() {
            tracing::warn!("The released hook of the usage-limit gate was already set.");
        }
    }

    /// `mayDrain(agentId)`.
    pub fn may_drain(&self, agent_id: &str) -> bool {
        self.runner().is_none_or(|gate| gate.may_drain(agent_id))
    }

    /// `passesOver(agentId)`.
    pub fn passes_over(&self, agent_id: &str) -> bool {
        self.runner().is_some_and(|gate| gate.passes_over(agent_id))
    }

    /// `mayTry(agentId)`.
    pub fn may_try(&self, agent_id: &str) -> bool {
        self.runner().is_some_and(|gate| gate.may_try(agent_id))
    }

    /// `isLimited(limit)`.
    pub fn is_limited(&self, limit: &LimitKey) -> bool {
        self.runner().is_some_and(|gate| gate.is_limited(limit))
    }

    /// `returnPending(limit)`.
    pub fn return_pending(&self, limit: &LimitKey) -> bool {
        self.runner().is_some_and(|gate| gate.inspect(|state| state.return_pending(limit)))
    }

    /// `isFailed(limit)`.
    pub fn is_failed(&self, limit: &LimitKey) -> bool {
        self.runner().is_some_and(|gate| gate.is_failed(limit))
    }

    /// `isSpent(limit)`.
    pub fn is_spent(&self, limit: &LimitKey) -> bool {
        self.runner().is_some_and(|gate| gate.inspect(|state| state.is_spent(limit)))
    }

    /// `failureKey(agentId, model)`.
    pub fn failure_key(&self, agent_id: &str, model: Option<&str>) -> Option<String> {
        self.runner().and_then(|gate| gate.inspect(|state| state.failure_key(agent_id, model)))
    }

    /// `backupWaitEnd(backups)`.
    pub fn backup_wait_end(&self, backups: &[LimitKey]) -> Option<f64> {
        self.runner().and_then(|gate| gate.backup_wait_end(backups))
    }

    /// `limitedAgents()`: `(agentId, resetsAt)`.
    pub fn limited_agents(&self) -> Vec<(String, Option<f64>)> {
        self.runner().map(|gate| gate.inspect(|state| state.limited_agents())).unwrap_or_default()
    }

    /// When the reached limit of this model starts new, when the gate holds it.
    pub fn limit_reset(&self, limit: &LimitKey) -> Option<f64> {
        self.runner().and_then(|gate| gate.inspect(|state| state.limit_reset(limit)))
    }

    /// `limitedModels()`.
    pub fn limited_models(&self) -> Vec<LimitKey> {
        self.runner().map(|gate| gate.inspect(|state| state.limited_models())).unwrap_or_default()
    }

    /// `failedModels()`.
    pub fn failed_models(&self) -> Vec<LimitKey> {
        self.runner().map(|gate| gate.inspect(|state| state.failed_models())).unwrap_or_default()
    }

    /// `limitedModels()` as the runtime snapshot shows it.
    pub fn limited_models_json(&self) -> Vec<Value> {
        self.limited_models().into_iter().map(model_entry).collect()
    }

    /// `failedModels()` as the runtime snapshot shows it.
    pub fn failed_models_json(&self) -> Vec<Value> {
        self.failed_models().into_iter().map(model_entry).collect()
    }

    /// `limitedAgents()` as the runtime snapshot shows it (`{ agentId, resetsAt }`).
    pub fn limited_agents_json(&self) -> Vec<Value> {
        self.limited_agents()
            .into_iter()
            .map(|(agent_id, resets_at)| {
                json!({ "agentId": agent_id, "resetsAt": resets_at.map_or(Value::Null, codebot_runtime::usage_limit_gate::num) })
            })
            .collect()
    }

    /// `retry(agentId)`.
    pub fn retry(&self, agent_id: &str) {
        if let Some(gate) = self.runner() {
            gate.retry(agent_id);
        }
    }

    /// `chosen(agentId, limit)`.
    pub fn chosen(&self, agent_id: &str, limit: &LimitKey) {
        if let Some(gate) = self.runner() {
            gate.chosen(agent_id, limit);
        }
    }

    /// `tryStarted(agentId)`.
    pub fn try_started(&self, agent_id: &str) {
        if let Some(gate) = self.runner() {
            gate.try_started(agent_id);
        }
    }

    /// `returnConfirmed(limit)`.
    pub fn return_confirmed(&self, limit: &LimitKey) -> bool {
        self.runner().is_some_and(|gate| gate.return_confirmed(limit))
    }

    /// `failed(agentId, model, resetDelayMs, spent, refused, notOffered)`.
    pub fn failed(
        &self,
        agent_id: &str,
        model: Option<&str>,
        reset_delay_ms: Option<f64>,
        spent: bool,
        refused: bool,
        not_offered: bool,
    ) {
        if let Some(gate) = self.runner() {
            gate.failed(agent_id, model, reset_delay_ms, spent, refused, not_offered);
        }
    }

    /// `notOffered(agentId, model)`.
    pub fn not_offered(&self, agent_id: &str, model: Option<&str>) {
        if let Some(gate) = self.runner() {
            gate.not_offered(agent_id, model);
        }
    }

    /// `reached(agentId, resetsAt, model)`.
    pub fn reached(&self, agent_id: &str, resets_at: Option<f64>, model: Option<&str>) {
        if let Some(gate) = self.runner() {
            gate.reached(agent_id, resets_at, model);
        }
    }

    /// `completed(agentId, model)`.
    pub fn completed(&self, agent_id: &str, model: Option<&str>) {
        if let Some(gate) = self.runner() {
            gate.completed(agent_id, model);
        }
    }

    /// `accountReset(provider, accountId)`.
    pub fn account_reset(&self, provider: &str, account_id: Option<&str>) {
        if let Some(gate) = self.runner() {
            gate.account_reset(provider, account_id);
        }
    }

    /// `credentialChanged(provider, accountId)`.
    pub fn credential_changed(&self, provider: &str, account_id: Option<&str>) {
        if let Some(gate) = self.runner() {
            gate.credential_changed(provider, account_id);
        }
    }

    /// `dispose()`: the gate forgets its limits and the pump stops.
    pub fn dispose(&self) {
        if let Some(gate) = self.runner() {
            gate.dispose();
        }
        self.pump.cancel();
    }
}

impl Drop for UsageLimits {
    /// The pump ends with the host.
    fn drop(&mut self) {
        self.pump.cancel();
    }
}

const STOPPED: &str = "The agent service has stopped.";

/// `string | null` (an absent argument is `null`).
fn optional_text<'a>(request: &'a PortRequest<'_>, index: usize) -> Option<&'a str> {
    request.arg(index).as_str()
}

fn number(request: &PortRequest<'_>, index: usize) -> Option<f64> {
    request.arg(index).as_f64()
}

fn flag(request: &PortRequest<'_>, index: usize) -> bool {
    request.arg(index).as_bool().unwrap_or(false)
}

/// The `usageLimits.*` ports of the engines in `scope` (`deps.usageLimits`).
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let answer = |name: &str, handler: fn(&UsageLimits, &mut PortRequest<'_>) -> Result<Value, String>| {
        let host = weak.clone();
        ports.answer(scope, name, move |request| {
            let host = host.upgrade().ok_or(STOPPED)?;
            handler(host.usage_limits(), request)
        });
    };
    answer("usageLimits.mayDrain", |gate, request| Ok(json!(gate.may_drain(request.str_arg(0)?))));
    answer("usageLimits.mayTry", |gate, request| Ok(json!(gate.may_try(request.str_arg(0)?))));
    answer("usageLimits.passesOver", |gate, request| Ok(json!(gate.passes_over(request.str_arg(0)?))));
    answer("usageLimits.tryStarted", |gate, request| {
        gate.try_started(request.str_arg(0)?);
        Ok(Value::Null)
    });
    answer("usageLimits.retry", |gate, request| {
        gate.retry(request.str_arg(0)?);
        Ok(Value::Null)
    });
    answer("usageLimits.failureKey", |gate, request| {
        Ok(gate.failure_key(request.str_arg(0)?, optional_text(request, 1)).map_or(Value::Null, Value::String))
    });
    answer("usageLimits.failed", |gate, request| {
        let agent = request.str_arg(0)?.to_string();
        let model = optional_text(request, 1).map(str::to_string);
        let delay = number(request, 2);
        gate.failed(&agent, model.as_deref(), delay, flag(request, 3), flag(request, 4), flag(request, 5));
        Ok(Value::Null)
    });
    answer("usageLimits.notOffered", |gate, request| {
        gate.not_offered(request.str_arg(0)?, optional_text(request, 1));
        Ok(Value::Null)
    });
    answer("usageLimits.reached", |gate, request| {
        gate.reached(request.str_arg(0)?, number(request, 1), optional_text(request, 2));
        Ok(Value::Null)
    });
    answer("usageLimits.completed", |gate, request| {
        gate.completed(request.str_arg(0)?, optional_text(request, 1));
        Ok(Value::Null)
    });
    answer("usageLimits.isLimited", |gate, request| Ok(json!(gate.is_limited(&LimitKey::from_json(request.arg(0))))));
    answer("usageLimits.isFailed", |gate, request| Ok(json!(gate.is_failed(&LimitKey::from_json(request.arg(0))))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_entry_names_the_account_only_when_there_is_one() {
        assert_eq!(model_entry(LimitKey::new("codex", None, "m")), json!({ "provider": "codex", "model": "m" }));
        assert_eq!(
            model_entry(LimitKey::new("claude", Some("work"), "m")),
            json!({ "provider": "claude", "model": "m", "providerAccountId": "work" })
        );
    }

    #[test]
    fn a_gate_that_did_not_start_holds_nothing() {
        let gate = UsageLimits::default();
        assert!(gate.may_drain("a"));
        assert!(!gate.may_try("a") && !gate.passes_over("a"));
        assert!(gate.limited_agents_json().is_empty());
        assert_eq!(gate.failure_key("a", None), None);
    }
}
