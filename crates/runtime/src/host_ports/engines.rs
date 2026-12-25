//! The stateful wave-1 objects of the agent brain, run behind `runtime:*` endpoints:
//!
//! | Prefix | Object | Port scope |
//! | --- | --- | --- |
//! | `runtime:turns.*` | [`TurnLifecycle`] (notification side and completion of a turn) | `turns` |
//! | `runtime:boot.*` | [`BootRecovery`] | `boot` |
//! | `runtime:threads.*` | [`ThreadLifecycle`] (the whole `threads.*` contract of RT-C3: start, resume, refresh, release, rotation, handoff) | `threads` |
//! | `runtime:drain.*` | [`DrainScheduler`] (holds, scheduling, delivery starts and their timers) | `drain` |
//! | `runtime:data.*` | [`DataPorts`] (the reads the sidecar's app database answers) | n/a |
//! | `runtime:tools.*` | [`ToolsEngine`] (the CodeBot tool router; no engine lock, see `tools.rs`) | `tools` |
//!
//! An engine request holds a lock while its ported code runs on a blocking thread and calls its ports (host calls
//! answered by TypeScript). The turn engine has its own lock: a port the TypeScript side answers may itself call another
//! engine (a drain started by `hooks.scheduleDrain`), which must not wait for the turn request. Boot recovery and the
//! drain scheduler share one lock (the agent engine). The thread lifecycle has its own lock too: in TypeScript the
//! drain scheduler awaits the thread lifecycle (`threads.ensureThread` while `thread/start` runs), and the app answers
//! a `threads.*` port of a drain request by calling `runtime:threads.*`, which must not wait for that drain request.
//! With `drain.init {nativeThreads: true}` the drain scheduler's `threads.*` ports run on the thread lifecycle in the
//! sidecar (scope `threads` for its own port calls); the drain request takes the thread lock for each such call only,
//! as a TS `yield*` of the drain gives the thread lifecycle back between calls. Lock order: agent, then threads; a
//! threads request never takes the agent lock. A request that cannot get its lock in [`LOCK_WAIT`] fails instead of
//! waiting forever.
//!
//! Redaction values (`runtime:redaction.register*`) are kept in a list; each turn and agent request first takes the
//! values that came after its last request, so a registration never waits for an engine lock.
//!
//! Every reply is `{status, ...}`:
//! - `{"status": "ok", "result": ...}`
//! - `{"status": "unsupported", "reason": "..."}`: the request needs a branch the Rust port does not have. For
//!   `turns.handleNotification` nothing that only announces something was sent (deferred effects, see `remote.rs`), and the
//!   caller runs the event on the TypeScript loop instead.
//! - `{"status": "failed", "message": "..."}`: a port failed (the TS `TurnOperationFailed`).
//!
//! plus `probe` (turns only: the state the TypeScript side reads synchronously, only the parts that changed since the
//! last reply), `quietFailures` (host calls whose failure could not be reported to the ported code) and `actions`
//! (drain only: the scheduler's forks the app runs, see `drain_request`). A due drain timer runs `fireTimer` and
//! sends its reply as the event `runtime:drain.changed {cause: "timer", reply | error}`.
//!
//! Turn probes carry a sequence number (`probeSeq`). The app keeps, per section, the number of the probe it took the
//! section from, and ignores an older section: a reply can reach the app after a newer `runtime:turns.changed` event
//! (the event listener runs at once, the reply's continuation later). Before an operation flushes its deferred effects,
//! the engine sends the new probe as a `runtime:turns.changed` event (`cause: "probe"`), so app code that those effects
//! run (a runtime snapshot, a channel message) reads the state after the operation, as it would from the TypeScript loop.
//!
//! Finish checks. `hooks.checkFinish` is not sent while the loop runs (see `remote::CHECK_FINISH`): the reply lists the
//! checks the loop now waits for (`checks: [{turnId, agentId, input}]`), the app runs each one and reports its end with
//! `runtime:turns.finishCheckDone {turnId, result}`. The engine itself runs the 250 ms abort poll
//! (`pollFinishCheck`) and the 30 s deadline of each waiting check, and reports what they changed as
//! `runtime:turns.changed` events (`cause: "check"`).
//!
//! Request ids (`ctx`). Each turn request names its host calls with the `ctx` of the request. The app's requests bring
//! their own; the requests that the engine starts itself (a due timer, a finish-check poll or deadline) get
//! `timer-<n>` or `check-<watch>-<n>`. The turn lock runs one turn request at a time, so the app sees the calls of one
//! request together, and can keep the live snapshot that it gave the request until the request ends (as the TypeScript
//! loop keeps its snapshot object for one event).
use super::HostLink;
use super::data::DataPorts;
use super::native::NativePorts;
use super::remote::HostTurnPorts;
use super::timers::TurnTimers;
use super::tools::ToolsEngine;
use crate::agent_client::Notification;
use crate::boot_recovery::BootRecovery;
use crate::drain_scheduler::{Action, DrainScheduler, SettingsHold};
use crate::redaction::Redactor;
use crate::service::RuntimeService;
use crate::thread_lifecycle::ctx::{error_of, error_text, is_defect};
use crate::thread_lifecycle::{Config as ThreadConfig, ThreadLifecycle, port_params};
use crate::turn_lifecycle::{
    DeliveryStart, HeldError, PortError, PortResult, RunningTurn, SourceInfo, StreamedMessage, TextPiece, TimerKind,
    TurnError, TurnLifecycle, TurnPorts,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Event with an engine reply nobody asked for (a fired timer, a finish-check poll, the probe before deferred effects):
/// `{cause, reply}` or `{cause, error}`.
pub const TURNS_CHANGED_EVENT: &str = "runtime:turns.changed";
/// Event with the reply of a drain timer that fired (`{cause: "timer", reply}` or `{cause: "timer", error}`). The reply
/// carries the `actions` the app must run, like any drain reply.
pub const DRAIN_CHANGED_EVENT: &str = "runtime:drain.changed";

/// Longest wait for an engine lock.
pub const LOCK_WAIT: Duration = Duration::from_secs(180);

/// `FINISH_CHECK_ABORT_POLL` of the TypeScript loop.
pub const CHECK_POLL: Duration = Duration::from_millis(250);
/// `FINISH_CHECK_DEADLINE_MS` of the TypeScript loop.
pub const CHECK_DEADLINE: Duration = Duration::from_secs(30);

pub const INVALID_PARAMS: i64 = -32602;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INTERNAL: i64 = -32603;

#[derive(Debug, Clone, PartialEq)]
pub struct EngineError {
    pub code: i64,
    pub message: String,
}

impl EngineError {
    fn invalid(message: impl Into<String>) -> Self {
        Self { code: INVALID_PARAMS, message: message.into() }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self { code: INTERNAL, message: message.into() }
    }
}

/// Every engine method (with the `runtime:` prefix).
pub const ENGINE_METHODS: &[&str] = &[
    "runtime:host.reply",
    "runtime:host.detach",
    "runtime:host.status",
    "runtime:turns.init",
    "runtime:turns.handleNotification",
    "runtime:turns.handleStreamingDelta",
    "runtime:turns.deliveriesStarting",
    "runtime:turns.takeTurnTiming",
    "runtime:turns.startedTask",
    "runtime:turns.trackItem",
    "runtime:turns.forgetEnded",
    "runtime:turns.markFailedTurn",
    "runtime:turns.acknowledgeFailedTurn",
    "runtime:turns.interruptTurnsOf",
    "runtime:turns.forgetAgent",
    "runtime:turns.dispose",
    "runtime:turns.dropTurn",
    "runtime:turns.settleOrphanedTurn",
    "runtime:turns.requestNoUpdate",
    "runtime:turns.reportRoutineFailure",
    "runtime:turns.keepChannelTurnAnswers",
    "runtime:turns.finishCheckDone",
    "runtime:turns.pollFinishCheck",
    "runtime:turns.fireTimer",
    "runtime:turns.continuesAfterProviderExit",
    "runtime:turns.taskRunsInProvider",
    "runtime:turns.backgroundWork",
    "runtime:turns.subagentTurns",
    "runtime:turns.backgroundProcesses",
    "runtime:turns.probe",
    "runtime:turns.stats",
    "runtime:boot.recoverPersistedTurns",
    "runtime:boot.orphanDeliveriesOf",
    "runtime:boot.orphanDeliveriesOfAgent",
    "runtime:boot.hasOrphanedOwnChatDelivery",
    "runtime:boot.reconcileUnresolvedDeliveries",
    "runtime:threads.init",
    "runtime:threads.addBackgroundResult",
    "runtime:threads.addRoutineDigest",
    "runtime:threads.applyPendingRuntimeRefresh",
    "runtime:threads.approvalPolicy",
    "runtime:threads.buildProviderHandoff",
    "runtime:threads.capturedWorkSteps",
    "runtime:threads.closeRoutineThread",
    "runtime:threads.consumePendingHandoff",
    "runtime:threads.deletePendingHandoff",
    "runtime:threads.deleteProviderSessionFiles",
    "runtime:threads.dispose",
    "runtime:threads.dropRefusedProviderSession",
    "runtime:threads.endThreadContext",
    "runtime:threads.ensureThread",
    "runtime:threads.holdRuntimeRefresh",
    "runtime:threads.leaveThreadContext",
    "runtime:threads.loadSessionForCompaction",
    "runtime:threads.logRecovery",
    "runtime:threads.mainContextBusy",
    "runtime:threads.mainRunsBackgroundWork",
    "runtime:threads.providerContextBusy",
    "runtime:threads.readWorkSteps",
    "runtime:threads.reconcileProviderSessionFiles",
    "runtime:threads.refreshAgentRuntime",
    "runtime:threads.refreshAllAgentRuntimes",
    "runtime:threads.releaseAgentSessions",
    "runtime:threads.releaseDeletedSession",
    "runtime:threads.releaseIdleSession",
    "runtime:threads.releaseRuntimeRefresh",
    "runtime:threads.requestWithArchivedThreadRecovery",
    "runtime:threads.resumeThread",
    "runtime:threads.retireProviderSession",
    "runtime:threads.rotateProviderSession",
    "runtime:threads.rotatesSession",
    "runtime:threads.runtimeRefreshPending",
    "runtime:threads.saveWorkSteps",
    "runtime:threads.setPendingHandoff",
    "runtime:threads.setPendingRewind",
    "runtime:threads.startProviderThread",
    "runtime:threads.startRoutineThread",
    "runtime:threads.threadParams",
    "runtime:threads.stats",
    "runtime:drain.init",
    "runtime:drain.mayDrain",
    "runtime:drain.ownChatHold",
    "runtime:drain.taskHold",
    "runtime:drain.channelTurnLimit",
    "runtime:drain.channelTurnFull",
    "runtime:drain.messagingTurnActive",
    "runtime:drain.awaitsEndpointReload",
    "runtime:drain.scheduleDrain",
    "runtime:drain.scheduleDrains",
    "runtime:drain.retrySlotWaiters",
    "runtime:drain.holdSessionSettings",
    "runtime:drain.holdsSessionSettings",
    "runtime:drain.releaseSessionSettings",
    "runtime:drain.forgetAgent",
    "runtime:drain.drainAgent",
    "runtime:drain.runScheduled",
    "runtime:drain.finishSettlingTurn",
    "runtime:drain.finishRecovery",
    "runtime:drain.markRequeuedAtLimit",
    "runtime:drain.drainCalls",
    "runtime:drain.startDelivery",
    "runtime:drain.endPlanContinuation",
    "runtime:drain.fireTimer",
    "runtime:drain.settleUnconfirmedStart",
    "runtime:drain.providerResumed",
    "runtime:drain.modelForTurn",
    "runtime:drain.hasStartingDeliveries",
    "runtime:drain.stats",
    "runtime:data.init",
    "runtime:data.status",
    "runtime:tools.list",
    "runtime:tools.call",
    "runtime:tools.cancel",
    "runtime:tools.stats",
];

#[derive(Default)]
struct TurnStats {
    requests: u64,
    host_calls: u64,
    handed_over: HashMap<String, u64>,
    failed: u64,
    /// Finish checks the app was asked to run, and checks that ended at their first abort poll (never sent).
    checks_started: u64,
    checks_skipped: u64,
}

struct TurnEngine {
    lifecycle: Option<TurnLifecycle>,
    /// The probe sections last sent (a reply carries only changed ones).
    sent: Map<String, Value>,
    /// Number of the last probe made (see the module docs).
    probe_seq: u64,
    stats: TurnStats,
    /// How many entries of the redaction list the lifecycle has (see the module docs).
    redaction_applied: usize,
}

/// The `runtime:redaction.register*` calls in order: `(method, params)`.
type RedactionLog = Arc<std::sync::Mutex<Vec<(String, Value)>>>;

/// Gives `redactor` the registrations after the first `applied` ones, and the process registry's.
fn apply_redaction(log: &RedactionLog, applied: &mut usize, redactor: &mut Redactor) {
    let log = log.lock().unwrap_or_else(|e| e.into_inner());
    for (method, params) in log.iter().skip(*applied) {
        let _ = crate::redaction::call(redactor, method, params);
    }
    *applied = log.len();
    // And what the app registered in the process (the Tauri app registers there, not through `runtime:redaction`).
    crate::redaction::absorb_process_registry(redactor);
}

/// The abort-poll and deadline tasks of the finish checks that wait, by turn (with the number of the watch, so that a
/// watch that ends removes only itself).
#[derive(Default)]
struct CheckWatches {
    watches: std::sync::Mutex<HashMap<String, (u64, tokio::task::AbortHandle)>>,
    next: std::sync::atomic::AtomicU64,
}

impl CheckWatches {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u64, tokio::task::AbortHandle)>> {
        self.watches.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next_id(&self) -> u64 {
        self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    fn ended(&self, turn_id: &str, id: u64) {
        let mut watches = self.lock();
        if watches.get(turn_id).is_some_and(|(own, _)| *own == id) {
            watches.remove(turn_id);
        }
    }

    fn clear_all(&self) {
        for (_, (_, task)) in self.lock().drain() {
            task.abort();
        }
    }
}

type BoxFuture<T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'static>>;

#[derive(Default)]
struct DrainEngine {
    scheduler: DrainScheduler,
    holds: HashMap<u64, SettingsHold>,
    next_hold: u64,
    requests: u64,
    timers_fired: u64,
    /// `init {nativeThreads: true}`: the scheduler's `threads.*` ports run on the thread lifecycle of the agent engine.
    native_threads: bool,
    /// `threads.*` ports of the scheduler that the thread lifecycle answered.
    native_thread_calls: u64,
}

#[derive(Default)]
struct ThreadStats {
    requests: u64,
    failed: u64,
    defects: u64,
    host_calls: u64,
}

/// Boot recovery and the drain scheduler: one lock (see the module docs).
#[derive(Default)]
struct AgentEngine {
    boot: BootRecovery,
    drain: DrainEngine,
}

/// The thread lifecycle: its own lock (see the module docs).
#[derive(Default)]
struct ThreadsEngine {
    threads: ThreadLifecycle,
    /// The redactor of the thread lifecycle (instruction texts, handoffs).
    redactor: Redactor,
    redaction_applied: usize,
    stats: ThreadStats,
}

/// The parts a drain request needs; shared by the request handlers and the drain timer pump.
#[derive(Clone)]
struct DrainParts {
    engine: Arc<Mutex<AgentEngine>>,
    /// The thread lifecycle, for the native `threads.*` ports (locked per call).
    threads: Arc<Mutex<ThreadsEngine>>,
    redaction: RedactionLog,
    link: Arc<HostLink>,
    service: Arc<RuntimeService>,
    data: Arc<DataPorts>,
    /// `timers.set` / `timers.clear` of the scheduler (busy-session retries, unconfirmed starts, routine start retries).
    timers: Arc<TurnTimers>,
    /// The plan ports are answered by the service (default; `init` with `nativePlan: false` sends them to the app).
    native_plan: Arc<std::sync::atomic::AtomicBool>,
    /// A copy of the scheduler at the end of the last drain request (also a failed one): the state that
    /// [`Engines::drain_read`] reads while a request holds the agent lock.
    last: Arc<std::sync::Mutex<DrainScheduler>>,
}

/// The parts a turn request needs; shared by the request handlers and the timer pump.
#[derive(Clone)]
struct TurnParts {
    engine: Arc<Mutex<TurnEngine>>,
    /// Every `runtime:redaction.register*` call (see the module docs).
    redaction: RedactionLog,
    link: Arc<HostLink>,
    service: Arc<RuntimeService>,
    timers: Arc<TurnTimers>,
    /// The plan ports are answered by the service (default; see `NativePorts::with_plan`).
    native_plan: Arc<std::sync::atomic::AtomicBool>,
    checks: Arc<CheckWatches>,
    /// The abort poll and the deadline of finish checks, in ms (`init`: `checkPollMs`, `checkDeadlineMs`). A poll of 0
    /// leaves both to the app (`runtime:turns.pollFinishCheck`, `runtime:turns.finishCheckDone` with no result).
    check_poll_ms: Arc<std::sync::atomic::AtomicU64>,
    check_deadline_ms: Arc<std::sync::atomic::AtomicU64>,
    data: Arc<DataPorts>,
}

/// The engines of one sidecar. Create inside a tokio runtime (the timer pump starts with it and ends when the
/// engines are dropped).
pub struct Engines {
    link: Arc<HostLink>,
    service: Arc<RuntimeService>,
    data: Arc<DataPorts>,
    turn: TurnParts,
    /// Boot recovery and the drain scheduler (one lock; the drain timer pump shares it).
    agent: Arc<Mutex<AgentEngine>>,
    /// A copy of boot recovery at the end of the last boot request (also a failed one): what [`Engines::boot_read`]
    /// reads while a request holds the agent lock. Only boot requests change it, so the copy is exact while a drain
    /// request holds the lock.
    last_boot: Arc<std::sync::Mutex<BootRecovery>>,
    /// The thread lifecycle (its own lock).
    threads: Arc<Mutex<ThreadsEngine>>,
    drain: DrainParts,
    tools: Arc<ToolsEngine>,
    pump: tokio::task::JoinHandle<()>,
    drain_pump: tokio::task::JoinHandle<()>,
}

impl Drop for Engines {
    fn drop(&mut self) {
        self.pump.abort();
        self.drain_pump.abort();
        self.turn.timers.clear_all();
        self.turn.checks.clear_all();
        self.drain.timers.clear_all();
    }
}

impl Engines {
    /// No app database: every data port goes to the host.
    pub fn new(service: Arc<RuntimeService>, link: Arc<HostLink>) -> Self {
        Self::with_data(service, link, Arc::new(DataPorts::none()))
    }

    /// The engines with the data ports of the app database (see [`DataPorts`]).
    pub fn with_data(service: Arc<RuntimeService>, link: Arc<HostLink>, data: Arc<DataPorts>) -> Self {
        let redaction: RedactionLog = Arc::default();
        let (timers, mut due) = TurnTimers::new();
        let turn = TurnParts {
            engine: Arc::new(Mutex::new(TurnEngine {
                lifecycle: None,
                sent: Map::new(),
                probe_seq: 0,
                stats: TurnStats::default(),
                redaction_applied: 0,
            })),
            redaction: Arc::clone(&redaction),
            link: Arc::clone(&link),
            service: Arc::clone(&service),
            timers,
            native_plan: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            checks: Arc::default(),
            check_poll_ms: Arc::new(std::sync::atomic::AtomicU64::new(CHECK_POLL.as_millis() as u64)),
            check_deadline_ms: Arc::new(std::sync::atomic::AtomicU64::new(CHECK_DEADLINE.as_millis() as u64)),
            data: Arc::clone(&data),
        };
        // Due timers run `fire_timer` under the turn lock; the outcome (and the probe) goes to the host as an event,
        // because nobody on the TypeScript side asked for it.
        let pump_parts = turn.clone();
        let pump = tokio::spawn(async move {
            let mut fired: u64 = 0;
            while let Some(handle) = due.recv().await {
                let now = now_ms();
                fired += 1;
                let params = json!({ "ctx": format!("timer-{fired}"), "handle": handle, "now": now });
                match turn_request(pump_parts.clone(), "fireTimer".to_string(), params).await {
                    Ok(reply) => {
                        pump_parts.link.notify(TURNS_CHANGED_EVENT, json!({ "cause": "timer", "reply": reply })).await;
                    }
                    Err(error) => {
                        pump_parts
                            .link
                            .notify(TURNS_CHANGED_EVENT, json!({ "cause": "timer", "error": error.message }))
                            .await;
                    }
                }
            }
        });
        // A due drain timer runs `fire_timer` (and the lanes it schedules) under the agent lock; the reply goes to the app
        // as an event, with its actions.
        let (drain_timers, mut drain_due) = TurnTimers::new();
        let agent = Arc::new(Mutex::new(AgentEngine::default()));
        let threads = Arc::new(Mutex::new(ThreadsEngine::default()));
        let drain = DrainParts {
            engine: Arc::clone(&agent),
            threads: Arc::clone(&threads),
            redaction,
            link: Arc::clone(&link),
            service: Arc::clone(&service),
            data: Arc::clone(&data),
            timers: drain_timers,
            native_plan: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            last: Arc::default(),
        };
        let pump_drain = drain.clone();
        let drain_pump = tokio::spawn(async move {
            while let Some(handle) = drain_due.recv().await {
                let params = json!({ "handle": handle, "now": now_ms() });
                let payload = match drain_request(pump_drain.clone(), "fireTimer".to_string(), params).await {
                    Ok(reply) => json!({ "cause": "timer", "reply": reply }),
                    Err(error) => json!({ "cause": "timer", "error": error.message }),
                };
                pump_drain.link.notify(DRAIN_CHANGED_EVENT, payload).await;
            }
        });
        Self {
            tools: Arc::new(ToolsEngine::new(Arc::clone(&link))),
            link,
            service,
            data,
            turn,
            agent,
            last_boot: Arc::default(),
            threads,
            drain,
            pump,
            drain_pump,
        }
    }

    pub fn service(&self) -> &Arc<RuntimeService> {
        &self.service
    }

    pub fn link(&self) -> &Arc<HostLink> {
        &self.link
    }

    /// Keep redaction values that the TypeScript side registered on the service redactor (`runtime:redaction.register*`)
    /// for the engine redactors, so engine texts are redacted the same way. Each engine takes them at its next request
    /// (see the module docs), so this never waits for an engine lock.
    pub fn register_redaction(&self, name: &str, params: &Value) {
        self.turn.redaction.lock().unwrap_or_else(|e| e.into_inner()).push((name.to_string(), params.clone()));
    }

    /// A synchronous read of the drain scheduler (`ownChatHold`, `taskHold`, `modelForTurn`, ... of the TypeScript
    /// `DrainScheduler`, which its callers read at once), with the caller's ports, on the caller's thread, at `now` (ms;
    /// `None`: the clock). It never waits: when no drain request holds the agent lock, `read` runs on the live
    /// scheduler; while one does (its port calls may be the callers), `read` runs on a copy of the state at the end of
    /// the last request, and what it changes is dropped. Known difference: TypeScript reads the live state also while
    /// a drain waits for a port.
    pub fn drain_read<R>(
        &self,
        now: Option<i64>,
        ports: &mut dyn TurnPorts,
        read: impl FnOnce(&mut DrainScheduler, &mut dyn TurnPorts) -> R,
    ) -> R {
        let now = now.unwrap_or_else(now_ms);
        if let Ok(mut agent) = self.agent.try_lock() {
            let scheduler = &mut agent.drain.scheduler;
            scheduler.set_now(now);
            return read(scheduler, ports);
        }
        let mut copy = self.drain.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
        copy.set_now(now);
        read(&mut copy, ports)
    }

    /// A synchronous read of boot recovery (`hasOrphanedOwnChatDelivery` of the TypeScript `BootRecovery`, which a
    /// drain port reads at once), with the caller's ports, on the caller's thread. It never waits: when no request
    /// holds the agent lock, `read` runs on the live state; while one does, on a copy of the state at the end of the
    /// last boot request (exact while a drain request holds the lock; while a boot request holds it, the state before
    /// that request).
    pub fn boot_read<R>(&self, ports: &mut dyn TurnPorts, read: impl FnOnce(&BootRecovery, &mut dyn TurnPorts) -> R) -> R {
        if let Ok(agent) = self.agent.try_lock() {
            return read(&agent.boot, ports);
        }
        let copy = self.last_boot.lock().unwrap_or_else(|e| e.into_inner()).clone();
        read(&copy, ports)
    }

    /// One engine request. `method` has the `runtime:` prefix.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, EngineError> {
        let local = method.strip_prefix("runtime:").unwrap_or(method);
        let Some((group, name)) = local.split_once('.') else {
            return Err(EngineError { code: METHOD_NOT_FOUND, message: format!("No such method: {method}") });
        };
        if !ENGINE_METHODS.contains(&format!("runtime:{local}").as_str()) {
            return Err(EngineError { code: METHOD_NOT_FOUND, message: format!("No such method: runtime:{local}") });
        }
        match group {
            "host" => self.host_call(name, &params),
            "turns" => turn_request(self.turn.clone(), name.to_string(), params).await,
            "boot" => self.boot_call(name.to_string(), params).await,
            "threads" => self.threads_call(name.to_string(), params).await,
            "drain" => drain_request(self.drain.clone(), name.to_string(), params).await,
            "data" => self.data_call(name, params).await,
            "tools" => self.tools.request(name, params).await,
            _ => Err(EngineError { code: METHOD_NOT_FOUND, message: format!("No such method: {method}") }),
        }
    }

    /// `runtime:data.init {userData?, appVersion?, enabled?}` and `runtime:data.status` (see [`DataPorts`]). `init` may open
    /// the database file, so it runs on a blocking thread.
    async fn data_call(&self, name: &str, p: Value) -> Result<Value, EngineError> {
        let data = Arc::clone(&self.data);
        match name {
            "init" => blocking(move || data.init(&p)).await,
            "status" => Ok(data.status()),
            _ => Err(EngineError { code: METHOD_NOT_FOUND, message: format!("No such method: runtime:data.{name}") }),
        }
    }

    fn host_call(&self, name: &str, p: &Value) -> Result<Value, EngineError> {
        match name {
            "reply" => self
                .link
                .reply_from_params(p)
                .map(|delivered| json!({ "delivered": delivered }))
                .map_err(EngineError::invalid),
            "detach" => {
                self.link.detach();
                Ok(Value::Null)
            }
            "status" => Ok(json!({ "attached": self.link.attached(), "pending": self.link.pending() })),
            _ => Err(EngineError { code: METHOD_NOT_FOUND, message: format!("No such method: runtime:host.{name}") }),
        }
    }

    fn ports(&self, scope: &'static str, ctx: Option<String>) -> PortsParts {
        PortsParts {
            link: Arc::clone(&self.link),
            handle: tokio::runtime::Handle::current(),
            scope,
            ctx,
            service: Arc::clone(&self.service),
            data: Arc::clone(&self.data),
        }
    }

    async fn boot_call(&self, name: String, p: Value) -> Result<Value, EngineError> {
        let mut agent = locked(&self.agent, "agent").await?;
        let parts = self.ports("boot", ctx_of(&p));
        let last = Arc::clone(&self.last_boot);
        blocking(move || {
            let boot = &mut agent.boot;
            let result = Self::boot_operation(boot, parts, name, p);
            // Also after a failure: the state may have changed before it.
            *last.lock().unwrap_or_else(|e| e.into_inner()) = boot.clone();
            result
        })
        .await?
    }

    /// The body of [`Engines::boot_call`], under the agent lock.
    fn boot_operation(boot: &mut BootRecovery, parts: PortsParts, name: String, p: Value) -> Result<Value, EngineError> {
        let mut ports = parts.make();
        let outcome: Outcome = match name.as_str() {
            "recoverPersistedTurns" => {
                boot.recover_persisted_turns(&mut ports, i(&p, "now")?).map(|()| Value::Null).into()
            }
            "orphanDeliveriesOf" => {
                // The TS `runsOnOwnProcess(agentId)` predicate, answered up front for every agent it is true for.
                let own = strings(&p, "ownProcessAgents");
                boot.orphan_deliveries_of(&mut ports, s(&p, "provider")?, &|agent: &str| {
                    own.iter().any(|a| a == agent)
                })
                .map(|()| Value::Null)
                .into()
            }
            "orphanDeliveriesOfAgent" => {
                boot.orphan_deliveries_of_agent(&mut ports, s(&p, "agentId")?).map(|()| Value::Null).into()
            }
            "hasOrphanedOwnChatDelivery" => {
                boot.has_orphaned_own_chat_delivery(&mut ports, s(&p, "agentId")?).map(Value::Bool).into()
            }
            "reconcileUnresolvedDeliveries" => {
                boot.set_working_folders(string_map(&p, "workingFolders"));
                boot.reconcile_unresolved_deliveries(&mut ports, opt_s(&p, "ownChatAgent"), i(&p, "now")?)
                    .map(|()| Value::Null)
                    .into()
            }
            other => {
                return Err(EngineError {
                    code: METHOD_NOT_FOUND,
                    message: format!("No such method: runtime:boot.{other}"),
                });
            }
        };
        Ok(Value::Object(reply_of(outcome, std::mem::take(&mut ports.quiet_failures))))
    }

    /// `runtime:threads.<method>`: the `threads.*` contract of RT-C3 ([`ThreadLifecycle::call`] with the TS parameter
    /// names), plus `init` (the construction values, [`ThreadConfig`]; a new lifecycle, the redactor stays) and `stats`.
    /// A failed call answers `{status: "failed", message, error, defect}`: `error` is the error JSON (`{kind, message,
    /// ...}`, the `cause` of the TS `ThreadOperationFailed`), and `defect` is true for an error that the TS code throws
    /// (an Effect defect) instead of failing with it.
    async fn threads_call(&self, name: String, p: Value) -> Result<Value, EngineError> {
        let mut engine = locked(&self.threads, "threads").await?;
        let parts = self.ports("threads", ctx_of(&p));
        let redaction = Arc::clone(&self.turn.redaction);
        blocking(move || {
            let ThreadsEngine { threads, redactor, redaction_applied, stats: thread_stats } = &mut *engine;
            apply_redaction(&redaction, redaction_applied, redactor);
            let mut ports = parts.make();
            let outcome = match name.as_str() {
                "init" => {
                    *threads = ThreadLifecycle::with_config(ThreadConfig::from_json(&p));
                    Outcome::Ok(Value::Null)
                }
                "stats" => Outcome::Ok(json!({
                    "requests": thread_stats.requests,
                    "failed": thread_stats.failed,
                    "defects": thread_stats.defects,
                    "hostCalls": thread_stats.host_calls,
                })),
                method => {
                    thread_stats.requests += 1;
                    let outcome = thread_outcome(threads.call(&mut ports, redactor, method, &p));
                    if let Outcome::Error { defect, .. } = &outcome {
                        thread_stats.failed += 1;
                        thread_stats.defects += u64::from(*defect);
                    }
                    outcome
                }
            };
            thread_stats.host_calls += ports.host_calls;
            Ok(Value::Object(reply_of(outcome, std::mem::take(&mut ports.quiet_failures))))
        })
        .await?
    }
}

/// The outcome of a `threads.*` call (see `threads_call`).
fn thread_outcome(result: Result<Value, TurnError>) -> Outcome {
    match result {
        Ok(value) => Outcome::Ok(value),
        Err(error) => Outcome::Error { error: error_of(&error), defect: is_defect(&error) },
    }
}

/// The ports of a drain request. With `nativeThreads`, a `threads.<method>` call of the scheduler runs on the thread
/// lifecycle of the agent engine: its positional arguments get their names ([`port_params`]), its own port calls go to
/// the app with scope `threads`, and its error crosses as the error JSON text, as the app would send it.
struct DrainPorts<'a> {
    host: &'a mut HostTurnPorts,
    threads: Option<NativeThreads<'a>>,
}

