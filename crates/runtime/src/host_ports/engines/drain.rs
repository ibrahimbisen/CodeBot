//! The drain scheduler behind `runtime:drain.*`.
//!
//! In TypeScript the start of a delivery is a fiber: while it waits for its provider, the other agents go on. Here an
//! operation takes the state of the scheduler and holds the lock of the agent engine while it works, and it gives both
//! back while it waits for the app ([`Lease`]). It goes on when the lock is free again, with the state as the others
//! left it.
//!
//! With `init {ownLanes: true}` each lane that passed its holds is an operation of its own ([`Lanes`]): the request or
//! the timer that scheduled it does not wait for it. The lanes get the engine in the order they were scheduled. A lane
//! that has something to tell (actions, failures) sends `runtime:drain.changed {cause: "lane", agentId, reply | error}`.
//! Without `ownLanes` the lanes run at the end of the request that scheduled them, one after the other (the recordings of
//! the TypeScript scheduler).
use super::super::HostLink;
use super::super::data::DataPorts;
use super::super::native::NativePorts;
use super::super::remote::HostTurnPorts;
use super::super::timers::TurnTimers;
use super::threads::{ThreadPorts, ThreadsEngine};
use super::{
    AgentEngine, DRAIN_CHANGED_EVENT, EngineError, METHOD_NOT_FOUND, Outcome, RedactionLog, blocking, ctx_of, i, locked,
    now_ms, opt_s, reply_of, s, strings,
};
use crate::drain_scheduler::{Action, DrainScheduler, DrainState, Lane, SettingsHold, StateLease};
use crate::service::RuntimeService;
use crate::thread_lifecycle::ctx::error_text;
use crate::thread_lifecycle::port_params;
use crate::turn_lifecycle::{PortError, PortResult, StreamedMessage, TextPiece, TurnPorts};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, PoisonError};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, OwnedMutexGuard, mpsc, watch};

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the engine keeps besides the scheduler.
#[derive(Default)]
struct Books {
    holds: HashMap<u64, SettingsHold>,
    next_hold: u64,
    requests: u64,
    timers_fired: u64,
    /// `init {nativePlan: false}`: the plan ports go to the app.
    app_plan: bool,
    /// `init {nativeThreads: true}`: the scheduler's `threads.*` ports run on the thread lifecycle.
    native_threads: bool,
    /// `init {ownLanes: true}`: see the module docs.
    own_lanes: bool,
    /// `threads.*` ports of the scheduler that the thread lifecycle answered.
    native_thread_calls: u64,
}

/// The lanes that run on their own (`#drainTasks`).
struct Lanes {
    /// To the task that starts them ([`start_lanes`]).
    due: mpsc::UnboundedSender<DueLane>,
    /// The agent and the end of each lane that was scheduled and did not end.
    running: std::sync::Mutex<(u64, HashMap<u64, (String, watch::Receiver<()>)>)>,
}

/// A lane that passed its holds.
pub(super) struct DueLane {
    lane: Lane,
    run: LaneRun,
}

/// One entry of [`Lanes::running`], until it is dropped.
struct LaneRun {
    id: u64,
    lanes: Arc<Lanes>,
    _end: watch::Sender<()>,
}

impl Drop for LaneRun {
    fn drop(&mut self) {
        lock(&self.lanes.running).1.remove(&self.id);
    }
}

impl Lanes {
    fn start(self: &Arc<Self>, lane: Lane) {
        let (end, ended) = watch::channel(());
        let id = {
            let mut running = lock(&self.running);
            running.0 += 1;
            let id = running.0;
            running.1.insert(id, (lane.agent_id.clone(), ended));
            id
        };
        let _ = self.due.send(DueLane { lane, run: LaneRun { id, lanes: Arc::clone(self), _end: end } });
    }
}

/// The parts a drain request needs; shared by the request handlers, the lanes and the timer pump.
#[derive(Clone)]
pub(super) struct DrainParts {
    engine: Arc<Mutex<AgentEngine>>,
    /// The thread lifecycle, for the native `threads.*` ports (locked per call).
    threads: Arc<Mutex<ThreadsEngine>>,
    redaction: RedactionLog,
    link: Arc<HostLink>,
    service: Arc<RuntimeService>,
    data: Arc<DataPorts>,
    /// `timers.set` / `timers.clear` of the scheduler (busy-session retries, unconfirmed starts, routine start retries).
    timers: Arc<TurnTimers>,
    /// A copy of the scheduler when the last operation gave its state back: what [`super::Engines::drain_read`] reads
    /// while an operation has the state.
    last: Arc<std::sync::Mutex<DrainScheduler>>,
    books: Arc<std::sync::Mutex<Books>>,
    lanes: Arc<Lanes>,
}

