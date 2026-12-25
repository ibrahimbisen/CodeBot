//! The drain route: `#drain` of `AgentService` (the TypeScript `DrainScheduler` of
//! `src/backend/agent/drain-scheduler.ts`) over the Rust drain engine (`runtime:drain.*`), and the hooks of its
//! constructor in `agent-service.ts` that are AgentService code.
//!
//! - One queue ([`DrainRoute`]): the drain requests start one after another, in the order they were sent, from the
//!   agent thread. A request that waits for the app (or for a provider) holds back no later one. A method that
//!   TypeScript calls and does not wait for (`scheduleDrain`, `scheduleDrains`, ...) is sent and not waited for; a
//!   failure is logged (TypeScript throws the synchronous part into the caller).
//! - The first request starts the engines ([`super::start_engines`]): the thread lifecycle config, then
//!   `runtime:drain.init {nativeThreads: true, ownLanes: true}`, so the drain's `threads.*` ports run on the thread
//!   lifecycle, and each lane runs on its own, as a fiber of TypeScript: the start of one agent holds back no other.
//! - The reads that TypeScript makes at once (`ownChatHold`, `taskHold`, `modelForTurn`, ...) read the scheduler at
//!   once ([`codebot_runtime::host_ports::engines::Engines::drain_read`]) with the ports answered on the agent thread.
//!   Known difference: while a drain request works (its port calls come back to the agent thread), they read the
//!   scheduler as the last request left it.
//! - The effects that TypeScript forks come as the reply's `actions`: `settleStaleTurn` runs `#settleStaleTurn` and
//!   then `finishSettlingTurn`, `recoverOrphans` runs `#recoverOrphanedDeliveries` and then `finishRecovery`. A due
//!   timer and a lane of the engine send their reply as the event `runtime:drain.changed`; its actions run the same way
//!   (TypeScript keeps the failure of a lane in the lane's completion; here it is logged).
//! - `taskFor(agentId)` / `pendingTasks()`: [`task_for`].
//!
//! Owner: AGENT-ENGINES.
use super::{InlinePorts, boot, port_now, reply_result, start_engines};
use crate::error::{AgentError, AgentResult};
use crate::host::{AgentHost, ReportedError};
use crate::ports::PortRequest;
use codebot_runtime::drain_scheduler::DrainScheduler;
use codebot_runtime::host_ports::HostCall;
use codebot_runtime::host_ports::engines::{DRAIN_CHANGED_EVENT, EngineError};
use codebot_runtime::turn_lifecycle::TurnPorts;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use tokio::sync::{mpsc, oneshot};

/// One drain request of the queue.
struct Job {
    method: &'static str,
    params: Value,
    reply: Option<oneshot::Sender<AgentResult<Value>>>,
}

/// The state of the drain route.
pub struct DrainRoute {
    queue: OnceLock<mpsc::UnboundedSender<Job>>,
    /// Requests sent and not yet ended.
    pending: AtomicUsize,
    /// The boot requests that run now: they hold the agent engine of the runtime also while they wait for a port.
    boot_requests: AtomicUsize,
    /// `#settlingStaleTaskTurns`.
    settling_stale_task_turns: Mutex<HashSet<String>>,
}

impl Default for DrainRoute {
    fn default() -> Self {
        Self {
            queue: OnceLock::new(),
            pending: AtomicUsize::new(0),
            boot_requests: AtomicUsize::new(0),
            settling_stale_task_turns: Mutex::default(),
        }
    }
}

impl DrainRoute {
    fn send(&self, job: Job) -> bool {
        let Some(queue) = self.queue.get() else { return false };
        self.pending.fetch_add(1, Ordering::SeqCst);
        if queue.send(job).is_ok() {
            return true;
        }
        self.ended();
        false
    }