struct NativeThreads<'a> {
    /// Locked for each call only (see the module docs).
    engine: &'a Arc<Mutex<ThreadsEngine>>,
    redaction: &'a RedactionLog,
    handle: &'a tokio::runtime::Handle,
    ports: &'a mut HostTurnPorts,
    calls: &'a mut u64,
}

impl TurnPorts for DrainPorts<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        if let Some(native) = self.threads.as_mut()
            && let Some(method) = name.strip_prefix("threads.")
            && let Some(params) = port_params(method, args)
        {
            *native.calls += 1;
            let mut engine = native.handle.block_on(locked(native.engine, "threads")).map_err(|e| PortError(e.message))?;
            let ThreadsEngine { threads, redactor, redaction_applied, .. } = &mut *engine;
            apply_redaction(native.redaction, redaction_applied, redactor);
            return threads
                .call(&mut *native.ports, redactor, method, &params)
                .map_err(|error| PortError(error_text(&error)));
        }
        self.host.call(name, args)
    }

    fn put_snapshot(&mut self, agent_id: &str, thread_id: &str, snapshot: &Value) {
        self.host.put_snapshot(agent_id, thread_id, snapshot);
    }

    fn current_snapshot(&mut self, agent_id: &str, thread_id: &str) -> Option<Value> {
        self.host.current_snapshot(agent_id, thread_id)
    }

    fn append_text(&mut self, agent_id: &str, thread_id: &str, piece: &TextPiece<'_>) -> Option<StreamedMessage> {
        self.host.append_text(agent_id, thread_id, piece)
    }
}

