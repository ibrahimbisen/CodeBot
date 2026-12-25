//! The usage-limit and runtime follow-ups of `AgentService` that the drain scheduler and the usage-limit gate call
//! (`src/backend/agent-service.ts`): `#usageLimitMove`, `#followUsageLimit`, `#returnCheckPending`, `#poolMove`,
//! `#poolMoveWaits`, `#hasWaitingWork`, `#queuedContinuation`, `#moveInput`, `#settleHeldQueues`, `#retryHeldMoves`,
//! `#runtimeHandoverBusy`, `#startPendingRuntime`, `#followPendingRuntime`, `#requestedNewChats` with
//! `#startRequestedNewChat`, the drain hooks `followUsageLimit`, `followPendingRuntime`, `pendingRuntimeWaits`,
//! `startRequestedNewChat` and `dropRequestedNewChat`, and the gate's `held` / `released` / `readUsage` hooks.
//!
//! The TypeScript logic is here in full. Each call into a part that is not in the Rust host yet goes through one seam
//! function of the "Seams" section: it logs (a warning the first time, then at debug level) and gives the answer of
//! "nothing done" (no model move, no queue change). The owners of the seams are in `agent-host.md` (gap table).
//!
//! Owner: AGENT-ENGINES.
use super::drain;
use super::port_now;
use super::thread_calls;
use crate::error::{AgentError, AgentResult};
use crate::host::{AgentHost, ReportedError};
use crate::ports::Answer;
use crate::providers::failover::{
    self, DEFAULT_PROVIDER_ACCOUNT_ID, agent_model_choice, has_waiting_work, model_choice_ready, moves_in_pool,
    pool_backup, pool_pick, return_target, usage_limit_backup, usage_limit_of, usage_limit_ready,
};
use crate::providers::runtime::UsageScope;
use codebot_runtime::provider_request::BoxFuture;
use codebot_runtime::usage_limit_gate::LimitKey;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