/// What the drain scheduler shares with the other engines.
pub(super) struct SharedParts {
    pub engine: Arc<Mutex<AgentEngine>>,
    pub threads: Arc<Mutex<ThreadsEngine>>,
    pub redaction: RedactionLog,
    pub link: Arc<HostLink>,
    pub service: Arc<RuntimeService>,
    pub data: Arc<DataPorts>,
}

impl DrainParts {
    /// The parts, the due timers and the due lanes ([`fire_timers`] and [`start_lanes`] take them).
    pub(super) fn new(shared: SharedParts) -> (Self, mpsc::UnboundedReceiver<Value>, mpsc::UnboundedReceiver<DueLane>) {
        let (timers, due_timers) = TurnTimers::new();
        let (due, due_lanes) = mpsc::unbounded_channel();
        let SharedParts { engine, threads, redaction, link, service, data } = shared;
        let lanes = Arc::new(Lanes { due, running: std::sync::Mutex::default() });
        let (last, books) = (Arc::default(), Arc::default());
        (Self { engine, threads, redaction, link, service, data, timers, last, books, lanes }, due_timers, due_lanes)
    }

    pub(super) fn clear_timers(&self) {
        self.timers.clear_all();
    }

    /// A copy of the scheduler as the last operation left it.
    pub(super) fn last(&self) -> DrainScheduler {
        lock(&self.last).clone()
    }

    /// `taskFor(agentId)`, or `pendingTasks()` without an agent: the end of the lanes that were scheduled so far, `None`
    /// when there is none.
    pub(super) fn tasks(&self, agent_id: Option<&str>) -> Option<impl Future<Output = ()> + Send + use<>> {
        let ends: Vec<watch::Receiver<()>> = lock(&self.lanes.running)
            .1
            .values()
            .filter(|(agent, _)| agent_id.is_none_or(|id| id == agent))
            .map(|(_, end)| end.clone())
            .collect();
        (!ends.is_empty()).then(|| async move {
            for mut end in ends {
                while end.changed().await.is_ok() {}
            }
        })
    }

    /// The end or the wait of an operation: the engine gets the state back, and the lanes that may start are due.
    fn give_back(&self, state: &mut DrainState, mut agent: OwnedMutexGuard<AgentEngine>) {
        std::mem::swap(state, agent.drain.state_mut());
        if lock(&self.books).own_lanes {
            for lane in agent.drain.state_mut().take_ready() {
                self.lanes.start(lane);
            }
        }
        *lock(&self.last) = agent.drain.clone();
    }

    fn ports(&self, handle: &Handle, ctx: String) -> DrainPorts {
        let (native_plan, native_threads) = {
            let books = lock(&self.books);
            (!books.app_plan, books.native_threads)
        };
        let host = |scope: &'static str, native_plan: bool| {
            let native = NativePorts::new(Arc::clone(&self.service)).with_plan(native_plan).with_data(Arc::clone(&self.data));
            HostTurnPorts::new(Arc::clone(&self.link), handle.clone(), scope, Some(ctx.clone()), native)
        };
        DrainPorts {
            host: host("drain", native_plan).with_timers(Arc::clone(&self.timers)),
            threads: native_threads.then(|| NativeThreads {
                engine: Arc::clone(&self.threads),
                redaction: Arc::clone(&self.redaction),
                handle: handle.clone(),
                ports: host("threads", true),
                calls: 0,
            }),
        }
    }
}

/// The lock of the agent engine while an operation has it.
type Held = Arc<std::sync::Mutex<Option<OwnedMutexGuard<AgentEngine>>>>;

/// Gives the agent engine and the state of the scheduler to the others while an operation waits.
struct Lease {
    parts: DrainParts,
    handle: Handle,
    held: Held,
    /// The clock of the request, else the sidecar's.
    now: Option<i64>,
}

impl StateLease for Lease {
    fn lend(&mut self, state: &mut DrainState) {
        let agent = lock(&self.held).take();
        if let Some(agent) = agent {
            self.parts.give_back(state, agent);
        }
    }

    /// Without a time limit: the others have the engine only while they work.
    fn regain(&mut self, state: &mut DrainState) {
        let mut agent = self.handle.block_on(Arc::clone(&self.parts.engine).lock_owned());
        std::mem::swap(state, agent.drain.state_mut());
        state.set_now(self.now.unwrap_or_else(now_ms));
        *lock(&self.held) = Some(agent);
    }
}