/// One drain request: the operation at the app's clock (`now`, else the sidecar's), then the lanes it scheduled (the
/// microtasks of the TS scheduler, `run_scheduled`). The reply carries the forks the app runs and reports back (`actions`:
/// `settleStaleTurn` then `finishSettlingTurn`, `recoverOrphans` then `finishRecovery`).
///
/// `init {nativePlan?}` starts a new scheduler (lanes, holds and armed timers go; the counters stay). With
/// `nativePlan: false` the plan ports of all later requests and timers go to the app (recordings whose plan chains a
/// fake answered).
async fn drain_request(parts: DrainParts, name: String, p: Value) -> Result<Value, EngineError> {
    let mut agent = locked(&parts.engine, "agent").await?;
    let rt = tokio::runtime::Handle::current();
    blocking(move || {
        let AgentEngine { drain: engine, .. } = &mut *agent;
        let last = Arc::clone(&parts.last);
        let result = drain_operation(engine, parts, rt, name, p);
        // Also after a failure: the scheduler may have changed before it.
        *last.lock().unwrap_or_else(|e| e.into_inner()) = engine.scheduler.clone();
        result
    })
    .await?
}

/// The body of [`drain_request`], under the agent lock.
fn drain_operation(
    engine: &mut DrainEngine,
    parts: DrainParts,
    rt: tokio::runtime::Handle,
    name: String,
    p: Value,
) -> Result<Value, EngineError> {
    use std::sync::atomic::Ordering::Relaxed;
    engine.requests += 1;
    if name == "init" {
        parts.native_plan.store(p.get("nativePlan") != Some(&json!(false)), Relaxed);
        engine.native_threads = p.get("nativeThreads") == Some(&json!(true));
    }
    let native = NativePorts::new(Arc::clone(&parts.service))
        .with_plan(parts.native_plan.load(Relaxed))
        .with_data(Arc::clone(&parts.data));
    let mut host = HostTurnPorts::new(Arc::clone(&parts.link), rt.clone(), "drain", ctx_of(&p), native)
        .with_timers(Arc::clone(&parts.timers));
    let mut thread_host = engine.native_threads.then(|| {
        let native = NativePorts::new(Arc::clone(&parts.service)).with_data(Arc::clone(&parts.data));
        HostTurnPorts::new(Arc::clone(&parts.link), rt.clone(), "threads", ctx_of(&p), native)
    });
    let mut native_thread_calls = 0;
    let mut ports = DrainPorts {
        host: &mut host,
        threads: thread_host.as_mut().map(|ports| NativeThreads {
            engine: &parts.threads,
            redaction: &parts.redaction,
            handle: &rt,
            ports,
            calls: &mut native_thread_calls,
        }),
    };
    engine.scheduler.set_now(i(&p, "now").unwrap_or_else(|_| now_ms()));
    let d = &mut engine.scheduler;
    let hold = |h: Option<&'static str>| h.map_or(Value::Null, |h| json!(h));
    let outcome: Outcome = match name.as_str() {
        "init" => {
            parts.timers.clear_all();
            engine.scheduler = DrainScheduler::new();
            engine.holds.clear();
            Outcome::Ok(json!({
                "nativePlan": parts.native_plan.load(Relaxed),
                "nativeThreads": engine.native_threads,
            }))
        }
        "mayDrain" => d.may_drain(&mut ports, s(&p, "agentId")?).map(Value::Bool).into(),
        "ownChatHold" => d.own_chat_hold(&mut ports, s(&p, "agentId")?).map(hold).into(),
        "taskHold" => d.task_hold(&mut ports, s(&p, "agentId")?, s(&p, "taskId")?).map(hold).into(),
        "channelTurnLimit" => d.channel_turn_limit(&mut ports, s(&p, "agentId")?).map(|n| json!(n)).into(),
        "channelTurnFull" => {
            d.channel_turn_full(&mut ports, s(&p, "agentId")?, s(&p, "channelId")?).map(Value::Bool).into()
        }
        "messagingTurnActive" => d.messaging_turn_active(&mut ports, s(&p, "agentId")?).map(Value::Bool).into(),
        "awaitsEndpointReload" => d.awaits_endpoint_reload(&mut ports, s(&p, "agentId")?).map(Value::Bool).into(),
        "scheduleDrain" => d
            .schedule_drain(&mut ports, s(&p, "agentId")?, p.get("followUsageLimit") == Some(&json!(true)))
            .map(|()| Value::Null)
            .into(),
        "scheduleDrains" => {
            let ids = strings(&p, "agentIds");
            d.schedule_drains(&mut ports, &ids.iter().map(String::as_str).collect::<Vec<_>>())
                .map(|()| Value::Null)
                .into()
        }
        "retrySlotWaiters" => d.retry_slot_waiters(&mut ports).map(|()| Value::Null).into(),
        "holdSessionSettings" => {
            let h = d.hold_session_settings(s(&p, "agentId")?);
            engine.next_hold += 1;
            engine.holds.insert(engine.next_hold, h);
            Outcome::Ok(json!(engine.next_hold))
        }
        "holdsSessionSettings" => Outcome::Ok(Value::Bool(d.holds_session_settings(s(&p, "agentId")?))),
        "releaseSessionSettings" => {
            let id = p
                .get("hold")
                .and_then(Value::as_u64)
                .ok_or_else(|| EngineError::invalid("Missing number parameter hold."))?;
            match engine.holds.remove(&id) {
                Some(h) => engine.scheduler.release_session_settings(&mut ports, &h).map(|()| Value::Null).into(),
                None => Outcome::Ok(Value::Null),
            }
        }
        "forgetAgent" => d.forget_agent(&mut ports, s(&p, "agentId")?).map(|()| Value::Null).into(),
        "drainAgent" => d.drain_agent(&mut ports, s(&p, "agentId")?).map(|()| Value::Null).into(),
        "runScheduled" => Outcome::Ok(Value::Null),
        "finishSettlingTurn" => {
            d.finish_settling_turn(s(&p, "turnId")?);
            Outcome::Ok(Value::Null)
        }
        "finishRecovery" => {
            d.finish_recovery(s(&p, "agentId")?);
            Outcome::Ok(Value::Null)
        }
        "markRequeuedAtLimit" => {
            d.mark_requeued_at_limit(s(&p, "agentId")?);
            Outcome::Ok(Value::Null)
        }
        "drainCalls" => Outcome::Ok(json!(d.drain_calls(s(&p, "agentId")?))),
        "startDelivery" => {
            let context = p.get("context").cloned().ok_or_else(|| EngineError::invalid("Missing context."))?;
            d.start_delivery(&mut ports, context, opt_s(&p, "planNote").map(str::to_string)).map(|()| Value::Null).into()
        }
        "endPlanContinuation" => {
            d.end_plan_continuation(&mut ports, s(&p, "agentId")?, opt_s(&p, "taskId")).map(|()| Value::Null).into()
        }
        "fireTimer" => {
            let timer = p.get("handle").cloned().ok_or_else(|| EngineError::invalid("Missing handle."))?;
            // Fired by the app (tests, a clock jump): the armed sleep must not fire it a second time.
            let _ = parts.timers.port(&rt, "clear", std::slice::from_ref(&timer));
            engine.timers_fired += 1;
            engine.scheduler.fire_timer(&mut ports, &timer).map(|()| Value::Null).into()
        }
        "settleUnconfirmedStart" => {
            d.settle_unconfirmed_start(&mut ports, s(&p, "deliveryId")?).map(|()| Value::Null).into()
        }
        "providerResumed" => d.provider_resumed(&mut ports, s(&p, "provider")?).map(|()| Value::Null).into(),
        "modelForTurn" => Outcome::Ok(
            d.model_for_turn(s(&p, "agentId")?, s(&p, "turnId")?).map_or(Value::Null, Value::String),
        ),
        "hasStartingDeliveries" => Outcome::Ok(Value::Bool(d.has_starting_deliveries(s(&p, "provider")?))),
        "stats" => Outcome::Ok(json!({
            "requests": engine.requests,
            "timersFired": engine.timers_fired,
            "timers": parts.timers.len(),
            "holds": engine.holds.len(),
            "nativeThreads": engine.native_threads,
            "nativeThreadCalls": engine.native_thread_calls,
        })),
        other => {
            return Err(EngineError {
                code: METHOD_NOT_FOUND,
                message: format!("No such method: runtime:drain.{other}"),
            });
        }
    };
    // The lanes that the operation scheduled run now, as the microtasks of the TS scheduler would.
    let outcome = match outcome {
        Outcome::Ok(result) => match engine.scheduler.run_scheduled(&mut ports) {
            Ok(()) => Outcome::Ok(result),
            Err(error) => Outcome::from(Err::<Value, _>(error)),
        },
        other => other,
    };
    let actions: Vec<Value> = engine
        .scheduler
        .take_actions()
        .into_iter()
        .map(|a| match a {
            Action::SettleStaleTurn { agent_id, thread_id, turn_id, channel_lane } => {
                json!({ "kind": "settleStaleTurn", "agentId": agent_id, "threadId": thread_id, "turnId": turn_id, "channelLane": channel_lane })
            }
            Action::RecoverOrphans { agent_id } => json!({ "kind": "recoverOrphans", "agentId": agent_id }),
        })
        .collect();
    engine.native_thread_calls += native_thread_calls;
    let mut quiet = std::mem::take(&mut host.quiet_failures);
    if let Some(thread_host) = thread_host.as_mut() {
        quiet.append(&mut thread_host.quiet_failures);
    }
    let mut reply = reply_of(outcome, quiet);
    reply.insert("actions".into(), Value::Array(actions));
    Ok(Value::Object(reply))
}