/// The state of these follow-ups (one per host, in [`super::EngineRoutes`]).
#[derive(Default)]
pub struct Limits {
    /// `#requestedNewChats`: the agents that asked for a new chat when their queue is empty.
    requested_new_chats: Mutex<HashSet<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn limits(host: &AgentHost) -> &Limits {
    host.engine_routes().limits()
}

fn agent_of(host: &AgentHost, agent_id: &str) -> Option<Value> {
    host.store().ok()?.get(agent_id).map(Value::Object)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A JS truthy value (`Boolean(value)`) of a JSON field.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(on)) => *on,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

// ---------- `#requestedNewChats` ----------

/// `#requestedNewChats.add(agentId)`: the agent starts a new chat when its own chat has nothing left to run.
pub fn request_new_chat(host: &AgentHost, agent_id: &str) {
    lock(&limits(host).requested_new_chats).insert(agent_id.to_string());
}

/// `#requestedNewChats.has(agentId)`.
pub fn new_chat_requested(host: &AgentHost, agent_id: &str) -> bool {
    lock(&limits(host).requested_new_chats).contains(agent_id)
}

/// `#requestedNewChats.delete(agentId)`: true when the agent had asked.
pub fn forget_new_chat_request(host: &AgentHost, agent_id: &str) -> bool {
    lock(&limits(host).requested_new_chats).remove(agent_id)
}

/// `#startRequestedNewChat(agentId, queuedRuns)`.
pub async fn start_requested_new_chat(host: &Arc<AgentHost>, agent_id: &str, queued_runs: &[String]) {
    if !new_chat_requested(host, agent_id) {
        return;
    }
    let defaults = host.store().map(|store| store.agent_defaults()).unwrap_or(Value::Null);
    let Some(agent) = agent_of(host, agent_id).filter(|agent| new_chat_allowed(agent, &defaults)) else {
        forget_new_chat_request(host, agent_id);
        return;
    };
    if main_runs_background_work(host, &agent).await {
        return;
    }
    match clear_agent_context(host, agent_id, queued_runs).await {
        Ok(ClearOutcome::Cleared) => {
            forget_new_chat_request(host, agent_id);
            tracing::info!("Agent {agent_id} started a new chat.");
        }
        Ok(ClearOutcome::Busy) => {}
        Err(error) => {
            forget_new_chat_request(host, agent_id);
            host.emit_error("agent_new_chat_failed", &ReportedError::error(error.message, None), Some(agent_id), None, None);
        }
    }
}

/// `agentNewChatAllowed(agent, defaults)`: `agent.allowNewChat ?? defaults.allowNewChat`.
fn new_chat_allowed(agent: &Value, defaults: &Value) -> bool {
    match agent.get("allowNewChat").filter(|value| !value.is_null()) {
        Some(allowed) => truthy(Some(allowed)),
        None => truthy(defaults.get("allowNewChat")),
    }
}

/// `#threads.mainRunsBackgroundWork(agent)` (an `Effect<boolean>` with no failure: a failed request counts as false).
async fn main_runs_background_work(host: &Arc<AgentHost>, agent: &Value) -> bool {
    thread_calls::main_runs_background_work(host, agent).await.unwrap_or_else(|error| {
        tracing::warn!(error = %error.message, "The background work check of a provider session failed.");
        false
    })
}

// ---------- the waiting work of an agent ----------

fn texts(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

/// `#queuedContinuation(agentId)`: a queued message of a lane (own chat, task lanes, side lanes) continues work that a
/// usage limit stopped.
pub fn queued_continuation(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    host.mailbox().with(|mailbox| {
        let mut lanes: Vec<Option<String>> = vec![None];
        lanes.extend(mailbox.queued_task_ids(agent_id).into_iter().map(Some));
        lanes.extend(mailbox.side_lanes(agent_id, true).into_iter().map(Some));
        lanes.iter().any(|lane| {
            mailbox
                .next_queued(agent_id, lane.as_deref())
                .ok()
                .flatten()
                .is_some_and(|next| next.get("resumeAfterUsageLimit").is_some())
        })
    })
}

/// A read for a boolean decision: a failure is logged and counts as `false` (the TypeScript reads do not fail; here a
/// part that is not in the host fails its port).
fn or_false(result: AgentResult<bool>, what: &str) -> bool {
    result.unwrap_or_else(|error| {
        tracing::debug!(what, error = %error.message, "A read of the usage-limit follow-up failed.");
        false
    })
}

/// `#runsTurn(agentId)`.
fn runs_turn(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    or_false(crate::conversation::runs_turn(host, agent_id), "runsTurn")
}

// ---------- the usage-limit move ----------

/// A model move of `#usageLimitMove`: the update input and its `ModelMove` (`pool`, `return`, `provider-error`, or
/// none).
#[derive(Debug, Clone, PartialEq)]
pub struct LimitMove {
    pub input: Map<String, Value>,
    pub kind: Option<&'static str>,
}

/// `#moveInput(agentId, choice, reasoningEffort)`.
pub(crate) fn move_input(host: &AgentHost, agent_id: &str, choice: &Value, effort: Option<&Value>) -> Map<String, Value> {
    let provider = text(choice, "provider");
    let model = failover::agent_models(host, choice)
        .into_iter()
        .find(|option| text(option, "provider") == provider && text(option, "id") == text(choice, "model"));
    let supported = |effort: &Value| {
        model.as_ref().is_some_and(|model| {
            model.get("supportedReasoningEfforts").and_then(Value::as_array).is_some_and(|list| list.contains(effort))
        })
    };
    let effort = match (&model, effort) {
        (Some(model), Some(effort)) if !supported(effort) => model.get("defaultReasoningEffort").cloned(),
        (Some(model), None) => model.get("defaultReasoningEffort").cloned(),
        (_, effort) => effort.cloned(),
    };
    let mut input = Map::new();
    input.insert("agentId".into(), json!(agent_id));
    input.insert("provider".into(), choice.get("provider").cloned().unwrap_or(Value::Null));
    input.insert("model".into(), choice.get("model").cloned().unwrap_or(Value::Null));
    input.insert("providerAccountId".into(), choice.get("providerAccountId").cloned().unwrap_or(Value::Null));
    if let Some(effort) = effort {
        input.insert("reasoningEffort".into(), effort);
    }
    input
}

/// `#poolMove(agent)`: the pool account the agent moves to, `None` when it stays.
fn pool_move(host: &Arc<AgentHost>, agent: &Value) -> Option<Value> {
    let agent_id = text(agent, "id").unwrap_or_default();
    let choice = agent_model_choice(agent);
    if !moves_in_pool(host, agent, agent_id) {
        return None;
    }
    let provider = text(&choice, "provider").unwrap_or_default();
    failover::read_pool_when_stale(host, provider);
    let current = text(&choice, "providerAccountId").unwrap_or(DEFAULT_PROVIDER_ACCOUNT_ID).to_string();
    let model = text(&choice, "model");
    let pick = pool_pick(host, provider, model, Some(&current), false, agent_id);
    if let Some(pick) = &pick {
        host.providers().set_pool_in_use(provider, Some(pick));
    }
    let pick = pick.or_else(|| failover::account_to_wait_on(host, provider, model, &current, agent_id));
    let pick = pick.filter(|pick| *pick != current)?;
    let mut moved = Map::new();
    moved.insert("provider".into(), json!(provider));
    moved.insert("model".into(), choice.get("model").cloned().unwrap_or(Value::Null));
    if pick != DEFAULT_PROVIDER_ACCOUNT_ID {
        moved.insert("providerAccountId".into(), json!(pick));
    }
    Some(Value::Object(moved))
}

/// `#usageLimitMove(agentId)`.
pub fn usage_limit_move(host: &Arc<AgentHost>, agent_id: &str) -> Option<LimitMove> {
    let agent = agent_of(host, agent_id)?;
    let gate = host.usage_limits();
    let busy = |host: &Arc<AgentHost>| runs_turn(host, agent_id) || has_started_delivery(host, agent_id);
    let pooled = if busy(host)
        || !moves_in_pool(host, &agent, agent_id)
        || !has_waiting_work(host, agent_id)
    {
        None
    } else {
        pool_move(host, &agent)
    };
    if let Some(pooled) = pooled {
        let mut input = Map::new();
        input.insert("agentId".into(), json!(agent_id));
        input.insert("provider".into(), pooled.get("provider").cloned().unwrap_or(Value::Null));
        input.insert("model".into(), pooled.get("model").cloned().unwrap_or(Value::Null));
        input.insert("providerAccountId".into(), pooled.get("providerAccountId").cloned().unwrap_or(Value::Null));
        return Some(LimitMove { input, kind: Some("pool") });
    }
    let usage_limit_return = agent.get("usageLimitReturn").filter(|value| value.is_object());
    if usage_limit_return.is_none() && !truthy(agent.get("backupModels")) {
        return None;
    }
    if busy(host) {
        return None;
    }
    let agent_effort = agent.get("reasoningEffort");
    if let Some(return_to) = usage_limit_return.map(|choice| return_target(host, choice, agent_id))
        && usage_limit_ready(host, &return_to)
        && gate.return_confirmed(&usage_limit_of(&return_to))
    {
        let mut input = move_input(host, agent_id, &return_to, return_to.get("reasoningEffort").or(agent_effort));
        if truthy(return_to.get("fastMode")) {
            input.insert("fastMode".into(), json!(true));
            if truthy(return_to.get("ultrafast")) {
                input.insert("ultrafast".into(), json!(true));
            }
        }
        return Some(LimitMove { input, kind: Some("return") });
    }
    let limited = !gate.may_drain(agent_id);
    if limited && gate.may_try(agent_id) && model_choice_ready(host, &agent_model_choice(&agent)) {
        return None;
    }
    let failed = !limited && gate.passes_over(agent_id);
    if !limited && !failed {
        return None;
    }
    if !has_waiting_work(host, agent_id) {
        return None;
    }
    let started_work = queued_continuation(host, agent_id);
    let next = usage_limit_backup(host, agent_id, started_work)?;
    let mut input = move_input(host, agent_id, &next, agent_effort);
    input.insert("leaveUsageLimit".into(), json!(true));
    Some(LimitMove { input, kind: failed.then_some("provider-error") })
}

/// `#returnCheckPending(agentId)`: the gate still checks the model the agent returns to.
pub fn return_check_pending(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let Some(agent) = agent_of(host, agent_id) else { return false };
    let Some(return_to) = agent.get("usageLimitReturn").filter(|value| value.is_object()) else { return false };
    host.usage_limits().return_pending(&usage_limit_of(&return_target(host, return_to, agent_id)))
}

/// `#poolMoveWaits(agentId)`: a pool move waits while the agent's Claude session still runs background work.
async fn pool_move_waits(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let Some(agent) = agent_of(host, agent_id) else { return false };
    if !host.usage_limits().may_drain(agent_id) || !usage_limit_ready(host, &agent_model_choice(&agent)) {
        return false;
    }
    let providers = host.providers();
    let own_process_works = text(&agent, "provider") == Some("claude")
        && providers.runs_on_own_process(agent_id)
        && providers.client_for_agent(&agent).is_some_and(|client| {
            client.lock().unwrap_or_else(std::sync::PoisonError::into_inner).runs_background_work()
        });
    own_process_works || main_runs_background_work(host, &agent).await
}

/// `#followUsageLimit(agentId)`: moves the agent to the model of its usage-limit move; true when it moved.
pub async fn follow_usage_limit(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let moved = run_exclusive(host, async {
        let limit_move =
            if host.lifecycle().deleting().contains(agent_id) { None } else { usage_limit_move(host, agent_id) };
        let Some(limit_move) = limit_move else { return Ok(false) };
        // A return to the model from before a limit can wait too.
        if matches!(limit_move.kind, Some("pool" | "return")) && pool_move_waits(host, agent_id).await {
            tracing::info!(agent_id, "A pool move waits: the agent's Claude session still runs background work.");
            return Ok(false);
        }
        apply_agent_update(host, limit_move.input, limit_move.kind).await
    })
    .await;
    moved.unwrap_or_else(|error| {
        host.emit_error("usage_limit_switch_failed", &ReportedError::error(error.message, None), Some(agent_id), None, None);
        false
    })
}

/// The drain hook `followUsageLimit(agentId)`: true when a follow-up took the agent's lane (it schedules the drain
/// when it ends).
pub fn follow_usage_limit_hook(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    if crate::providers::account_use::switch_before_next_message(host, agent_id) {
        return true;
    }
    if start_pending_runtime(host, agent_id) {
        return true;
    }
    if usage_limit_move(host, agent_id).is_none() {
        crate::usage_handoff::maybe_start(host, agent_id);
        return return_check_pending(host, agent_id);
    }
    let agent = agent_id.to_string();
    host.spawn(move |host| async move {
        let moved = follow_usage_limit(&host, &agent).await;
        if !moved
            && !host.usage_limits().may_drain(&agent)
            && let Err(error) = settle_held_queues(&host, std::slice::from_ref(&agent)).await
        {
            host.emit_error("usage_limit_hold_failed", &ReportedError::error(error.message, None), Some(&agent), None, None);
        }
        if moved && let Err(error) = channels_wake(&host).await {
            host.emit_error("channel_coordination_failed", &ReportedError::error(error.message, None), Some(&agent), None, None);
        }
        drain::schedule_drain_following(&host, &agent, moved);
    });
    true
}

// ---------- held queues ----------

/// `#settleHeldQueues(agentIds)`: the channel messages of held agents go back to their channels, and the queued runs of
/// routines that skip at a limit are cancelled.
pub async fn settle_held_queues(host: &Arc<AgentHost>, agent_ids: &[String]) -> AgentResult<()> {
    channels_wake(host).await?;
    for agent_id in agent_ids {
        for delivery_id in queued_delivery_ids(host, agent_id) {
            if crate::threads::deps::channel_assignment_for_delivery(host, &delivery_id)?.is_none()
                || !crate::threads::deps::requeue_channel_delivery(host, &delivery_id, false).await?
            {
                continue;
            }
            mailbox_cancel(host, agent_id, &delivery_id).await?;
            crate::threads::deps::emit_queue(host, agent_id);
        }
        let skipped = routines_skipped_at_limit(host, agent_id);
        if skipped.is_empty() {
            continue;
        }
        for delivery in queued_routine_deliveries(host, agent_id)? {
            if text(&delivery, "status") != Some("queued") {
                continue;
            }
            let sender = delivery.get("sender").unwrap_or(&Value::Null);
            if text(sender, "kind") != Some("routine") {
                continue;
            }
            if text(sender, "routineId").is_some_and(|routine| skipped.contains(routine)) {
                queue_cancel(host, agent_id, text(&delivery, "id").unwrap_or_default()).await?;
            }
        }
    }
    Ok(())
}

/// `#retryHeldMoves()`: each held agent with waiting work that a backup or a pool account can take drains again.
pub fn retry_held_moves(host: &Arc<AgentHost>) {
    let Ok(store) = host.store() else { return };
    let gate = host.usage_limits();
    for agent in store.list() {
        let Some(agent_id) = agent.get("id").and_then(Value::as_str) else { continue };
        if !gate.may_drain(agent_id)
            && has_waiting_work(host, agent_id)
            && (usage_limit_backup(host, agent_id, queued_continuation(host, agent_id))
                .is_some()
                || pool_backup(host, agent_id))
        {
            drain::schedule_drain(host, agent_id);
        }
    }
    if !gate.limited_agents().is_empty() {
        crate::status::emit_runtime_snapshot(host);
    }
}

/// The gate's `hooks.held(agentIds)`.
fn held(host: &Arc<AgentHost>, agent_ids: &[String]) {
    let settle: Vec<String> = agent_ids
        .iter()
        .filter(|agent_id| {
            let started_work = queued_continuation(host, agent_id);
            usage_limit_backup(host, agent_id, started_work).is_none() && !pool_backup(host, agent_id)
        })
        .cloned()
        .collect();
    for agent_id in agent_ids {
        failover::note_haiku_skipped(host, agent_id);
        drain::schedule_drain(host, agent_id);
    }
    host.spawn(move |host| async move {
        if let Err(error) = settle_held_queues(&host, &settle).await {
            host.emit_error("usage_limit_hold_failed", &ReportedError::error(error.message, None), None, None, None);
        }
        for agent_id in &settle {
            crate::usage_handoff::maybe_start(&host, agent_id);
        }
    });
}

/// The gate's `hooks.released(limit)`.
fn released(host: &Arc<AgentHost>, limit: &LimitKey) {
    let limit = limit.clone();
    host.spawn(move |host| async move {
        failover::forget_haiku_skipped(&host, &limit.provider, &limit.model);
        if let Err(error) = channels_wake(&host).await {
            host.emit_error("usage_limit_release_failed", &ReportedError::error(error.message, None), None, None, None);
        }
        crate::usage_limits::released_drains(&host, &limit);
        retry_held_moves(&host);
    });
}

// ---------- the pending runtime ----------

/// `#runtimeHandoverBusy(agentId)`: a turn, a started message, a working task or a persisted active turn of the agent.
pub fn runtime_handover_busy(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    if runs_turn(host, agent_id) || has_started_delivery(host, agent_id) {
        return true;
    }
    let working = host.conversation().with(host, |runtime| runtime.working_task_snapshots(agent_id));
    if working.is_ok_and(|snapshots| !snapshots.is_empty()) {
        return true;
    }
    let Some(thread_id) = agent_of(host, agent_id).and_then(|agent| text(&agent, "threadId").map(str::to_string))
    else {
        return false;
    };
    if thread_id.is_empty() {
        return false;
    }
    let Ok(store) = host.store() else { return false };
    let active = store.database().with(|db| {
        codebot_db::conversation_queries::read_active_turn_id(db.connection(), agent_id, Some(&thread_id))
    });
    matches!(active, Ok(Some(_)))
}

/// `#pendingRuntimeDue(agentId)`.
fn pending_runtime_due(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    agent_of(host, agent_id).is_some_and(|agent| truthy(agent.get("pendingRuntime")))
        && !runtime_handover_busy(host, agent_id)
}

/// The drain hook `pendingRuntimeWaits(agentId)`.
pub fn pending_runtime_waits(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    agent_of(host, agent_id).is_some_and(|agent| truthy(agent.get("pendingRuntime")))
        && runtime_handover_busy(host, agent_id)
}

/// `#startPendingRuntime(agentId)` (the drain hook `followPendingRuntime`): true when the pending runtime switch
/// started; the drain follows when it ends.
pub fn start_pending_runtime(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    if !pending_runtime_due(host, agent_id) {
        return false;
    }
    let agent = agent_id.to_string();
    host.spawn(move |host| async move {
        let moved = follow_pending_runtime(&host, &agent).await;
        let follow = moved || !pending_runtime_due(&host, &agent);
        drain::schedule_drain_following(&host, &agent, follow);
    });
    true
}

/// `#followPendingRuntime(agentId)`: the agent takes the runtime it chose for its next turn; true when it did.
/// The provider is started before the endpoint lock is taken: a start can wait for a long time (a slow `initialize`),
/// and other agents' updates wait for that lock. The update under the lock then finds the provider running; when this
/// start fails, the update starts it again and reports the failure.
pub async fn follow_pending_runtime(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let provider = agent_of(host, agent_id)
        .and_then(|agent| agent.get("pendingRuntime").and_then(|pending| pending.get("provider")).and_then(Value::as_str).map(str::to_owned));
    if let Some(provider) = provider {
        let _ = host.providers().ensure_provider(&provider).await;
    }
    let switched = run_exclusive(host, async {
        let Some(agent) = agent_of(host, agent_id) else { return Ok(false) };
        let pending = agent.get("pendingRuntime").filter(|pending| truthy(Some(pending)));
        let Some(pending) = pending else { return Ok(false) };
        if runtime_handover_busy(host, agent_id) || host.lifecycle().deleting().contains(agent_id) {
            return Ok(false);
        }
        let mut input = Map::new();
        input.insert("agentId".into(), json!(agent_id));
        for key in ["provider", "model", "reasoningEffort"] {
            if let Some(value) = pending.get(key) {
                input.insert(key.into(), value.clone());
            }
        }
        input.insert("providerAccountId".into(), pending.get("providerAccountId").cloned().unwrap_or(Value::Null));
        apply_agent_update(host, input, Some("next-turn")).await
    })
    .await;
    match switched {
        Ok(switched) => switched,
        Err(error) => {
            host.emit_error("pending_runtime_switch_failed", &ReportedError::error(error.message, None), Some(agent_id), None, None);
            if runtime_handover_busy(host, agent_id) {
                return false;
            }
            clear_pending_runtime(host, agent_id);
            false
        }
    }
}

/// The failure path of `#followPendingRuntime`: the pending runtime goes (and a pinned account that the agent no
/// longer uses), then `agents-changed`.
fn clear_pending_runtime(host: &Arc<AgentHost>, agent_id: &str) {
    let Ok(store) = host.store() else { return };
    let agent = agent_of(host, agent_id);
    let stale_pin = agent.as_ref().is_some_and(|agent| {
        agent.get("pinnedAccountId").is_some_and(|pin| !pin.is_null())
            && text(agent, "pinnedAccountId") != Some(text(agent, "providerAccountId").unwrap_or(DEFAULT_PROVIDER_ACCOUNT_ID))
    });
    let mut input = Map::new();
    input.insert("agentId".into(), json!(agent_id));
    input.insert("pendingRuntime".into(), Value::Null);
    if stale_pin {
        input.insert("pinnedAccountId".into(), Value::Null);
    }
    if store.update_agent(&input, None).is_ok()
        && let Err(error) = crate::lifecycle::emit_agents_changed(host)
    {
        tracing::warn!(agent_id, error = %error.message, "The agent list was not sent.");
    }
}

// ---------- hooks ----------

/// Registers the drain hooks of this module and sets the gate's `held` / `released` hooks.
pub(super) fn install(host: &Arc<AgentHost>) {
    crate::providers::account_use::install(host);
    let ports = host.ports();
    let scope = "drain";
    let weak = Arc::downgrade(host);
    let agent = |request: &crate::ports::PortRequest<'_>| request.arg(0).as_str().unwrap_or_default().to_string();
    ports.answer(scope, "hooks.followUsageLimit", port_now(&weak, move |host, request| {
        Ok(json!(follow_usage_limit_hook(host, &agent(request))))
    }));
    ports.answer(scope, "hooks.followPendingRuntime", port_now(&weak, move |host, request| {
        Ok(json!(start_pending_runtime(host, &agent(request))))
    }));
    ports.answer(scope, "hooks.pendingRuntimeWaits", port_now(&weak, move |host, request| {
        Ok(json!(pending_runtime_waits(host, &agent(request))))
    }));
    ports.answer(scope, "hooks.dropRequestedNewChat", port_now(&weak, move |host, request| {
        let agent_id = agent(request);
        if forget_new_chat_request(host, &agent_id) {
            tracing::info!("Agent {agent_id} dropped its new chat request: a turn in its chat started first.");
        }
        Ok(Value::Null)
    }));
    let weak_for = weak.clone();
    ports.answer_async(scope, "hooks.startRequestedNewChat", move |request| {
        let Some(host) = weak_for.upgrade() else {
            return Answer::Now(Err(AgentError::text("error.app.notReady").message));
        };
        let agent_id = agent(request);
        let queued_runs = texts(request.arg(1));
        Answer::Later(Box::pin(async move {
            start_requested_new_chat(&host, &agent_id, &queued_runs).await;
            Ok(Value::Null)
        }))
    });
    host.usage_limits().set_held(Arc::new(held));
    host.usage_limits().set_released(Arc::new(released));
    host.usage_limits().set_read_usage(Arc::new(read_usage));
}

/// `readUsage(provider, model, accountId)`.
fn read_usage(host: &Arc<AgentHost>, limit: &LimitKey) -> BoxFuture<'static, Result<Option<Value>, String>> {
    let host = Arc::clone(host);
    let scope = UsageScope { provider: limit.provider.clone(), model: limit.model.clone(), account_id: limit.account_id.clone() };
    Box::pin(async move { host.providers().usage(Some(scope), None).await.map(Some).map_err(|error| error.message()) })
}

// ---------- Seams: the parts that are not in the Rust host yet ----------

/// `#endpoints.runExclusive(work)`.
pub(crate) async fn run_exclusive<T>(host: &Arc<AgentHost>, work: impl std::future::Future<Output = T>) -> T {
    let _endpoints = host.endpoints_exclusive().await;
    work.await
}

/// `yield* #applyAgentUpdate(input, undefined, move); return true` (AGENT-PROV's agent update path).
async fn apply_agent_update(host: &Arc<AgentHost>, input: Map<String, Value>, kind: Option<&'static str>) -> AgentResult<bool> {
    Box::pin(crate::providers::agent_update::apply_agent_update(host, input, None, kind, false)).await?;
    Ok(true)
}

/// The end of `clearAgentContext`.
enum ClearOutcome {
    Cleared,
    /// `ContextResetBusyError`: the request stays.
    Busy,
}

/// `clearAgentContext(agentId, queuedRuns)` (AGENT-STORE's `lifecycle::context`).
async fn clear_agent_context(host: &Arc<AgentHost>, agent_id: &str, queued_runs: &[String]) -> AgentResult<ClearOutcome> {
    match Box::pin(crate::lifecycle::context::clear_agent_context(host, agent_id, queued_runs)).await {
        Ok(()) => Ok(ClearOutcome::Cleared),
        Err(error) if crate::lifecycle::context::is_context_reset_busy(&error) => Ok(ClearOutcome::Busy),
        Err(error) => Err(error),
    }
}

/// `channels.wake()` (AGENT-TASKS).
async fn channels_wake(host: &Arc<AgentHost>) -> AgentResult<()> {
    crate::channels::dispatch::wake(host, None)
}


/// `#mailbox.hasStartedDelivery(agentId)`.
fn has_started_delivery(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    host.mailbox().with(|store| store.has_started_delivery(agent_id))
}

/// `#mailbox.queuedDeliveryIds(agentId)`.
fn queued_delivery_ids(host: &Arc<AgentHost>, agent_id: &str) -> Vec<String> {
    host.mailbox().with(|store| store.queued_delivery_ids(agent_id))
}

/// `#mailbox.cancel(agentId, deliveryId)` (AGENT-MAILBOX).
async fn mailbox_cancel(host: &Arc<AgentHost>, agent_id: &str, delivery_id: &str) -> AgentResult<()> {
    host.mailbox().with(|store| store.cancel_now(agent_id, delivery_id))
}

/// `[...this.listQueue(agentId).deliveries, ...this.#mailbox.taskRoutineDeliveries(agentId)]` (AGENT-MAILBOX).
fn queued_routine_deliveries(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<Value>> {
    let mut deliveries = crate::mailbox::channels::list_queue(host, agent_id)
        .get("deliveries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    deliveries.extend(host.mailbox().with(|store| store.task_routine_deliveries(agent_id))?);
    Ok(deliveries)
}

/// `#queue.cancel(agentId, deliveryId)` (AGENT-MAILBOX).
async fn queue_cancel(host: &Arc<AgentHost>, agent_id: &str, delivery_id: &str) -> AgentResult<()> {
    crate::threads::deps::cancel_queued_message(host, agent_id, delivery_id).await
}

/// The ids of the agent's routines that skip a run at a usage limit
/// (`#routines.listRecordsFor(agentId).filter((routine) => routine.limitPolicy === "skip")`, REV-BD).
fn routines_skipped_at_limit(host: &Arc<AgentHost>, agent_id: &str) -> HashSet<String> {
    crate::routine_crud::list_records(host, agent_id)
        .unwrap_or_default()
        .iter()
        .filter(|routine| text(routine, "limitPolicy") == Some("skip"))
        .filter_map(|routine| text(routine, "id").map(str::to_string))
        .collect()
}