    fn ended(&self) {
        self.pending.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Starts the queue and registers the drain scope's answers of this route and the `turns` ports of `#drain`.
pub(super) fn install(host: &Arc<AgentHost>) {
    let (sender, jobs) = mpsc::unbounded_channel();
    if host.engine_routes().drain().queue.set(sender).is_err() {
        return;
    }
    host.spawn(move |host| {
        let weak = Arc::downgrade(&host);
        drop(host);
        run_queue(weak, jobs)
    });
    let weak = Arc::downgrade(host);
    host.ports().on_event(DRAIN_CHANGED_EVENT, move |payload| {
        let Some(host) = weak.upgrade() else { return };
        let text = |key: &str| payload.get(key).and_then(Value::as_str).unwrap_or_default();
        let ended = match payload.get("reply") {
            Some(reply) => take_reply(&host, text("cause"), reply).map(drop),
            None => Err(AgentError::new(text("error"))),
        };
        if let Err(error) = ended {
            let (cause, agent_id) = (text("cause"), text("agentId"));
            tracing::warn!(cause, agent_id, error = %error.message, "Work of the drain scheduler failed.");
        }
    });
    host.set_schedule_drain(Arc::new(schedule_drain));
    host.mailbox().queue_state().set_schedule_drain(Arc::new(schedule_drain));
    host.mailbox().sync_state().set_queue_hold(Arc::new(queue_hold));
    register_hooks(host);
    register_turn_ports(host);
}

/// The queue: a request starts when the one before it has worked until its first wait. The rest of a request runs on
/// the agent thread beside the queue.
async fn run_queue(host: Weak<AgentHost>, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some(Job { method, params, reply }) = jobs.recv().await {
        let Some(host) = host.upgrade() else { break };
        let started = start(&host, method, params).await;
        host.spawn(move |host| async move {
            let result = match started {
                Ok(running) => match running.await {
                    Ok(reply) => take_reply(&host, method, &reply),
                    Err(error) => Err(AgentError::new(error.message)),
                },
                Err(error) => Err(error),
            };
            match reply {
                Some(reply) => {
                    let _ = reply.send(result);
                }
                None => {
                    if let Err(error) = result {
                        tracing::warn!(method, error = %error.message, "A drain request failed.");
                    }
                }
            }
            host.engine_routes().drain().ended();
        });
    }
}

/// Starts one `runtime:drain.<method>` request: it has the engine when this ends.
async fn start(
    host: &Arc<AgentHost>,
    method: &'static str,
    params: Value,
) -> AgentResult<impl Future<Output = Result<Value, EngineError>> + Send + use<>> {
    start_engines(host).await?;
    host.start_drain(method, params).await.map_err(|error| AgentError::new(error.message))
}

/// The result of a drain reply; runs its actions.
fn take_reply(host: &Arc<AgentHost>, method: &str, reply: &Value) -> AgentResult<Value> {
    for action in reply.get("actions").and_then(Value::as_array).into_iter().flatten() {
        let action = action.clone();
        host.spawn(move |host| async move { run_action(&host, &action).await });
    }
    reply_result(host, "drain", method, reply)
}

/// A fork of the scheduler, then the report of its end (`Effect.ensuring`).
async fn run_action(host: &Arc<AgentHost>, action: &Value) {
    let field = |key: &str| action.get(key).and_then(Value::as_str).map(str::to_string);
    let agent_id = field("agentId").unwrap_or_default();
    match action.get("kind").and_then(Value::as_str) {
        Some("settleStaleTurn") => {
            let (thread_id, turn_id) = (field("threadId").unwrap_or_default(), field("turnId").unwrap_or_default());
            if let Err(error) = settle_stale_turn(host, &agent_id, &thread_id, &turn_id, field("channelLane")).await {
                tracing::warn!(agent_id, turn_id, %error, "A stale turn was not settled.");
            }
            tell(host, "finishSettlingTurn", json!({ "turnId": turn_id }));
        }
        Some("recoverOrphans") => {
            if let Err(error) = recover_orphaned_deliveries(host, &agent_id).await {
                tracing::warn!(agent_id, %error, "Orphaned messages were not recovered.");
            }
            tell(host, "finishRecovery", json!({ "agentId": agent_id }));
        }
        other => tracing::warn!(kind = ?other, "The Rust drain scheduler asked for an unknown action."),
    }
}

// ---------- the API of `#drain` ----------

/// A request that the caller does not wait for.
fn tell(host: &Arc<AgentHost>, method: &'static str, params: Value) {
    if !host.engine_routes().drain().send(Job { method, params, reply: None }) {
        tracing::warn!(method, "The drain queue is closed.");
    }
}

/// Counts a boot request as running until it is dropped.
pub(super) struct BootRuns(Arc<AgentHost>);

impl Drop for BootRuns {
    fn drop(&mut self) {
        self.0.engine_routes().drain().boot_requests.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Marks a boot request as running (see [`ask`]).
pub(super) fn boot_runs(host: &Arc<AgentHost>) -> BootRuns {
    host.engine_routes().drain().boot_requests.fetch_add(1, Ordering::SeqCst);
    BootRuns(Arc::clone(host))
}

/// True when a wait for the queue could wait for itself: inside a port answer that waits while a boot request runs. That
/// request holds the agent engine until it ends, and it may be the one that waits for this answer. (A drain request
/// gives the engine back while it waits, so an answer of a drain port may ask the scheduler, as in TypeScript.)
fn waits_for_itself(host: &Arc<AgentHost>) -> bool {
    crate::ports::answering().is_some() && host.engine_routes().drain().boot_requests.load(Ordering::SeqCst) > 0
}

/// A request whose result the caller waits for. From a port answer that waits while a boot request runs, a request with
/// no result (`map(drop)` callers) is sent and not waited for (known difference: TypeScript runs it at once; here it
/// runs after the boot request).
async fn ask(host: &Arc<AgentHost>, method: &'static str, params: Value) -> AgentResult<Value> {
    if waits_for_itself(host) {
        tracing::debug!(method, "A drain request from a port answer runs after the boot request that may wait for it.");
        tell(host, method, params);
        return Ok(Value::Null);
    }
    ask_now(host, method, params).await
}

/// A request whose result the caller reads: from a port answer that waits while a boot request runs it fails at once
/// (waiting would wait for itself).
async fn ask_result(host: &Arc<AgentHost>, method: &'static str, params: Value) -> AgentResult<Value> {
    if waits_for_itself(host) {
        return Err(AgentError::new(format!("The drain request {method} cannot run inside a running boot request.")));
    }
    ask_now(host, method, params).await
}

async fn ask_now(host: &Arc<AgentHost>, method: &'static str, params: Value) -> AgentResult<Value> {
    let (reply, result) = oneshot::channel();
    if !host.engine_routes().drain().send(Job { method, params, reply: Some(reply) }) {
        return Err(AgentError::text("error.app.notReady"));
    }
    result.await.map_err(|_| AgentError::text("error.app.notReady"))?
}

/// `scheduleDrain(agentId)` (`followUsageLimit` true).
pub fn schedule_drain(host: &Arc<AgentHost>, agent_id: &str) {
    schedule_drain_following(host, agent_id, true);
}

/// `scheduleDrain(agentId, followUsageLimit)`.
pub fn schedule_drain_following(host: &Arc<AgentHost>, agent_id: &str, follow_usage_limit: bool) {
    tell(host, "scheduleDrain", json!({ "agentId": agent_id, "followUsageLimit": follow_usage_limit }));
}

/// `scheduleDrains(agentIds)`.
pub fn schedule_drains(host: &Arc<AgentHost>, agent_ids: &[String]) {
    tell(host, "scheduleDrains", json!({ "agentIds": agent_ids }));
}

/// `retrySlotWaiters()`.
pub fn retry_slot_waiters(host: &Arc<AgentHost>) {
    tell(host, "retrySlotWaiters", json!({}));
}

/// `forgetAgent(agentId)`.
pub fn forget_agent(host: &Arc<AgentHost>, agent_id: &str) {
    tell(host, "forgetAgent", json!({ "agentId": agent_id }));
}

/// `drainAgent(agentId)`: the agent's queue drains now, and the caller waits for it.
pub async fn drain_agent(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    ask(host, "drainAgent", json!({ "agentId": agent_id })).await.map(drop)
}

/// `providerResumed(provider)`.
pub fn provider_resumed(host: &Arc<AgentHost>, provider: &str) {
    tell(host, "providerResumed", json!({ "provider": provider }));
}

/// `settleUnconfirmedStart(deliveryId)`.
pub fn settle_unconfirmed_start(host: &Arc<AgentHost>, delivery_id: &str) {
    tell(host, "settleUnconfirmedStart", json!({ "deliveryId": delivery_id }));
}

/// `markRequeuedAtLimit(agentId)`.
pub fn mark_requeued_at_limit(host: &Arc<AgentHost>, agent_id: &str) {
    tell(host, "markRequeuedAtLimit", json!({ "agentId": agent_id }));
}

/// `endPlanContinuation(agentId, taskId)`.
pub async fn end_plan_continuation(host: &Arc<AgentHost>, agent_id: &str, task_id: Option<&str>) -> AgentResult<()> {
    ask(host, "endPlanContinuation", json!({ "agentId": agent_id, "taskId": task_id })).await.map(drop)
}

/// `startDelivery(context, planNote)`.
pub async fn start_delivery(host: &Arc<AgentHost>, context: Value, plan_note: Option<String>) -> AgentResult<()> {
    ask(host, "startDelivery", json!({ "context": context, "planNote": plan_note })).await.map(drop)
}

/// A hold of `holdSessionSettings(agentId)`; give it to [`release_session_settings`] (TypeScript: the release
/// function; a second release does nothing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsHold(u64);

/// `holdSessionSettings(agentId)`.
pub async fn hold_session_settings(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<SettingsHold> {
    let hold = ask_result(host, "holdSessionSettings", json!({ "agentId": agent_id })).await?;
    hold.as_u64().map(SettingsHold).ok_or_else(|| AgentError::new("The drain scheduler gave no settings hold."))
}

/// The release of a [`SettingsHold`].
pub async fn release_session_settings(host: &Arc<AgentHost>, hold: SettingsHold) -> AgentResult<()> {
    ask(host, "releaseSessionSettings", json!({ "hold": hold.0 })).await.map(drop)
}

/// `taskFor(agentId)`, or `pendingTasks()` without an agent: the end of the lanes that the requests sent so far
/// scheduled, `None` when there is no request and no lane. A port answer of a lane gets `None`: the wait could wait for
/// itself.
pub fn task_for(host: &Arc<AgentHost>, agent_id: Option<&str>) -> Option<impl Future<Output = ()> + 'static + use<>> {
    let engines = host.engines().ok()?;
    let route = host.engine_routes().drain();
    if matches!(crate::ports::answering(), Some("drain" | "threads")) || waits_for_itself(host) {
        return None;
    }
    if route.pending.load(Ordering::SeqCst) == 0 && engines.drain_tasks(agent_id).is_none() {
        return None;
    }
    let (reply, result) = oneshot::channel();
    let sent = route.send(Job { method: "runScheduled", params: json!({}), reply: Some(reply) });
    let agent_id = agent_id.map(str::to_string);
    Some(async move {
        if sent {
            let _ = result.await;
        }
        if let Some(lanes) = engines.drain_tasks(agent_id.as_deref()) {
            lanes.await;
        }
    })
}

// ---------- the reads that TypeScript makes at once ----------

/// A synchronous read of the scheduler on the agent thread (at once there; from another thread it waits for the agent
/// thread, so never call it on an async worker thread).
fn read<R: Send + 'static>(
    host: &Arc<AgentHost>,
    work: impl FnOnce(&mut DrainScheduler, &mut dyn TurnPorts) -> Result<R, codebot_runtime::turn_lifecycle::TurnError>
    + Send
    + 'static,
) -> AgentResult<R> {
    host.run_blocking(move |host| {
        let engines = host.engines()?;
        let mut ports = InlinePorts { host: &host, scope: "drain" };
        engines.drain_read(None, &mut ports, work).map_err(|error| AgentError::new(turn_error_text(error)))
    })?
}

pub(super) fn turn_error_text(error: codebot_runtime::turn_lifecycle::TurnError) -> String {
    match error {
        codebot_runtime::turn_lifecycle::TurnError::Port(message) => message,
        codebot_runtime::turn_lifecycle::TurnError::Unsupported(why) => why.to_string(),
    }
}

/// `ownChatHold(agentId)`: why the agent's own chat does not start its next message now, `None` when it may.
pub fn own_chat_hold(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Option<&'static str>> {
    let agent = agent_id.to_string();
    read(host, move |drain, ports| drain.own_chat_hold(ports, &agent))
}

/// `taskHold(agentId, taskId)`.
pub fn task_hold(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<Option<&'static str>> {
    let (agent, task) = (agent_id.to_string(), task_id.to_string());
    read(host, move |drain, ports| drain.task_hold(ports, &agent, &task))
}

/// `mayDrain(agentId)`.
pub fn may_drain(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    let agent = agent_id.to_string();
    read(host, move |drain, ports| drain.may_drain(ports, &agent))
}

/// `channelTurnLimit(agentId)`.
pub fn channel_turn_limit(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<i64> {
    let agent = agent_id.to_string();
    read(host, move |drain, ports| drain.channel_turn_limit(ports, &agent))
}

/// `channelTurnFull(agentId, channelId)`.
pub fn channel_turn_full(host: &Arc<AgentHost>, agent_id: &str, channel_id: &str) -> AgentResult<bool> {
    let (agent, channel) = (agent_id.to_string(), channel_id.to_string());
    read(host, move |drain, ports| drain.channel_turn_full(ports, &agent, &channel))
}

/// `messagingTurnActive(agentId)`.
pub fn messaging_turn_active(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    let agent = agent_id.to_string();
    read(host, move |drain, ports| drain.messaging_turn_active(ports, &agent))
}

/// `awaitsEndpointReload(agentId)`.
pub fn awaits_endpoint_reload(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    let agent = agent_id.to_string();
    read(host, move |drain, ports| drain.awaits_endpoint_reload(ports, &agent))
}

/// `holdsSessionSettings(agentId)`.
pub fn holds_session_settings(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    let agent = agent_id.to_string();
    read(host, move |drain, _| Ok(drain.holds_session_settings(&agent)))
}

/// `modelForTurn(agentId, turnId)`.
pub fn model_for_turn(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<Option<String>> {
    let (agent, turn) = (agent_id.to_string(), turn_id.to_string());
    read(host, move |drain, _| Ok(drain.model_for_turn(&agent, &turn)))
}

/// `hasStartingDeliveries(provider)`.
pub fn has_starting_deliveries(host: &Arc<AgentHost>, provider: &str) -> AgentResult<bool> {
    let provider = provider.to_string();
    read(host, move |drain, _| Ok(drain.has_starting_deliveries(&provider)))
}

/// `drainCalls(agentId)` (a test count of the scheduler).
pub fn drain_calls(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<u64> {
    let agent = agent_id.to_string();
    read(host, move |drain, _| Ok(drain.drain_calls(&agent)))
}

// ---------- the queue holds of `MailboxSync` ----------

/// `hooks.queueHold(agentId)` of `MailboxSync` (`agent-service.ts`): the channel hold of an agent that runs one turn at
/// a time, else `#providerRestartHold`, else `#signInHold`.
fn queue_hold(host: &Arc<AgentHost>, agent_id: &str) -> Option<Value> {
    if let Some(hold) = channel_hold(host, agent_id) {
        return Some(hold);
    }
    let store = host.store().ok()?;
    let agent = Value::Object(store.get(agent_id)?);
    let provider = crate::providers::runtime::provider_for_agent(&agent);
    let reload = awaits_endpoint_reload(host, agent_id).unwrap_or_else(|error| {
        tracing::debug!(agent_id, error = %error.message, "The endpoint reload of an agent could not be read.");
        false
    });
    if host.providers().is_replacing_cli(&provider) || reload {
        return Some(json!({ "reason": "provider-restart", "provider": provider }));
    }
    match own_chat_hold(host, agent_id) {
        Ok(Some("sign-in")) => Some(json!({ "reason": "sign-in", "provider": provider })),
        Ok(_) => None,
        Err(error) => {
            tracing::debug!(agent_id, error = %error.message, "The hold of an agent's chat could not be read.");
            None
        }
    }
}

/// `this.#tasks.oneTurnAtATime(agentId) ? this.channels.queueHold(agentId) : null`.
fn channel_hold(host: &Arc<AgentHost>, agent_id: &str) -> Option<Value> {
    if !crate::threads::tasks::one_turn_at_a_time(host, agent_id).unwrap_or(false) {
        return None;
    }
    match crate::channels::queue_hold(host, agent_id) {
        Ok(hold) => hold.is_object().then_some(hold),
        Err(error) => {
            tracing::debug!(agent_id, error = %error.message, "The channel work of an agent could not be read.");
            None
        }
    }
}

// ---------- the hooks of the `DrainScheduler` constructor that are AgentService code ----------

/// A synchronous answer of another part's port in the drain scope (the mailbox queries, as the engine asks them).
fn port(host: &Arc<AgentHost>, name: &str, args: Vec<Value>) -> Result<Value, String> {
    host.ports().handle(&HostCall::new("drain", None, name, args))
}

fn is_empty_list(value: &Value) -> bool {
    value.as_array().is_none_or(Vec::is_empty)
}

/// `#turnRunsNowhere(agentId, turnId, channelLaneId)`.
fn turn_runs_nowhere(
    host: &Arc<AgentHost>,
    agent_id: &str,
    turn_id: &str,
    channel_lane: Option<&str>,
) -> Result<bool, String> {
    let turns = host.turns();
    if host.is_stopping()
        || !turns.has_ended(turn_id)
        || turns.turn_started_at(turn_id).is_some()
        || turns.is_completing(turn_id)
    {
        return Ok(false);
    }
    let shown = host.conversation().with(host, |runtime| runtime.targets_with_turn(&[turn_id.to_string()]))?;
    if shown.is_empty() {
        return Ok(false);
    }
    if !is_empty_list(&port(host, "mailbox.findDeliveriesByTurn", vec![json!(agent_id), json!(turn_id)])?) {
        return Ok(false);
    }
    let mut args = vec![json!(agent_id)];
    args.extend(channel_lane.map(|lane| json!(lane)));
    if !is_empty_list(&port(host, "mailbox.startingDeliveriesForAgent", args)?) {
        return Ok(false);
    }
    Ok(turns.working_codex_children(host, agent_id, turn_id).is_empty())
}

/// `#settleStaleTurn(agentId, threadId, turnId, channelLaneId)`.
async fn settle_stale_turn(
    host: &Arc<AgentHost>,
    agent_id: &str,
    thread_id: &str,
    turn_id: &str,
    channel_lane: Option<String>,
) -> Result<(), String> {
    if !turn_runs_nowhere(host, agent_id, turn_id, channel_lane.as_deref())? {
        return Ok(());
    }
    tracing::warn!(
        agent_id,
        thread_id,
        turn_id,
        "A chat turn that no provider runs held the agent's queue. It ends as interrupted."
    );
    host.turns().settle_orphaned_turn(host, agent_id, Some(thread_id), turn_id, "interrupted").await;
    Ok(())
}

/// `#mayRecoverOrphanedDeliveries(agentId)`.
fn may_recover_orphaned_deliveries(host: &Arc<AgentHost>, agent_id: &str) -> Result<bool, String> {
    if host.is_stopping() || !boot::has_orphaned_own_chat_delivery(host, agent_id).map_err(|error| error.message)? {
        return Ok(false);
    }
    let store = host.store().map_err(|error| error.message)?;
    let Some(agent) = store.list().into_iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id))
    else {
        return Ok(false);
    };
    let provider = agent.get("provider").and_then(Value::as_str).unwrap_or_default();
    Ok(host.providers().client_for(provider).is_some())
}

/// `#recoverOrphanedDeliveries(agentId)`.
async fn recover_orphaned_deliveries(host: &Arc<AgentHost>, agent_id: &str) -> Result<(), String> {
    if !may_recover_orphaned_deliveries(host, agent_id)? {
        return Ok(());
    }
    tracing::warn!(agent_id, "A message that no provider runs held the agent's queue. CodeBot settles it again.");
    if let Err(error) = boot::reconcile_unresolved_deliveries(host, Some(agent_id)).await {
        host.emit_error("delivery_reconcile_failed", &ReportedError::error(error.message, None), Some(agent_id), None, None);
    }
    if !boot::has_orphaned_own_chat_delivery(host, agent_id).map_err(|error| error.message)? {
        schedule_drain(host, agent_id);
    }
    Ok(())
}

/// `#settleStaleTaskTurnsOnce(agentId)`.
pub fn settle_stale_task_turns_once(host: &Arc<AgentHost>, agent_id: &str) {
    let route = host.engine_routes().drain();
    if !route.settling_stale_task_turns.lock().unwrap_or_else(PoisonError::into_inner).insert(agent_id.to_string()) {
        return;
    }
    let agent = agent_id.to_string();
    host.spawn(move |host| async move {
        if let Err(error) = settle_stale_task_turns(&host, &agent).await {
            host.emit_error("stale_task_settlement_failed", &ReportedError::error(error, None), Some(&agent), None, None);
        }
        host.engine_routes().drain().settling_stale_task_turns.lock().unwrap_or_else(PoisonError::into_inner).remove(&agent);
    });
}

/// `#settleStaleTaskTurns(agentId)`.
pub async fn settle_stale_task_turns(host: &Arc<AgentHost>, agent_id: &str) -> Result<(), String> {
    let snapshots = host.conversation().with(host, |runtime| runtime.working_task_snapshots(agent_id))?;
    let turns = host.turns();
    let mut stale = Vec::new();
    for snapshot in snapshots {
        let text = |key: &str| snapshot.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_string);
        let (Some(turn_id), Some(thread_id)) = (text("activeTurnId"), text("threadId")) else { continue };
        if turns.turn_started_at(&turn_id).is_some() || turns.is_completing(&turn_id) {
            continue;
        }
        if !is_empty_list(&port(host, "mailbox.findDeliveriesByTurn", vec![json!(agent_id), json!(turn_id)])?) {
            continue;
        }
        let task_id = crate::threads::tasks::task_for_thread(host, &thread_id).map_err(|error| error.message)?;
        let mut args = vec![json!(agent_id)];
        args.extend(task_id.map(|task| json!(task)));
        if !is_empty_list(&port(host, "mailbox.startingDeliveriesForAgent", args)?) {
            continue;
        }
        stale.push((turn_id, thread_id));
    }
    for (turn_id, thread_id) in stale {
        tracing::warn!(agent_id, turn_id, "A task turn that no provider runs held the agent. It ends as interrupted.");
        turns.settle_orphaned_turn(host, agent_id, Some(&thread_id), &turn_id, "interrupted").await;
    }
    Ok(())
}

/// The error of `hooks.emitError(code, error, agentId)` as the TypeScript code got it: an `Error` (`{"$error": text}`),
/// a thrown value (`String(value)`).
pub(super) fn reported_error(value: &Value) -> ReportedError {
    if let Some(message) = crate::ports::error_text(value) {
        return ReportedError::error(message, None);
    }
    ReportedError::text(match value {
        Value::String(text) => text.clone(),
        Value::Null => "undefined".into(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(items) => items.iter().map(|item| match item {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        }).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    })
}

/// `hooks.emitError(code, error, agentId)` of the drain scheduler and boot recovery.
pub(super) fn emit_error_port(host: &Arc<AgentHost>, request: &PortRequest<'_>) {
    let code = request.arg(0).as_str().unwrap_or_default();
    let agent_id = request.arg(2).as_str();
    host.emit_error(code, &reported_error(request.arg(1)), agent_id, None, None);
}

fn register_hooks(host: &Arc<AgentHost>) {
    let ports = host.ports();
    let scope = "drain";
    let weak = Arc::downgrade(host);
    ports.answer(scope, "hooks.emitError", port_now(&weak, |host, request| {
        emit_error_port(host, request);
        Ok(Value::Null)
    }));
    ports.answer(scope, "hooks.isStopping", port_now(&weak, |host, _| Ok(json!(host.is_stopping()))));
    ports.answer(scope, "hooks.isDeleting", port_now(&weak, |host, request| {
        Ok(json!(request.arg(0).as_str().is_some_and(|agent| host.lifecycle().deleting().contains(agent))))
    }));
    ports.answer(scope, "hooks.redactMcp", port_now(&weak, |host, request| {
        Ok(json!(host.redact_mcp(&super::user_errors::js_string(request.arg(0)))))
    }));
    ports.answer(scope, "hooks.turnEnded", port_now(&weak, |host, request| {
        Ok(json!(request.arg(0).as_str().is_some_and(|turn| host.turns().has_ended(turn))))
    }));
    ports.answer(scope, "hooks.runsAgainAfterEmptyAnswer", port_now(&weak, |host, request| {
        Ok(json!(request.arg(0).as_str().is_some_and(|delivery| host.turns().runs_again_after_empty_answer(delivery))))
    }));
    ports.answer(scope, "hooks.turnRestarting", port_now(&weak, |host, request| {
        host.turns().forget_ended(host, request.arg(0).as_str().unwrap_or_default());
        Ok(Value::Null)
    }));
    ports.answer(scope, "hooks.deliveriesStarting", port_now(&weak, |host, request| {
        let ids: Vec<String> =
            request.arg(0).as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let start = request.arg(1);
        let picked_at = start.get("pickedAt").and_then(Value::as_f64).unwrap_or(0.0) as i64;
        let provider_start_ms = start.get("providerStartMs").and_then(Value::as_f64).map(|ms| ms as i64);
        crate::plan_mode::turn_starts(host, &ids);
        host.turns().deliveries_starting(host, &ids, picked_at, provider_start_ms);
        Ok(Value::Null)
    }));
    ports.answer(scope, "hooks.staleTurnSettlement", port_now(&weak, |host, request| {
        let text = |index: usize| request.arg(index).as_str().unwrap_or_default();
        turn_runs_nowhere(host, text(0), text(2), request.arg(3).as_str()).map(Value::Bool)
    }));
    ports.answer(scope, "hooks.orphanedDeliveryRecovery", port_now(&weak, |host, request| {
        may_recover_orphaned_deliveries(host, request.arg(0).as_str().unwrap_or_default()).map(Value::Bool)
    }));
    ports.answer(scope, "hooks.settleStaleTaskTurns", port_now(&weak, |host, request| {
        settle_stale_task_turns_once(host, request.arg(0).as_str().unwrap_or_default());
        Ok(Value::Null)
    }));
    ports.answer(scope, "crypto.randomUUID", |_| Ok(json!(crate::files::random_uuid())));
}

/// The `turns` ports of `#drain` (RT-WIRE3's assignment): `hooks.scheduleDrain` and `hooks.turnModel`.
fn register_turn_ports(host: &Arc<AgentHost>) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    ports.answer("turns", "hooks.scheduleDrain", port_now(&weak, |host, request| {
        schedule_drain(host, request.arg(0).as_str().unwrap_or_default());
        Ok(Value::Null)
    }));
    ports.answer("turns", "hooks.turnModel", port_now(&weak, |host, request| {
        let text = |index: usize| request.arg(index).as_str().unwrap_or_default();
        model_for_turn(host, text(0), text(1)).map(|model| model.map_or(Value::Null, Value::String)).map_err(|error| error.message)
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The re-entry guard of [`ask`]: a port answer waits for its request, except while a boot request runs: then the
    /// request is sent and not waited for, and one whose result is read fails at once. The answer of a lane does not
    /// wait for the lanes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_drain_request_from_a_port_answer_does_not_wait_for_a_boot_request() {
        let host = super::super::tests::host();
        let hold = || ask_result(&host, "holdSessionSettings", json!({ "agentId": "a1" }));
        let boot = boot_runs(&host);
        assert!(!waits_for_itself(&host), "a running request without a port answer is no re-entry");
        crate::ports::in_answer("turns", async {
            assert!(waits_for_itself(&host));
            let sent = tokio::time::timeout(std::time::Duration::from_secs(5), ask(&host, "scheduleDrain", json!({ "agentId": "a1" })));
            assert_eq!(sent.await.expect("no wait").expect("sent"), Value::Null);
            let error = hold().await.expect_err("fails at once");
            assert_eq!(error.message, "The drain request holdSessionSettings cannot run inside a running boot request.");
        })
        .await;
        drop(boot);
        assert_eq!(host.engine_routes().drain().boot_requests.load(Ordering::SeqCst), 0);
        crate::ports::in_answer("drain", async {
            assert!(!waits_for_itself(&host));
            tell(&host, "scheduleDrain", json!({ "agentId": "a1" }));
            assert!(task_for(&host, Some("a1")).is_none());
        })
        .await;
    }
}