/// What one ported operation ended with.
enum Outcome {
    Ok(Value),
    Unsupported(&'static str),
    Failed(String),
    /// A failure with its error JSON (the thread lifecycle, see `threads_call`).
    Error { error: Value, defect: bool },
}

impl From<Result<Value, TurnError>> for Outcome {
    fn from(r: Result<Value, TurnError>) -> Self {
        match r {
            Ok(v) => Outcome::Ok(v),
            Err(TurnError::Unsupported(why)) => Outcome::Unsupported(why),
            Err(TurnError::Port(message)) => Outcome::Failed(message),
        }
    }
}

fn reply_of(outcome: Outcome, quiet: Vec<String>) -> Map<String, Value> {
    let mut reply = Map::new();
    match outcome {
        Outcome::Ok(result) => {
            reply.insert("status".into(), json!("ok"));
            reply.insert("result".into(), result);
        }
        Outcome::Unsupported(why) => {
            reply.insert("status".into(), json!("unsupported"));
            reply.insert("reason".into(), json!(why));
        }
        Outcome::Failed(message) => {
            reply.insert("status".into(), json!("failed"));
            reply.insert("message".into(), json!(message));
        }
        Outcome::Error { error, defect } => {
            reply.insert("status".into(), json!("failed"));
            reply.insert("message".into(), error.get("message").cloned().unwrap_or_else(|| json!("")));
            reply.insert("error".into(), error);
            reply.insert("defect".into(), json!(defect));
        }
    }
    if !quiet.is_empty() {
        reply.insert("quietFailures".into(), json!(quiet));
    }
    reply
}

fn s<'a>(p: &'a Value, key: &str) -> Result<&'a str, EngineError> {
    p.get(key).and_then(Value::as_str).ok_or_else(|| EngineError::invalid(format!("Missing string parameter {key}.")))
}