/// One operation of the scheduler. It has the agent engine until it waits, and the engine has the state again when this
/// is dropped (also after a panic).
struct Operation {
    scheduler: DrainScheduler,
    parts: DrainParts,
    held: Held,
}

impl Operation {
    fn new(parts: DrainParts, handle: &Handle, mut agent: OwnedMutexGuard<AgentEngine>, now: Option<i64>) -> Self {
        let mut state = std::mem::take(agent.drain.state_mut());
        state.set_now(now.unwrap_or_else(now_ms));
        let held = Arc::new(std::sync::Mutex::new(Some(agent)));
        let lease = Lease { parts: parts.clone(), handle: handle.clone(), held: Arc::clone(&held), now };
        Self { scheduler: DrainScheduler::leased(state, Box::new(lease)), parts, held }
    }

    /// The reply of the operation: its outcome and the forks the app runs and reports back (`actions`: `settleStaleTurn`
    /// then `finishSettlingTurn`, `recoverOrphans` then `finishRecovery`).
    fn reply(&mut self, outcome: Outcome, mut ports: DrainPorts) -> Value {
        let actions: Vec<Value> = self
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
        let mut quiet = std::mem::take(&mut ports.host.quiet_failures);
        if let Some(threads) = ports.threads.as_mut() {
            quiet.append(&mut threads.ports.quiet_failures);
            lock(&self.parts.books).native_thread_calls += threads.calls;
        }
        let mut reply = reply_of(outcome, quiet);
        reply.insert("actions".into(), Value::Array(actions));
        Value::Object(reply)
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        let agent = lock(&self.held).take();
        if let Some(agent) = agent {
            self.parts.give_back(self.scheduler.state_mut(), agent);
        }
    }
}

/// The ports of a drain operation. With `nativeThreads`, a `threads.<method>` call of the scheduler runs on the thread
/// lifecycle: its positional arguments get their names ([`port_params`]), its own port calls go to the app with scope
/// `threads`, and its error crosses as the error JSON text, as the app would send it.
pub(super) struct DrainPorts {
    pub(super) host: HostTurnPorts,
    pub(super) threads: Option<NativeThreads>,
}

pub(super) struct NativeThreads {
    /// Locked for each call only (see the module docs of [`super`]).
    pub(super) engine: Arc<Mutex<ThreadsEngine>>,
    pub(super) redaction: RedactionLog,
    pub(super) handle: Handle,
    pub(super) ports: HostTurnPorts,
    pub(super) calls: u64,
}

impl TurnPorts for DrainPorts {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        self.call_waiting(name, args, &mut || {})
    }

    fn call_waiting(&mut self, name: &str, args: &[Value], on_wait: &mut dyn FnMut()) -> PortResult {
        if let Some(threads) = self.threads.as_mut()
            && let Some(method) = name.strip_prefix("threads.")
            && let Some(params) = port_params(method, args)
        {
            threads.calls += 1;
            let NativeThreads { engine: shared, redaction, handle, ports, .. } = threads;
            let engine = handle.block_on(locked(shared, "threads")).map_err(|e| PortError(e.message))?;
            return ThreadPorts::new(ports, shared, engine, on_wait, handle)
                .run(redaction, method, &params)
                .map_err(|error| PortError(error_text(&error)));
        }
        self.host.call_waiting(name, args, on_wait)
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

/// Runs the due timers in their order, each as a `fireTimer` request whose reply goes to the app as an event, with its
/// actions.
pub(super) async fn fire_timers(parts: DrainParts, mut due: mpsc::UnboundedReceiver<Value>) {
    while let Some(handle) = due.recv().await {
        let started = start(parts.clone(), "fireTimer".to_string(), json!({ "handle": handle })).await;
        let link = Arc::clone(&parts.link);
        tokio::spawn(async move {
            let ended = match started {
                Ok(running) => running.await,
                Err(error) => Err(error),
            };
            let payload = match ended {
                Ok(reply) => json!({ "cause": "timer", "reply": reply }),
                Err(error) => json!({ "cause": "timer", "error": error.message }),
            };
            link.notify(DRAIN_CHANGED_EVENT, payload).await;
        });
    }
}

/// Starts the due lanes in their order. A lane runs on its own from the moment it has the engine.
pub(super) async fn start_lanes(parts: DrainParts, mut due: mpsc::UnboundedReceiver<DueLane>) {
    while let Some(DueLane { lane, run }) = due.recv().await {
        let agent = Arc::clone(&parts.engine).lock_owned().await;
        tokio::spawn(run_lane(parts.clone(), agent, lane, run));
    }
}

async fn run_lane(parts: DrainParts, agent: OwnedMutexGuard<AgentEngine>, lane: Lane, run: LaneRun) {
    let (handle, link) = (Handle::current(), Arc::clone(&parts.link));
    let (agent_id, ctx) = (lane.agent_id.clone(), format!("lane-{}", run.id));
    let ended = blocking(move || {
        let mut ports = parts.ports(&handle, ctx);
        let mut operation = Operation::new(parts, &handle, agent, None);
        let outcome = operation.scheduler.run_lane(&mut ports, &lane).map(|()| Value::Null).into();
        operation.reply(outcome, ports)
    })
    .await;
    let payload = match ended {
        Ok(reply) => {
            let tells = reply["status"] != json!("ok")
                || reply.get("quietFailures").is_some()
                || reply["actions"].as_array().is_some_and(|actions| !actions.is_empty());
            tells.then(|| json!({ "cause": "lane", "agentId": agent_id, "reply": reply }))
        }
        Err(error) => Some(json!({ "cause": "lane", "agentId": agent_id, "error": error.message })),
    };
    if let Some(payload) = payload {
        link.notify(DRAIN_CHANGED_EVENT, payload).await;
    }
    drop(run);
}

/// One drain request: the operation at the app's clock (`now`, else the sidecar's), then, without `ownLanes`, the lanes it
/// scheduled (the microtasks of the TS scheduler, `run_scheduled`).
///
/// `init {nativePlan?, nativeThreads?, ownLanes?}` starts a new scheduler (lanes, holds and armed timers go; the counters
/// stay). With `nativePlan: false` the plan ports of all later requests and timers go to the app (recordings whose plan
/// chains a fake answered).
pub(super) async fn request(parts: DrainParts, name: String, p: Value) -> Result<Value, EngineError> {
    start(parts, name, p).await?.await
}

/// A drain request that has the engine now; the future that it gives runs it. The caller that waits only for this keeps
/// the order of its requests, and a request that waits for the app holds back no later one.
pub(super) async fn start(
    parts: DrainParts,
    name: String,
    p: Value,
) -> Result<impl Future<Output = Result<Value, EngineError>> + Send + 'static, EngineError> {
    let agent = locked(&parts.engine, "agent").await?;
    let handle = Handle::current();
    Ok(async move { blocking(move || operation(parts, &handle, agent, &name, &p)).await? })
}