fn opt_s<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    p.get(key).and_then(Value::as_str)
}

fn i(p: &Value, key: &str) -> Result<i64, EngineError> {
    p.get(key)
        .and_then(Value::as_f64)
        .map(|f| f as i64)
        .ok_or_else(|| EngineError::invalid(format!("Missing number parameter {key}.")))
}

fn strings(p: &Value, key: &str) -> Vec<String> {
    p.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn string_map(p: &Value, key: &str) -> HashMap<String, String> {
    let entries = p.get(key).and_then(Value::as_object).into_iter().flatten();
    entries.filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_string()))).collect()
}

fn ctx_of(p: &Value) -> Option<String> {
    opt_s(p, "ctx").map(str::to_string)
}

fn notification_of(p: &Value) -> Result<Notification, EngineError> {
    let n = p.get("notification").ok_or_else(|| EngineError::invalid("Missing notification."))?;
    Ok(Notification { method: s(n, "method")?.to_string(), params: n.get("params").cloned().unwrap_or(Value::Null) })
}

/// `source`: the `AgentClient` that sent the event, as `{id, provider, contextCompaction?, compactsOnDemand?,
/// compactsItself?, modelAddressVariable?, hasContextWindow?, wakesAfterBackgroundWork?, wakesAfterLostWork?}`.
fn source_of(p: &Value) -> Result<SourceInfo, EngineError> {
    let c = p.get("source").ok_or_else(|| EngineError::invalid("Missing source."))?;
    let yes = |key: &str| c.get(key) == Some(&json!(true));
    Ok(SourceInfo {
        context_compaction: opt_s(c, "contextCompaction").map(str::to_string),
        compacts_on_demand: yes("compactsOnDemand"),
        compacts_itself: yes("compactsItself"),
        model_address_variable: opt_s(c, "modelAddressVariable").map(str::to_string),
        has_context_window: yes("hasContextWindow"),
        wakes_after_background_work: yes("wakesAfterBackgroundWork"),
        wakes_after_lost_work: yes("wakesAfterLostWork"),
        ..SourceInfo::new(s(c, "id")?, s(c, "provider")?)
    })
}

fn lifecycle(engine: &mut TurnEngine) -> Result<&mut TurnLifecycle, EngineError> {
    engine
        .lifecycle
        .as_mut()
        .ok_or_else(|| EngineError::invalid("The turn engine is not started: call runtime:turns.init first."))
}

/// The state the TypeScript facade reads synchronously, by section.
fn turn_probe(lc: &TurnLifecycle) -> Map<String, Value> {
    let mut running = Map::new();
    let mut states = Map::new();
    for (turn_id, turn) in lc.running_turns.iter() {
        running.insert(turn_id.to_string(), running_json(turn));
        states.insert(turn_id.to_string(), turn_state(lc, turn_id, turn));
    }
    let mut last = Map::new();
    for (agent, at) in lc.last_event_at.iter() {
        last.insert(agent.to_string(), json!(at));
    }
    let mut completing: Vec<&String> = lc.completing_turns.iter().collect();
    completing.sort();
    let mut waiting = Map::new();
    for (thread, work) in lc.waiting_threads.iter() {
        waiting.insert(
            thread.to_string(),
            json!({ "agentId": work.agent_id, "clientId": work.client.id, "since": work.since }),
        );
    }
    let mut probe = Map::new();
    probe.insert("running".into(), Value::Object(running));
    probe.insert("completing".into(), json!(completing));
    probe.insert("ended".into(), json!(lc.ended_turns));
    let mut empty_answers: Vec<&String> = lc.empty_answer_retries.iter().collect();
    empty_answers.sort();
    probe.insert("emptyAnswers".into(), json!(empty_answers));
    probe.insert("failed".into(), json!(lc.failed_turns().into_iter().map(|(a, t)| json!([a, t])).collect::<Vec<_>>()));
    probe.insert("lastEventAt".into(), Value::Object(last));
    probe.insert("waiting".into(), Value::Object(waiting));
    let mut timings = Map::new();
    for (turn, t) in lc.turn_timings.iter() {
        timings.insert(
            turn.to_string(),
            json!({ "queueWaitMs": t.queue_wait_ms, "startMs": t.start_ms, "providerStartMs": t.provider_start_ms, "firstOutputMs": t.first_output_ms }),
        );
    }
    probe.insert("timings".into(), Value::Object(timings));
    probe.insert("states".into(), Value::Object(states));
    // Agents the loop holds anything of (processes are noted from events of a turn, so their agents are here).
    let mut agents: Vec<String> = lc.last_event_at.iter().map(|(a, _)| a.to_string()).collect();
    for (_, turn) in lc.running_turns.iter() {
        agents.push(turn.agent_id.clone());
    }
    for (agent, _) in lc.subagent_turns.iter() {
        agents.push(agent.to_string());
    }
    agents.sort();
    agents.dedup();
    probe.insert("subagents".into(), Value::Array(lc.subagent_turns(&agents)));
    probe.insert("processes".into(), Value::Array(lc.background_processes(&agents)));
    let mut children = Map::new();
    for (child, parent) in lc.codex_children.iter() {
        children.insert(
            child.to_string(),
            json!({ "agentId": parent.agent_id, "threadId": parent.thread_id, "turnId": parent.turn_id }),
        );
    }
    probe.insert("codexChildren".into(), Value::Object(children));
    let mut child_turns = Map::new();
    for (child, (turn, client)) in lc.codex_child_turns.iter() {
        child_turns.insert(child.to_string(), json!({ "turnId": turn, "clientId": client.id }));
    }
    probe.insert("codexChildTurns".into(), Value::Object(child_turns));
    // The turns whose completion waits for a finish check (the app cancels a check that is no longer awaited).
    probe.insert("checks".into(), json!(lc.pending_finish_checks()));
    // `quietChannelTurn(turnId)` is true for these turns.
    let mut quiet: Vec<&String> =
        lc.quiet_channel_turns.iter().filter(|turn| !lc.reported_failures.has(turn.as_str())).collect();
    quiet.sort();
    probe.insert("quietChannel".into(), json!(quiet));
    // `channelNote`: the narration messages of each turn that are its result.
    let mut notes = Map::new();
    for (turn, messages) in lc.channel_result_notes.iter() {
        notes.insert(turn.to_string(), json!(messages));
    }
    probe.insert("channelNotes".into(), Value::Object(notes));
    probe
}

/// Forget one turn without completing it.
///
/// `mark_ended`: the state part of `settleOrphanedTurn` (the TypeScript side settles the deliveries and the
/// conversation). Without it: the hand-over of a turn to the TypeScript loop, which carries on with the state from the
/// probe (`states`); everything this loop keeps about the turn goes, its timers too.
fn drop_turn(
    lc: &mut TurnLifecycle,
    ports: &mut dyn TurnPorts,
    turn_id: &str,
    mark_ended: bool,
) -> Result<(), TurnError> {
    if let Some(running) = lc.running_turns.get(turn_id).cloned() {
        lc.keep_turn_timing(turn_id, &running);
    }
    let timers: Vec<String> = lc
        .timers
        .iter()
        .filter(|(_, kind)| match kind {
            TimerKind::QuietEnd { turn_id: t, .. } | TimerKind::CompactionDeadline { turn_id: t, .. } => t == turn_id,
        })
        .map(|(key, _)| key.clone())
        .collect();
    for key in timers {
        if let Ok(handle) = serde_json::from_str::<Value>(&key) {
            lc.clear_timer(ports, &handle)?;
            let threads: Vec<String> =
                lc.compaction_deadlines.iter().filter(|(_, h)| **h == handle).map(|(t, _)| t.to_string()).collect();
            for thread in threads {
                lc.compaction_deadlines.delete(&thread);
            }
        }
    }
    lc.running_turns.delete(turn_id);
    lc.turn_retries.delete(turn_id);
    lc.capacity_notices.remove(turn_id);
    lc.retry_notices.remove(turn_id);
    lc.reported_failures.delete(turn_id);
    lc.quiet_empty_answers.remove(turn_id);
    lc.quiet_end_timers.delete(turn_id);
    lc.quiet_stops.remove(turn_id);
    lc.quiet_repeats.remove(turn_id);
    lc.traces.drop_turn(turn_id);
    lc.no_update_steps.delete(turn_id);
    // A completion that waits for its finish check cannot go on once its turn is gone.
    lc.pending_checks.delete(turn_id);
    if mark_ended {
        lc.mark_ended(turn_id);
        return Ok(());
    }
    lc.turn_errors.delete(turn_id);
    lc.turn_causes.delete(turn_id);
    lc.limited_turns.delete(turn_id);
    lc.failover_turns.delete(turn_id);
    lc.compaction_failures.delete(turn_id);
    lc.safety_blocked_turns.remove(turn_id);
    lc.no_update_turns.remove(turn_id);
    lc.task_start_turns.remove(turn_id);
    lc.quiet_turns.retain(|t| t != turn_id);
    lc.follow_up_turns.retain(|t| t != turn_id);
    lc.quiet_channel_turns.remove(turn_id);
    lc.channel_result_notes.delete(turn_id);
    lc.completing_turns.remove(turn_id);
    lc.ended_turns.retain(|t| t != turn_id);
    let items: Vec<String> = lc.item_turns.iter().filter(|(_, t)| *t == turn_id).map(|(i, _)| i.to_string()).collect();
    for item in items {
        lc.item_turns.delete(&item);
    }
    Ok(())
}

fn held_json(held: &HeldError) -> Value {
    let mut out = json!({ "message": held.message, "context": held.context });
    if held.quiet {
        out["quiet"] = json!(true);
    }
    if let Some(link) = &held.link {
        out["link"] = json!(link);
    }
    if held.moves_to_backup {
        out["movesToBackup"] = json!(true);
    }
    if held.stalled {
        out["stalled"] = json!(true);
    }
    if held.looped {
        out["loop"] = json!(true);
    }
    if held.exited {
        out["exited"] = json!(true);
    }
    out
}

/// Everything the loop keeps about one running turn, in the shape of the TypeScript loop's fields (input of
/// `TurnLifecycle.adoptTurn`): what the TypeScript loop needs to carry on with a turn that is handed over to it.
fn turn_state(lc: &TurnLifecycle, turn_id: &str, turn: &RunningTurn) -> Value {
    let mut narration_open: Vec<&String> = turn.narration_open_tools.iter().collect();
    narration_open.sort();
    let reports: Map<String, Value> = turn.reports.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    let running = json!({
        "client": { "$client": turn.client.id, "provider": turn.client.provider },
        "agentId": turn.agent_id,
        "threadId": turn.thread_id,
        "startedAt": turn.started_at,
        "sentAt": turn.sent_at,
        "start": turn.start.as_ref().map(|s| json!({ "pickedAt": s.picked_at, "providerStartMs": s.provider_start_ms })),
        "firstOutputAt": turn.first_output_at,
        "produced": turn.produced,
        "acted": turn.acted,
        "carriedHistory": turn.carried_history,
        "workedBesidesReaction": turn.worked_besides_reaction,
        "compacted": turn.compacted,
        "startedBackgroundWork": turn.started_background_work,
        "narration": turn.narration,
        "narrationStepKnown": turn.narration_step_known,
        "narrationOpenTools": narration_open,
        "openTools": turn.open_tools,
        "failureReports": turn.failure_reports,
        "lastEventAt": turn.last_event_at,
        "unprompted": turn.unprompted,
        "reports": reports,
        "continues": turn.continues,
    });
    let mut marks = Vec::new();
    for (name, has) in [
        ("capacityNotices", lc.capacity_notices.contains(turn_id)),
        ("retryNotices", lc.retry_notices.contains(turn_id)),
        ("safetyBlockedTurns", lc.safety_blocked_turns.contains(turn_id)),
        ("noUpdateTurns", lc.no_update_turns.contains(turn_id)),
        ("taskStartTurns", lc.task_start_turns.contains(turn_id)),
        ("quietTurns", lc.quiet_turns.iter().any(|t| t == turn_id)),
        ("followUpTurns", lc.follow_up_turns.iter().any(|t| t == turn_id)),
        ("quietChannelTurns", lc.quiet_channel_turns.contains(turn_id)),
        ("quietEmptyAnswers", lc.quiet_empty_answers.contains(turn_id)),
        ("quietStops", lc.quiet_stops.contains(turn_id)),
        ("quietRepeats", lc.quiet_repeats.contains(turn_id)),
    ] {
        if has {
            marks.push(name);
        }
    }
    let mut values = Map::new();
    if let Some(v) = lc.turn_errors.get(turn_id) {
        values.insert("turnErrors".into(), json!(v));
    }
    if let Some(v) = lc.turn_causes.get(turn_id) {
        values.insert("turnCauses".into(), json!(v));
    }
    if let Some(v) = lc.turn_retries.get(turn_id) {
        values.insert("turnRetries".into(), json!(v));
    }
    if let Some(v) = lc.limited_turns.get(turn_id) {
        values.insert("limitedTurns".into(), json!(v));
    }
    if let Some(v) = lc.failover_turns.get(turn_id) {
        values.insert("failoverTurns".into(), held_json(v));
    }
    if let Some(v) = lc.compaction_failures.get(turn_id) {
        values.insert("compactionFailures".into(), held_json(v));
    }
    if let Some(v) = lc.reported_failures.get(turn_id) {
        values.insert("reportedFailures".into(), json!(v));
    }
    if let Some(v) = lc.no_update_steps.get(turn_id) {
        values.insert("noUpdateSteps".into(), json!(v));
    }
    if let Some(v) = lc.channel_result_notes.get(turn_id) {
        values.insert("channelResultNotes".into(), json!(v));
    }
    let items: Vec<&str> = lc.item_turns.iter().filter(|(_, t)| *t == turn_id).map(|(i, _)| i).collect();
    json!({ "turnId": turn_id, "running": running, "marks": marks, "values": values, "items": items })
}

fn running_json(turn: &RunningTurn) -> Value {
    json!({ "agentId": turn.agent_id, "threadId": turn.thread_id, "clientId": turn.client.id, "startedAt": turn.started_at })
}

/// Only the sections that differ from what was sent last (`full` sends all), with the number of this probe.
fn probe_delta(engine: &mut TurnEngine, full: bool) -> (Value, u64) {
    let Some(lc) = engine.lifecycle.as_ref() else { return (Value::Null, engine.probe_seq) };
    let now = turn_probe(lc);
    let mut changed = Map::new();
    for (key, value) in now {
        if full || engine.sent.get(&key) != Some(&value) {
            engine.sent.insert(key.clone(), value.clone());
            changed.insert(key, value);
        }
    }
    engine.probe_seq += 1;
    (Value::Object(changed), engine.probe_seq)
}

/// What a blocking engine task needs to build its ports.
struct PortsParts {
    link: Arc<HostLink>,
    handle: tokio::runtime::Handle,
    scope: &'static str,
    ctx: Option<String>,
    service: Arc<RuntimeService>,
    data: Arc<DataPorts>,
}