/// The body of a request, on a blocking thread with the agent engine.
fn operation(
    parts: DrainParts,
    handle: &Handle,
    agent: OwnedMutexGuard<AgentEngine>,
    name: &str,
    p: &Value,
) -> Result<Value, EngineError> {
    let (number, own_lanes) = {
        let mut books = lock(&parts.books);
        books.requests += 1;
        if name == "init" {
            books.app_plan = p.get("nativePlan") == Some(&json!(false));
            books.native_threads = p.get("nativeThreads") == Some(&json!(true));
            books.own_lanes = p.get("ownLanes") == Some(&json!(true));
        }
        (books.requests, books.own_lanes)
    };
    let mut ports = parts.ports(handle, ctx_of(p).unwrap_or_else(|| format!("drain-{number}")));
    let mut operation = Operation::new(parts.clone(), handle, agent, i(p, "now").ok());
    let d = &mut operation.scheduler;
    let hold = |h: Option<&'static str>| h.map_or(Value::Null, |h| json!(h));
    let outcome: Outcome = match name {
        "init" => {
            parts.timers.clear_all();
            *d.state_mut() = DrainState::default();
            let mut books = lock(&parts.books);
            books.holds.clear();
            Outcome::Ok(json!({ "nativePlan": !books.app_plan, "nativeThreads": books.native_threads }))
        }
        "mayDrain" => d.may_drain(&mut ports, s(p, "agentId")?).map(Value::Bool).into(),
        "ownChatHold" => d.own_chat_hold(&mut ports, s(p, "agentId")?).map(hold).into(),
        "taskHold" => d.task_hold(&mut ports, s(p, "agentId")?, s(p, "taskId")?).map(hold).into(),
        "channelTurnLimit" => d.channel_turn_limit(&mut ports, s(p, "agentId")?).map(|n| json!(n)).into(),
        "channelTurnFull" => {
            d.channel_turn_full(&mut ports, s(p, "agentId")?, s(p, "channelId")?).map(Value::Bool).into()
        }
        "messagingTurnActive" => d.messaging_turn_active(&mut ports, s(p, "agentId")?).map(Value::Bool).into(),
        "awaitsEndpointReload" => d.awaits_endpoint_reload(&mut ports, s(p, "agentId")?).map(Value::Bool).into(),
        "scheduleDrain" => d
            .schedule_drain(&mut ports, s(p, "agentId")?, p.get("followUsageLimit") == Some(&json!(true)))
            .map(|()| Value::Null)
            .into(),
        "scheduleDrains" => {
            let ids = strings(p, "agentIds");
            d.schedule_drains(&mut ports, &ids.iter().map(String::as_str).collect::<Vec<_>>())
                .map(|()| Value::Null)
                .into()
        }
        "retrySlotWaiters" => d.retry_slot_waiters(&mut ports).map(|()| Value::Null).into(),
        "holdSessionSettings" => {
            let h = d.hold_session_settings(s(p, "agentId")?);
            let mut books = lock(&parts.books);
            books.next_hold += 1;
            let id = books.next_hold;
            books.holds.insert(id, h);
            Outcome::Ok(json!(id))
        }
        "holdsSessionSettings" => Outcome::Ok(Value::Bool(d.holds_session_settings(s(p, "agentId")?))),
        "releaseSessionSettings" => {
            let id = p
                .get("hold")
                .and_then(Value::as_u64)
                .ok_or_else(|| EngineError::invalid("Missing number parameter hold."))?;
            let held = lock(&parts.books).holds.remove(&id);
            match held {
                Some(h) => d.release_session_settings(&mut ports, &h).map(|()| Value::Null).into(),
                None => Outcome::Ok(Value::Null),
            }
        }
        "forgetAgent" => d.forget_agent(&mut ports, s(p, "agentId")?).map(|()| Value::Null).into(),
        "drainAgent" => d.drain_agent(&mut ports, s(p, "agentId")?).map(|()| Value::Null).into(),
        "runScheduled" => Outcome::Ok(Value::Null),
        "finishSettlingTurn" => {
            d.finish_settling_turn(s(p, "turnId")?);
            Outcome::Ok(Value::Null)
        }
        "finishRecovery" => {
            d.finish_recovery(s(p, "agentId")?);
            Outcome::Ok(Value::Null)
        }
        "markRequeuedAtLimit" => {
            d.mark_requeued_at_limit(s(p, "agentId")?);
            Outcome::Ok(Value::Null)
        }
        "drainCalls" => Outcome::Ok(json!(d.drain_calls(s(p, "agentId")?))),
        "startDelivery" => {
            let context = p.get("context").cloned().ok_or_else(|| EngineError::invalid("Missing context."))?;
            d.start_delivery(&mut ports, context, opt_s(p, "planNote").map(str::to_string)).map(|()| Value::Null).into()
        }
        "endPlanContinuation" => {
            d.end_plan_continuation(&mut ports, s(p, "agentId")?, opt_s(p, "taskId")).map(|()| Value::Null).into()
        }
        "fireTimer" => {
            let timer = p.get("handle").cloned().ok_or_else(|| EngineError::invalid("Missing handle."))?;
            // Fired by the app (tests, a clock jump): the armed sleep must not fire it a second time.
            let _ = parts.timers.port(handle, "clear", std::slice::from_ref(&timer));
            lock(&parts.books).timers_fired += 1;
            d.fire_timer(&mut ports, &timer).map(|()| Value::Null).into()
        }
        "settleUnconfirmedStart" => {
            d.settle_unconfirmed_start(&mut ports, s(p, "deliveryId")?).map(|()| Value::Null).into()
        }
        "providerResumed" => d.provider_resumed(&mut ports, s(p, "provider")?).map(|()| Value::Null).into(),
        "modelForTurn" => {
            Outcome::Ok(d.model_for_turn(s(p, "agentId")?, s(p, "turnId")?).map_or(Value::Null, Value::String))
        }
        "hasStartingDeliveries" => Outcome::Ok(Value::Bool(d.has_starting_deliveries(s(p, "provider")?))),
        "stats" => {
            let books = lock(&parts.books);
            Outcome::Ok(json!({
                "requests": books.requests,
                "timersFired": books.timers_fired,
                "timers": parts.timers.len(),
                "holds": books.holds.len(),
                "nativeThreads": books.native_threads,
                "nativeThreadCalls": books.native_thread_calls,
                "ownLanes": books.own_lanes,
                "lanes": lock(&parts.lanes.running).1.len(),
            }))
        }
        other => {
            return Err(EngineError {
                code: METHOD_NOT_FOUND,
                message: format!("No such method: runtime:drain.{other}"),
            });
        }
    };
    let outcome = match outcome {
        Outcome::Ok(result) if !own_lanes => match d.run_scheduled(&mut ports) {
            Ok(()) => Outcome::Ok(result),
            Err(error) => Outcome::from(Err::<Value, _>(error)),
        },
        other => other,
    };
    Ok(operation.reply(outcome, ports))
}