impl PortsParts {
    fn make(self) -> HostTurnPorts {
        let native = NativePorts::new(self.service).with_data(self.data);
        HostTurnPorts::new(self.link, self.handle, self.scope, self.ctx, native)
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

async fn locked<T: Send + 'static>(
    mutex: &Arc<Mutex<T>>,
    what: &str,
) -> Result<tokio::sync::OwnedMutexGuard<T>, EngineError> {
    tokio::time::timeout(LOCK_WAIT, Arc::clone(mutex).lock_owned())
        .await
        .map_err(|_| EngineError::internal(format!("The {what} engine stayed busy for {} s.", LOCK_WAIT.as_secs())))
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, EngineError> {
    tokio::task::spawn_blocking(work).await.map_err(|e| {
        EngineError::internal(if e.is_panic() { "The engine panicked.".to_string() } else { e.to_string() })
    })
}

fn agent_ids(p: &Value) -> Vec<String> {
    strings(p, "agentIds")
}

/// One `runtime:turns.<name>` request (also the timer pump's `fireTimer` and the finish-check watches).
async fn turn_request(parts: TurnParts, name: String, p: Value) -> Result<Value, EngineError> {
    let mut engine = locked(&parts.engine, "turn").await?;
    let handle = tokio::runtime::Handle::current();
    let work = parts.clone();
    let (reply, started) = blocking(move || turn_operation(&mut engine, &work, handle, &name, &p)).await??;
    if parts.check_poll_ms.load(std::sync::atomic::Ordering::Relaxed) > 0 {
        for turn in started {
            watch_check(parts.clone(), turn);
        }
    }
    Ok(reply)
}

/// [`turn_request`] as a plain boxed future, for the tasks that [`turn_request`] itself starts.
fn turn_request_boxed(parts: TurnParts, name: String, p: Value) -> BoxFuture<Result<Value, EngineError>> {
    Box::pin(turn_request(parts, name, p))
}

/// The 250 ms abort poll and the 30 s deadline of one waiting finish check (`#checkFinish` of the TypeScript loop). The
/// poll ends the check when the turn may not go on; the deadline ends it without a gap. What they change goes to the app
/// as a `runtime:turns.changed` event. The task ends when the turn no longer waits (the app reported the check result,
/// the turn was dropped, or the engine was disposed).
fn watch_check(parts: TurnParts, turn_id: String) {
    let watches = Arc::clone(&parts.checks);
    let key = turn_id.clone();
    let id = watches.next_id();
    let poll = Duration::from_millis(parts.check_poll_ms.load(std::sync::atomic::Ordering::Relaxed).max(1));
    let limit = Duration::from_millis(parts.check_deadline_ms.load(std::sync::atomic::Ordering::Relaxed));
    let task = tokio::spawn(async move {
        let since = tokio::time::Instant::now();
        let mut polls: u64 = 0;
        loop {
            tokio::time::sleep(poll.min(limit.saturating_sub(since.elapsed()))).await;
            let deadline = since.elapsed() >= limit;
            polls += 1;
            let ctx = format!("check-{id}-{polls}");
            let (op, params) = if deadline {
                ("finishCheckDone", json!({ "ctx": ctx, "turnId": turn_id, "result": null, "now": now_ms() }))
            } else {
                ("pollFinishCheck", json!({ "ctx": ctx, "turnId": turn_id, "now": now_ms() }))
            };
            match turn_request_boxed(parts.clone(), op.to_string(), params).await {
                Ok(reply) => {
                    let pending = reply["result"]["pending"] == json!(true);
                    let changed = reply["status"] != json!("ok")
                        || reply.get("quietFailures").is_some()
                        || reply.get("checks").is_some()
                        || reply["probe"].as_object().is_some_and(|probe| !probe.is_empty());
                    if changed {
                        parts.link.notify(TURNS_CHANGED_EVENT, json!({ "cause": "check", "reply": reply })).await;
                    }
                    if !pending {
                        break;
                    }
                }
                Err(error) => {
                    parts.link.notify(TURNS_CHANGED_EVENT, json!({ "cause": "check", "error": error.message })).await;
                    break;
                }
            }
        }
        parts.checks.ended(&turn_id, id);
    });
    if let Some((_, earlier)) = watches.lock().insert(key, (id, task.abort_handle())) {
        earlier.abort();
    }
}

/// The body of [`turn_request`], on a blocking thread with the turn lock held. Returns the reply and the turns whose
/// finish check started in this request.
fn turn_operation(
    engine: &mut TurnEngine,
    parts: &TurnParts,
    handle: tokio::runtime::Handle,
    name: &str,
    p: &Value,
) -> Result<(Value, Vec<String>), EngineError> {
    engine.stats.requests += 1;
    if let Some(lc) = engine.lifecycle.as_mut() {
        apply_redaction(&parts.redaction, &mut engine.redaction_applied, lc.redactor_mut());
    }
    if name == "init" {
        use std::sync::atomic::Ordering::Relaxed;
        parts.native_plan.store(p.get("nativePlan") != Some(&json!(false)), Relaxed);
        let ms =
            |key: &str, default: Duration| p.get(key).and_then(Value::as_u64).unwrap_or(default.as_millis() as u64);
        parts.check_poll_ms.store(ms("checkPollMs", CHECK_POLL), Relaxed);
        parts.check_deadline_ms.store(ms("checkDeadlineMs", CHECK_DEADLINE), Relaxed);
    }
    let native = NativePorts::new(Arc::clone(&parts.service))
        .with_plan(parts.native_plan.load(std::sync::atomic::Ordering::Relaxed))
        .with_data(Arc::clone(&parts.data));
    let mut ports = HostTurnPorts::new(Arc::clone(&parts.link), handle.clone(), "turns", ctx_of(p), native)
        .with_timers(Arc::clone(&parts.timers))
        .holding_checks();
    // What only announces waits for the end of the operation: when it is unsupported, the TypeScript loop runs it again
    // and announces it itself.
    ports.set_deferring(true);
    let checks_before: Vec<String> =
        engine.lifecycle.as_ref().map(TurnLifecycle::pending_finish_checks).unwrap_or_default();
    let now = || i(p, "now").unwrap_or_else(|_| now_ms());
    let outcome: Outcome = match name {
        "init" => {
            let home = s(p, "home")?;
            parts.timers.clear_all();
            parts.checks.clear_all();
            let mut lc = TurnLifecycle::new(
                home,
                p.get("hasCheckFinish") == Some(&json!(true)),
                p.get("hasStepDetail") == Some(&json!(true)),
            );
            // What the TypeScript side registered for redaction before the engine started.
            engine.redaction_applied = 0;
            apply_redaction(&parts.redaction, &mut engine.redaction_applied, lc.redactor_mut());
            engine.lifecycle = Some(lc);
            engine.sent.clear();
            Outcome::Ok(Value::Null)
        }
        "handleNotification" => {
            let notification = notification_of(p)?;
            let source = source_of(p)?;
            lifecycle(engine)?.handle_notification(&mut ports, &notification, &source, i(p, "now")?).map(|()| Value::Null).into()
        }
        "handleStreamingDelta" => lifecycle(engine)?
            .handle_streaming_delta(&mut ports, &notification_of(p)?, i(p, "now")?)
            .map(|()| Value::Null)
            .into(),
        "interruptTurnsOf" => {
            let keep = p.get("keepRecoverable") == Some(&json!(true));
            lifecycle(engine)?.interrupt_turns_of(&mut ports, s(p, "clientId")?, keep, now()).map(|()| Value::Null).into()
        }
        "settleOrphanedTurn" => {
            let terminal = s(p, "terminal")?;
            if terminal != "failed" && terminal != "interrupted" {
                return Err(EngineError::invalid("terminal must be failed or interrupted"));
            }
            lifecycle(engine)?
                .settle_orphaned_turn(&mut ports, s(p, "agentId")?, opt_s(p, "threadId"), s(p, "turnId")?, terminal, now())
                .map(|()| Value::Null)
                .into()
        }
        "requestNoUpdate" => lifecycle(engine)?
            .request_no_update(
                &mut ports,
                s(p, "agentId")?,
                s(p, "threadId")?,
                s(p, "turnId")?,
                p.get("channelRun") == Some(&json!(true)),
                now(),
            )
            .map(|answer| answer.map_or(Value::Null, |a| json!(a)))
            .into(),
        "reportRoutineFailure" => lifecycle(engine)?
            .report_routine_failure(
                &mut ports,
                s(p, "agentId")?,
                s(p, "turnId")?,
                s(p, "reason")?,
                p.get("channelRun") == Some(&json!(true)),
            )
            .map(Value::Bool)
            .into(),
        "keepChannelTurnAnswers" => {
            lifecycle(engine)?.keep_channel_turn_answers(s(p, "turnId")?);
            Outcome::Ok(Value::Null)
        }
        "finishCheckDone" | "pollFinishCheck" => {
            let turn = s(p, "turnId")?;
            let lc = lifecycle(engine)?;
            let done = if name == "finishCheckDone" {
                lc.finish_check_done(&mut ports, turn, p.get("result").cloned().filter(|r| !r.is_null()), now())
            } else {
                lc.poll_finish_check(&mut ports, turn, now())
            };
            match done {
                Ok(()) => Outcome::Ok(json!({ "pending": lc.pending_finish_checks().iter().any(|t| t == turn) })),
                Err(error) => Outcome::from(Err::<Value, _>(error)),
            }
        }
        "fireTimer" => {
            // A due timer (the pump) or one the app fires early: either way it fires once.
            let timer = p.get("handle").cloned().unwrap_or(Value::Null);
            let _ = parts.timers.port(&handle, "clear", std::slice::from_ref(&timer));
            lifecycle(engine)?.fire_timer(&mut ports, &timer, i(p, "now")?).map(|()| Value::Null).into()
        }
        "deliveriesStarting" => {
            let start = DeliveryStart {
                picked_at: i(p, "pickedAt")?,
                provider_start_ms: p.get("providerStartMs").and_then(Value::as_f64).map(|f| f as i64),
            };
            lifecycle(engine)?.deliveries_starting(&strings(p, "deliveryIds"), start);
            Outcome::Ok(Value::Null)
        }
        "takeTurnTiming" => Outcome::Ok(lifecycle(engine)?.take_turn_timing(s(p, "turnId")?).map_or(Value::Null, |t| {
            json!({ "queueWaitMs": t.queue_wait_ms, "startMs": t.start_ms, "providerStartMs": t.provider_start_ms, "firstOutputMs": t.first_output_ms })
        })),
        "startedTask" => {
            lifecycle(engine)?.started_task(s(p, "turnId")?);
            Outcome::Ok(Value::Null)
        }
        "trackItem" => {
            lifecycle(engine)?.track_item(s(p, "itemId")?, s(p, "turnId")?);
            Outcome::Ok(Value::Null)
        }
        "forgetEnded" => {
            lifecycle(engine)?.forget_ended(s(p, "turnId")?);
            Outcome::Ok(Value::Null)
        }
        "markFailedTurn" | "acknowledgeFailedTurn" => {
            let (agent, turn) = (s(p, "agentId")?, s(p, "turnId")?);
            let lc = lifecycle(engine)?;
            let r = if name == "markFailedTurn" {
                lc.mark_failed_turn(&mut ports, agent, turn)
            } else {
                lc.acknowledge_failed_turn(&mut ports, agent, turn)
            };
            r.map(|()| Value::Null).into()
        }
        "forgetAgent" => lifecycle(engine)?.forget_agent(&mut ports, s(p, "agentId")?).map(|()| Value::Null).into(),
        "dropTurn" => drop_turn(lifecycle(engine)?, &mut ports, s(p, "turnId")?, p.get("markEnded") == Some(&json!(true)))
            .map(|()| Value::Null)
            .into(),
        "dispose" => {
            parts.timers.clear_all();
            parts.checks.clear_all();
            match engine.lifecycle.as_mut() {
                Some(lc) => lc.dispose(&mut ports).map(|()| Value::Null).into(),
                None => Outcome::Ok(Value::Null),
            }
        }
        "continuesAfterProviderExit" => lifecycle(engine)?
            .continues_after_provider_exit(&mut ports, s(p, "agentId")?, s(p, "turnId")?, &strings(p, "deliveryIds"))
            .map(Value::Bool)
            .into(),
        "taskRunsInProvider" => lifecycle(engine)?
            .task_runs_in_provider(&mut ports, s(p, "agentId")?, s(p, "taskId")?)
            .map(Value::Bool)
            .into(),
        "backgroundWork" => lifecycle(engine)?
            .background_work(&mut ports, &agent_ids(p))
            .map(|work| {
                json!(work
                    .into_iter()
                    .map(|(agent, task, since)| json!({ "agentId": agent, "taskId": task, "since": since }))
                    .collect::<Vec<_>>())
            })
            .into(),
        "subagentTurns" => Outcome::Ok(json!(lifecycle(engine)?.subagent_turns(&agent_ids(p)))),
        "backgroundProcesses" => Outcome::Ok(json!(lifecycle(engine)?.background_processes(&agent_ids(p)))),
        "probe" => {
            let (probe, seq) = probe_delta(engine, true);
            return Ok((json!({ "status": "ok", "result": Value::Null, "probe": probe, "probeSeq": seq }), Vec::new()));
        }
        "stats" => {
            let stats = &engine.stats;
            Outcome::Ok(json!({
                "requests": stats.requests,
                "hostCalls": stats.host_calls,
                "failed": stats.failed,
                "handedOver": stats.handed_over,
                "started": engine.lifecycle.is_some(),
                "timers": parts.timers.len(),
                "checks": parts.checks.lock().len(),
                "checksStarted": stats.checks_started,
                "checksSkipped": stats.checks_skipped,
            }))
        }
        other => {
            return Err(EngineError { code: METHOD_NOT_FOUND, message: format!("No such method: runtime:turns.{other}") });
        }
    };
    let unsupported = matches!(outcome, Outcome::Unsupported(_));
    if unsupported && let Some((input, answer)) = ports.native.take_last_consider() {
        parts.service.remember_consider(&input, answer);
    }
    // The finish checks this request started: the loop called `hooks.checkFinish` and now waits for these turns.
    let mut started = Vec::new();
    let mut checks = Vec::new();
    let requested = ports.take_started_checks();
    if !unsupported {
        if let Some(lc) = engine.lifecycle.as_mut() {
            let fresh: Vec<String> =
                lc.pending_finish_checks().into_iter().filter(|turn| !checks_before.contains(turn)).collect();
            for turn in fresh {
                match requested.iter().rev().find(|check| check.turn_id.as_deref() == Some(turn.as_str())) {
                    Some(check) => {
                        checks.push(json!({ "turnId": turn, "agentId": check.agent_id, "input": check.input }));
                        started.push(turn);
                    }
                    // A wait with no check to run cannot end by itself: end it as a check that gave nothing.
                    None => {
                        let ended = lc.finish_check_done(&mut ports, &turn, None, now_ms());
                        ports.quiet_failures.push(match ended {
                            Ok(()) => format!("The finish check of turn {turn} had no input; the turn did not wait."),
                            Err(error) => format!("The finish check of turn {turn} had no input: {error:?}"),
                        });
                    }
                }
            }
        }
        engine.stats.checks_started += checks.len() as u64;
        engine.stats.checks_skipped += requested.len().saturating_sub(checks.len()) as u64;
    }
    // App code that the deferred effects run reads the state after this operation (see the module docs).
    if !unsupported && ports.deferred_len() > 0 {
        let (probe, seq) = probe_delta(engine, false);
        if probe.as_object().is_some_and(|sections| !sections.is_empty()) {
            ports.notify(
                TURNS_CHANGED_EVENT,
                json!({ "cause": "probe", "reply": { "status": "ok", "result": Value::Null, "probe": probe, "probeSeq": seq } }),
            );
        }
    }
    ports.finish(!unsupported);
    engine.stats.host_calls += ports.host_calls;
    match &outcome {
        Outcome::Unsupported(why) => *engine.stats.handed_over.entry((*why).to_string()).or_default() += 1,
        Outcome::Failed(_) | Outcome::Error { .. } => engine.stats.failed += 1,
        Outcome::Ok(_) => {}
    }
    let mut reply = reply_of(outcome, std::mem::take(&mut ports.quiet_failures));
    let (probe, seq) = probe_delta(engine, false);
    reply.insert("probe".into(), probe);
    reply.insert("probeSeq".into(), json!(seq));
    if !checks.is_empty() {
        reply.insert("checks".into(), Value::Array(checks));
    }
    Ok((Value::Object(reply), started))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_thread_contract_method_has_an_endpoint() {
        let mut endpoints: Vec<&str> =
            ENGINE_METHODS.iter().filter_map(|m| m.strip_prefix("runtime:threads.")).collect();
        endpoints.retain(|m| *m != "init" && *m != "stats");
        let mut contract: Vec<&str> = crate::thread_lifecycle::ports::port_methods().collect();
        endpoints.sort_unstable();
        contract.sort_unstable();
        assert_eq!(endpoints, contract);
        let mut all = ENGINE_METHODS.to_vec();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), ENGINE_METHODS.len(), "an engine method is listed twice");
    }

    #[test]
    fn a_thread_failure_keeps_its_error_and_defect_mark() {
        let failure = TurnError::Port(json!({ "kind": "ProviderSessionBusyError", "message": "busy" }).to_string());
        let reply = reply_of(thread_outcome(Err(failure)), Vec::new());
        assert_eq!(reply["status"], json!("failed"));
        assert_eq!(reply["message"], json!("busy"));
        assert_eq!(reply["error"], json!({ "kind": "ProviderSessionBusyError", "message": "busy" }));
        assert_eq!(reply["defect"], json!(false));
        let defect = crate::thread_lifecycle::ctx::throw("store.list failed");
        let reply = reply_of(thread_outcome(Err(defect)), Vec::new());
        assert_eq!(reply["error"], json!({ "kind": "Error", "message": "store.list failed" }));
        assert_eq!(reply["defect"], json!(true));
    }

    /// A host that answers every call at once and keeps `scope name` of each.
    struct Answering(tokio::sync::mpsc::UnboundedSender<Value>);

    impl super::super::HostSink for Answering {
        fn emit(&self, _event: &'static str, payload: Value) -> crate::provider_request::BoxFuture<'static, bool> {
            let ok = self.0.send(payload).is_ok();
            Box::pin(async move { ok })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_thread_ports_of_the_drain_run_on_the_thread_lifecycle() {
        let link = Arc::new(HostLink::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        link.attach(Arc::new(Answering(tx)));
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let answerer = {
            let (link, seen) = (Arc::clone(&link), Arc::clone(&seen));
            tokio::spawn(async move {
                while let Some(call) = rx.recv().await {
                    let name = call["name"].as_str().unwrap_or("").to_string();
                    seen.lock().unwrap().push(format!("{} {name}", call["scope"].as_str().unwrap_or("")));
                    let id = call["id"].as_u64().unwrap();
                    let answer = match name.as_str() {
                        "options.asksFirst" => Ok(json!(true)),
                        "workspace.codexApprovalPolicy" => Err("no policy".to_string()),
                        _ => Ok(json!({ "answered": name })),
                    };
                    link.reply(id, answer);
                }
            })
        };
        let service = Arc::new(RuntimeService::new());
        let handle = tokio::runtime::Handle::current();
        let results = tokio::task::spawn_blocking(move || {
            let engine = Arc::new(Mutex::new(ThreadsEngine::default()));
            let redaction: RedactionLog = Arc::default();
            let native = || NativePorts::new(Arc::clone(&service));
            let mut host = HostTurnPorts::new(Arc::clone(&link), handle.clone(), "drain", Some("d1".into()), native());
            let mut thread_host = HostTurnPorts::new(link, handle.clone(), "threads", Some("d1".into()), native());
            let mut calls = 0;
            let mut ports = DrainPorts {
                host: &mut host,
                threads: Some(NativeThreads {
                    engine: &engine,
                    redaction: &redaction,
                    handle: &handle,
                    ports: &mut thread_host,
                    calls: &mut calls,
                }),
            };
            let hold = ports.call("threads.holdRuntimeRefresh", &[json!("a1"), json!(false)]);
            let released = ports.call("threads.releaseRuntimeRefresh", &[hold.clone().unwrap()]);
            let handoff = ports.call("threads.consumePendingHandoff", &[json!("ext-1")]);
            let policy = ports.call("threads.approvalPolicy", &[json!({ "id": "a1", "access": "full" })]);
            let other = ports.call("mailbox.nextQueued", &[json!("a1")]);
            let unknown = ports.call("threads.notAContractMethod", &[]);
            (vec![hold, released, handoff, policy, other, unknown], calls)
        })
        .await
        .unwrap();
        answerer.abort();
        let (results, calls) = results;
        assert_eq!(results[0], Ok(json!({ "$hold": 1 })));
        assert_eq!(results[1], Ok(Value::Null));
        assert_eq!(results[2], Ok(Value::Null));
        let policy_error = crate::thread_lifecycle::ctx::error_json(&results[3].clone().unwrap_err().0);
        assert_eq!(policy_error, json!({ "kind": "Error", "message": "no policy", "defect": true }));
        assert_eq!(results[4], Ok(json!({ "answered": "mailbox.nextQueued" })));
        assert_eq!(results[5], Ok(json!({ "answered": "threads.notAContractMethod" })));
        assert_eq!(calls, 4);
        assert_eq!(
            *seen.lock().unwrap(),
            [
                "threads options.asksFirst",
                "threads workspace.codexApprovalPolicy",
                "drain mailbox.nextQueued",
                "drain threads.notAContractMethod",
            ]
        );
    }

    /// Ports that refuse every call (the reads below need none).
    struct NoPorts;

    impl TurnPorts for NoPorts {
        fn call(&mut self, name: &str, _args: &[Value]) -> PortResult {
            Err(PortError(format!("unexpected port {name}")))
        }

        fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn drain_reads_never_wait_for_a_running_drain_request() {
        let engines = Engines::new(Arc::new(RuntimeService::new()), Arc::new(HostLink::default()));
        let holds = |engines: &Engines, agent: &str| {
            engines.drain_read(Some(0), &mut NoPorts, |drain, _| drain.holds_session_settings(agent))
        };
        assert!(!holds(&engines, "a1"));
        let reply = engines.call("runtime:drain.holdSessionSettings", json!({ "agentId": "a1" })).await.unwrap();
        assert_eq!(reply["result"], json!(1), "{reply}");
        // Free: the live scheduler.
        assert!(holds(&engines, "a1"));
        // A request holds the agent lock: the state at the end of the last request, and a change of the running
        // request is not seen yet.
        let mut agent = engines.agent.lock().await;
        agent.drain.scheduler.hold_session_settings("a2");
        assert!(holds(&engines, "a1"));
        assert!(!holds(&engines, "a2"));
        drop(agent);
        assert!(holds(&engines, "a2"));
        // A failed request keeps its state too.
        engines.agent.lock().await.drain.scheduler.hold_session_settings("a3");
        let failed = engines.call("runtime:drain.ownChatHold", json!({})).await;
        assert!(failed.is_err(), "{failed:?}");
        let _agent = engines.agent.lock().await;
        assert!(holds(&engines, "a3"));
    }

    /// The mailbox of one running delivery `d1` to `a1` in its own chat.
    struct OneDelivery;

    impl TurnPorts for OneDelivery {
        fn call(&mut self, name: &str, _args: &[Value]) -> PortResult {
            let context = json!({ "delivery": { "id": "d1", "recipientAgentId": "a1", "status": "running" } });
            match name {
                "mailbox.unresolvedDeliveries" => Ok(json!([context])),
                "mailbox.getDelivery" => Ok(context),
                "mailbox.laneIdForDelivery" => Ok(Value::Null),
                _ => Err(PortError(format!("unexpected port {name}"))),
            }
        }

        fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn boot_reads_never_wait_for_a_running_request() {
        let engines = Engines::new(Arc::new(RuntimeService::new()), Arc::new(HostLink::default()));
        let orphaned =
            |engines: &Engines| engines.boot_read(&mut OneDelivery, |boot, ports| boot.has_orphaned_own_chat_delivery(ports, "a1"));
        assert_eq!(orphaned(&engines), Ok(false));
        engines.agent.lock().await.boot.orphan_deliveries_of_agent(&mut OneDelivery, "a1").unwrap();
        // Free: the live state.
        assert_eq!(orphaned(&engines), Ok(true));
        // A request holds the agent lock: the state at the end of the last boot request (none yet).
        let agent = engines.agent.lock().await;
        assert_eq!(orphaned(&engines), Ok(false));
        drop(agent);
        // A failed boot request keeps its state too.
        let failed = engines.call("runtime:boot.hasOrphanedOwnChatDelivery", json!({})).await;
        assert!(failed.is_err(), "{failed:?}");
        let _agent = engines.agent.lock().await;
        assert_eq!(orphaned(&engines), Ok(true));
    }

    #[test]
    fn redaction_registrations_are_taken_once_in_order() {
        let log: RedactionLog = Arc::default();
        let mut applied = 0;
        let mut redactor = Redactor::new();
        log.lock().unwrap().push(("registerSecretValues".into(), json!({ "values": ["sk-secret-value-123456"] })));
        apply_redaction(&log, &mut applied, &mut redactor);
        assert_eq!(applied, 1);
        assert!(!redactor.redact_text("key sk-secret-value-123456").contains("sk-secret-value-123456"));
        apply_redaction(&log, &mut applied, &mut redactor);
        assert_eq!(applied, 1);
    }
}
