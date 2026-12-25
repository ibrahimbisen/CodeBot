//! The turn route of the host: `RustTurnRoute` (`src/backend/agent/rust-turn-route.ts`) for an app with no TypeScript
//! turn loop. Every provider event of a turn and every turn operation goes to the Rust turn engine (`runtime:turns.*`,
//! see `codebot_runtime::host_ports::engines`); its port calls come back to the host's `turns` scope.
//!
//! What stays as in TypeScript:
//! - One queue (`#enqueue`): the events and the operations that wait for earlier events run one after another, in the
//!   order they came, on the agent thread ([`TurnRoute::enqueue`]).
//! - The probe: the engine sends the state that the app reads at once (running turns, failed turns, timings, waiting
//!   threads, ...) with each reply, section by section with a number; the route keeps the newest of each section and
//!   answers the sync reads from it ([`TurnRoute::failed_turns`], [`TurnRoute::turn_started_at`], ...).
//! - Finish checks: the engine lists the checks it waits for; the route runs each with the `checkFinish` hook and
//!   reports the end with `turns.finishCheckDone`.
//! - Engine requests that the app starts carry a request id (`n<seq>` for an event, `o<seq>` for an operation); the
//!   route opens the port context of the id with the client of the event ([`crate::ports::AgentPorts::open`]).
//!
//! What has no TypeScript side here: no turn is handed over to a TypeScript loop. A reply `unsupported` (the engine
//! has no such branches now) or a failed engine request is logged as an error, and the route goes on with the next
//! event. The event gate of the TypeScript loop (`TurnEventGate`) is open only around Rust calls of the TypeScript
//! side; with no TypeScript side it never holds, so `afterEarlierEvents(run)` runs `run` when the queue reaches it.
//!
//! Owner: RT-WIRE3.
use crate::host::AgentHost;
use crate::ports::SharedClient;
use codebot_runtime::agent_client::{ContextCompaction, Notification};
use futures_util::FutureExt;
use futures_util::future::{AbortHandle, Abortable};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use tokio::sync::{mpsc, oneshot};

/// The port scope of the turn engine.
pub const SCOPE: &str = "turns";
/// `OWNER_LIMIT`: the most turns the route remembers in each of its bounded lists.
const OWNER_LIMIT: usize = 2048;
/// `INPUT_LIMITS.agents`.
const AGENTS_LIMIT: usize = 100;

type Job = Box<dyn FnOnce(Arc<AgentHost>) -> Pin<Box<dyn Future<Output = ()>>> + Send>;

/// `checkFinish(agentId, input)`: the result of a finish check (an error is logged, and the check reports `null`).
/// The future runs on the agent thread. Work that TypeScript did with Rust text calls inside the event gate must be done
/// before the first `.await` (see the module docs).
pub type CheckFinish =
    Arc<dyn Fn(Arc<AgentHost>, String, Value) -> Pin<Box<dyn Future<Output = Result<Value, String>>>> + Send + Sync>;
/// `hooks.taskForThread(threadId)`: the task of a task thread.
pub type TaskForThread = Arc<dyn Fn(&Arc<AgentHost>, &str) -> Option<String> + Send + Sync>;

/// The causes of `runtime:turns.changed` that the route takes (`TURNS_CHANGED_CAUSES`).
const CHANGED_CAUSES: [&str; 3] = ["timer", "check", "probe"];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}

/// `text(value)`: a string that is not empty.
fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// `turnIdOf(params)`: `params.turnId`, else `params.turn.id`.
pub fn turn_id_of(params: &Value) -> Option<String> {
    text(params.get("turnId")).or_else(|| text(params.get("turn").and_then(|turn| turn.get("id")))).map(str::to_string)
}

/// A set that keeps its insertion order and its newest [`OWNER_LIMIT`] entries (`bounded`).
#[derive(Default)]
struct Bounded {
    order: Map<String, Value>,
}

impl Bounded {
    fn add(&mut self, value: &str) {
        self.order.shift_remove(value);
        self.order.insert(value.to_string(), Value::Null);
        while self.order.len() > OWNER_LIMIT {
            let Some(oldest) = self.order.keys().next().cloned() else { break };
            self.order.shift_remove(&oldest);
        }
    }

    fn has(&self, value: &str) -> bool {
        self.order.contains_key(value)
    }

    fn delete(&mut self, value: &str) {
        self.order.shift_remove(value);
    }

    fn clear(&mut self) {
        self.order.clear();
    }
}

/// The sections of the engine's probe that the route keeps.
#[derive(Default)]
struct Probe {
    running: Map<String, Value>,
    completing: HashSet<String>,
    ended: HashSet<String>,
    /// Deliveries whose next run answers an empty teammate-result turn (`runsAgainAfterEmptyAnswer`).
    empty_answers: HashSet<String>,
    /// agent → its failed turn, in the order of the engine's `Map`.
    failed: Map<String, Value>,
    last_event_at: HashMap<String, f64>,
    waiting: Map<String, Value>,
    timings: Map<String, Value>,
    states: Map<String, Value>,
    subagents: Vec<Value>,
    processes: Vec<Value>,
    codex_children: Map<String, Value>,
    codex_child_turns: Map<String, Value>,
    checks: HashSet<String>,
    quiet_channel: HashSet<String>,
    channel_notes: Map<String, Value>,
}

impl Probe {
    /// A turn that waits for its finish check is not over yet.
    fn is_over(&self, turn_id: &str) -> bool {
        self.ended.contains(turn_id) && !self.completing.contains(turn_id) && !self.running.contains_key(turn_id)
    }
}

/// A finish check that runs now.
struct RunningCheck {
    id: u64,
    task: AbortHandle,
}

impl RouteState {
    /// `#isRust(turnId)`: a turn that the engine runs or ran.
    fn is_rust(&self, turn_id: &str) -> bool {
        self.rust_turns.has(turn_id) || self.probe.running.contains_key(turn_id)
    }

    /// `owns()` of `interruptTurnsOf`: the client runs a turn, waits for background work, or runs a Codex child turn.
    fn owns(&self, client_id: &str) -> bool {
        let of_client = |value: &Value| value.get("clientId").and_then(Value::as_str) == Some(client_id);
        self.probe.running.values().any(of_client)
            || self.probe.waiting.values().any(of_client)
            || self.probe.codex_child_turns.values().any(of_client)
    }

    /// The client of a running turn (`#clients.get(#running[turnId]?.clientId)`).
    fn client_id_of_turn(&self, turn_id: &str) -> Option<String> {
        self.probe.running.get(turn_id)?.get("clientId")?.as_str().map(str::to_string)
    }
}

#[derive(Default)]
struct RouteState {
    probe: Probe,
    section_seq: HashMap<String, u64>,
    /// `#rustTurns`: the turns the engine started (only for the log line of a turn's start).
    rust_turns: Bounded,
    /// `#starting`: `turn/started` events not yet routed, with the time they came.
    starting: Map<String, Value>,
    /// `#queuedFrom`: queued events per client.
    queued_from: HashMap<usize, usize>,
    /// `#queuedStarts`: queued `turn/started` events per turn.
    queued_starts: HashMap<String, usize>,
    kept_answers: Bounded,
    running_checks: HashMap<String, RunningCheck>,
    handed_over: Map<String, Value>,
    next_check: u64,
}

/// The turn route of one host.
#[derive(Default)]
pub struct TurnRoute {
    state: Mutex<RouteState>,
    jobs: OnceLock<mpsc::UnboundedSender<Job>>,
    seq: AtomicU64,
    check_finish: OnceLock<CheckFinish>,
    task_for_thread: OnceLock<TaskForThread>,
    /// `(agent, task)` of each thread that runs a turn or waits for background work.
    working_tasks: Mutex<HashSet<(String, String)>>,
    /// The service's scope is closed (the end of `stop()`): no event or operation runs any more.
    closed: std::sync::atomic::AtomicBool,
}

fn client_key(client: &SharedClient) -> usize {
    Arc::as_ptr(client).cast::<()>() as usize
}

fn count_up<K: std::hash::Hash + Eq>(counts: &mut HashMap<K, usize>, key: K) {
    *counts.entry(key).or_default() += 1;
}

fn count_down<K: std::hash::Hash + Eq>(counts: &mut HashMap<K, usize>, key: &K) {
    if let Some(count) = counts.get_mut(key) {
        *count -= 1;
        if *count == 0 {
            counts.remove(key);
        }
    }
}

/// The `contextCompaction` of a client, as the engine reads it.
fn compaction_name(compaction: Option<ContextCompaction>) -> Value {
    match compaction {
        None => Value::Null,
        Some(ContextCompaction::Events) => json!("events"),
        Some(ContextCompaction::Request) => json!("request"),
        Some(ContextCompaction::Native) => json!("native"),
        Some(ContextCompaction::Handoff) => json!("handoff"),
        Some(ContextCompaction::Unsupported) => json!("unsupported"),
    }
}

impl TurnRoute {
    fn state(&self) -> MutexGuard<'_, RouteState> {
        lock(&self.state)
    }

    /// Sets the `checkFinish` hook (at the host setup, before the engine starts): the engine then waits for finish
    /// checks (`hasCheckFinish`).
    pub fn set_check_finish(&self, check: CheckFinish) {
        if self.check_finish.set(check).is_err() {
            tracing::warn!("The finish check of the turn route was already set.");
        }
    }

    /// The `checkFinish` hook, when the finish check is on.
    pub fn check_finish(&self) -> Option<CheckFinish> {
        self.check_finish.get().cloned()
    }

    /// Sets the `hooks.taskForThread` hook (the tasks part).
    pub fn set_task_for_thread(&self, hook: TaskForThread) {
        if self.task_for_thread.set(hook).is_err() {
            tracing::warn!("The task hook of the turn route was already set.");
        }
    }

    /// Starts the queue on the agent thread; its first job starts the engine (`turns.init`), as the TypeScript route
    /// queues its events after `init`. Call it after every part has set its hooks and its `turns` ports.
    pub fn start(&self, host: &Arc<AgentHost>) {
        let (jobs, mut queue) = mpsc::unbounded_channel::<Job>();
        if self.jobs.set(jobs).is_err() {
            return;
        }
        // The queue holds no host while it waits: the host owns the queue's sender, so its drop ends the queue.
        host.spawn(move |host| {
            let weak = Arc::downgrade(&host);
            drop(host);
            async move {
                while let Some(job) = queue.recv().await {
                    let Some(host) = weak.upgrade() else { break };
                    // `#enqueue`: a failed job is logged, and the next job runs.
                    if std::panic::AssertUnwindSafe(job(host)).catch_unwind().await.is_err() {
                        tracing::error!("A turn event failed.");
                    }
                }
            }
        });
        self.push(host, |host| async move {
            let route = host.turns();
            let params = json!({
                "home": host.home().display().to_string(),
                "hasCheckFinish": route.check_finish.get().is_some(),
                "hasStepDetail": host.ports().answered(SCOPE).iter().any(|name| name == "hooks.recordStepDetail"),
            });
            match engine(&host, "init", params).await {
                Ok(reply) if reply.get("status") == Some(&json!("ok")) => {
                    tracing::info!("The Rust turn engine runs new turns.");
                }
                Ok(reply) => tracing::error!(%reply, "The Rust turn engine did not start."),
                Err(message) => tracing::error!(message, "The Rust turn engine did not start."),
            }
        });
    }

    /// `#enqueue(work)` with no result: runs `work` after every earlier job, on the agent thread.
    pub fn push<F, Fut>(&self, host: &Arc<AgentHost>, work: F)
    where
        F: FnOnce(Arc<AgentHost>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + 'static,
    {
        if self.closed.load(Ordering::SeqCst) {
            tracing::debug!("A turn job came after the service closed.");
            return;
        }
        let job: Job = Box::new(move |host| Box::pin(work(host)));
        let sent = self.jobs.get().is_some_and(|jobs| jobs.send(job).is_ok());
        if !sent {
            tracing::error!(stopping = host.is_stopping(), "The turn queue is not running.");
        }
    }

    /// `#enqueue(work)`: runs `work` after every earlier job, on the agent thread, and gives its result.
    pub fn enqueue<T, F, Fut>(&self, host: &Arc<AgentHost>, work: F) -> oneshot::Receiver<T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<AgentHost>) -> Fut + Send + 'static,
        Fut: Future<Output = T> + 'static,
    {
        let (answer, result) = oneshot::channel();
        self.push(host, move |host| async move {
            let _ = answer.send(work(host).await);
        });
        result
    }

    fn next_ctx(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.seq.fetch_add(1, Ordering::SeqCst) + 1)
    }

    // ---- events ----

    /// `handleNotification(notification, source)`: the event is routed after every earlier one; the future ends when it
    /// was handled.
    pub fn handle_notification(
        &self,
        host: &Arc<AgentHost>,
        notification: Notification,
        client: SharedClient,
    ) -> oneshot::Receiver<()> {
        let starting = self.note_start(host, &notification);
        let queued_start =
            if notification.method == "turn/started" { turn_id_of(&notification.params) } else { None };
        {
            let mut state = self.state();
            count_up(&mut state.queued_from, client_key(&client));
            if let Some(turn) = &queued_start {
                count_up(&mut state.queued_starts, turn.clone());
            }
        }
        self.enqueue(host, move |host| async move {
            let route = host.turns();
            route.route(&host, notification, Some(client.clone())).await;
            let mut state = route.state();
            if let Some(turn) = &starting {
                state.starting.shift_remove(turn);
            }
            count_down(&mut state.queued_from, &client_key(&client));
            if let Some(turn) = &queued_start {
                count_down(&mut state.queued_starts, turn);
            }
        })
    }

    /// `handleStreamingDelta(notification)`.
    pub fn handle_streaming_delta(&self, host: &Arc<AgentHost>, notification: Notification) {
        self.push(host, move |host| async move { host.turns().route(&host, notification, None).await });
    }

    /// `afterEarlierEvents(run)`: `run` runs when every earlier event was handled.
    pub fn after_earlier_events(&self, host: &Arc<AgentHost>, run: impl FnOnce(Arc<AgentHost>) + Send + 'static) {
        self.push(host, move |host| async move { run(host) });
    }

    /// `#noteStart(notification)`: the start time of a `turn/started` event of a known thread, until it is routed.
    fn note_start(&self, host: &Arc<AgentHost>, notification: &Notification) -> Option<String> {
        if notification.method != "turn/started" {
            return None;
        }
        let thread_id = text(notification.params.get("threadId"))?.to_string();
        let turn_id = text(notification.params.get("turn").and_then(|turn| turn.get("id")))?.to_string();
        if self.state().starting.contains_key(&turn_id) {
            return None;
        }
        let known = host
            .conversation()
            .with(host, |runtime| runtime.registry.agent_for_thread(&thread_id).is_some())
            .unwrap_or(false);
        let compacting = host.compaction().runner().is_some_and(|runner| runner.requested(&thread_id));
        if !known || compacting {
            return None;
        }
        let mut state = self.state();
        state.starting.insert(turn_id.clone(), json!(now_ms()));
        while state.starting.len() > OWNER_LIMIT {
            let Some(oldest) = state.starting.keys().next().cloned() else { break };
            state.starting.shift_remove(&oldest);
        }
        Some(turn_id)
    }

    /// `#route(notification, client)`.
    async fn route(&self, host: &Arc<AgentHost>, notification: Notification, client: Option<SharedClient>) {
        let ctx = self.next_ctx("n");
        host.ports().open(SCOPE, &ctx, client.clone());
        let body = json!({ "method": notification.method, "params": notification.params });
        let reply = match &client {
            Some(client) => {
                let source = self.source(host, client);
                engine(host, "handleNotification", json!({ "ctx": ctx, "notification": body, "source": source, "now": now_ms() }))
                    .await
            }
            None => engine(host, "handleStreamingDelta", json!({ "ctx": ctx, "notification": body, "now": now_ms() })).await,
        };
        host.ports().close(SCOPE, &ctx);
        let reply = match reply {
            Ok(reply) => reply,
            Err(message) => {
                if std::env::var_os("CODEBOT_PORT_TRACE").is_some() {
                    eprintln!("turn engine {}: failed {message}", notification.method);
                }
                tracing::error!(method = %notification.method, message, "The Rust turn engine failed an event.");
                return;
            }
        };
        let turn_id = turn_id_of(&notification.params);
        if reply.get("status") == Some(&json!("unsupported")) {
            self.unsupported(&reply, &notification.method, &["states"]);
            if let Some(turn) = &turn_id {
                let mut state = self.state();
                state.probe.running.shift_remove(turn);
                state.probe.states.shift_remove(turn);
            }
            return;
        }
        self.take(host, &reply, &notification.method);
        if let Some(turn) = turn_id
            && notification.method == "turn/started"
        {
            let mut state = self.state();
            if state.probe.running.contains_key(&turn) && !state.rust_turns.has(&turn) {
                state.rust_turns.add(&turn);
                tracing::info!(turn_id = %turn, "A turn runs on the Rust turn engine.");
            }
        }
    }

    /// A reply `unsupported`: with no TypeScript loop to take the work, it is an error. Its probe is kept without the
    /// sections the TypeScript route drops.
    fn unsupported(&self, reply: &Value, what: &str, dropped: &[&str]) {
        let reason = reply.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
        if std::env::var_os("CODEBOT_PORT_TRACE").is_some() {
            eprintln!("turn engine {what}: unsupported {reason}");
        }
        tracing::error!(what, reason, "The Rust turn engine has no branch for this work, and the app has no other turn loop.");
        let mut state = self.state();
        let count = state.handed_over.get(&reason).and_then(Value::as_u64).unwrap_or(0) + 1;
        state.handed_over.insert(reason, json!(count));
        drop(state);
        let mut kept = reply.clone();
        if let Some(probe) = kept.get_mut("probe").and_then(Value::as_object_mut) {
            for section in dropped {
                probe.shift_remove(*section);
            }
        }
        self.take_probe(&kept);
    }

    /// `#source(client)`.
    fn source(&self, host: &Arc<AgentHost>, client: &SharedClient) -> Value {
        let guard = lock(client);
        let capabilities = guard.capabilities().clone();
        let members = guard.members();
        drop(guard);
        let id = host.ports().encode_client(client, &capabilities.provider, false)["$client"].clone();
        json!({
            "id": id,
            "provider": capabilities.provider,
            "contextCompaction": compaction_name(capabilities.context_compaction),
            "compactsOnDemand": capabilities.compacts_on_demand,
            "compactsItself": capabilities.compacts_itself,
            "modelAddressVariable": capabilities.model_address_variable,
            "hasContextWindow": members.context_window,
            "wakesAfterBackgroundWork": members.wakes_after_background_work,
            "wakesAfterLostWork": members.wake_after_lost_work,
        })
    }

    // ---- replies ----

    /// `#take(reply, what)`: the probe, the finish checks to start, and the logs.
    fn take(&self, host: &Arc<AgentHost>, reply: &Value, what: &str) {
        if std::env::var_os("CODEBOT_PORT_TRACE").is_some() {
            let status = reply.get("status").cloned().unwrap_or(Value::Null);
            let message = reply.get("message").cloned().unwrap_or(Value::Null);
            let failures = reply.get("quietFailures").cloned().unwrap_or(Value::Null);
            eprintln!("turn engine {what}: status {status} message {message} quiet failures {failures}");
        }
        let ended = self.take_probe(reply);
        if !ended.is_empty() {
            crate::conversation::leave_ended_turns(host, &ended);
        }
        if ["running", "waiting"].iter().any(|section| reply["probe"].get(section).is_some()) {
            self.note_working_tasks(host);
        }
        if let Some(checks) = reply.get("checks").and_then(Value::as_array) {
            for check in checks {
                self.start_check(host, check);
            }
        }
        if let Some(failures) = reply.get("quietFailures").and_then(Value::as_array) {
            for failure in failures {
                tracing::warn!(what, %failure, "A port call of the Rust turn loop failed.");
            }
        }
        if reply.get("status") == Some(&json!("failed")) {
            let message = reply.get("message").cloned().unwrap_or(Value::Null);
            tracing::warn!(what, %message, "The Rust turn loop failed an operation.");
        }
    }

    /// The probe part of `#take`: each section that is newer than the one kept. It gives the turns that are over with
    /// this probe: a turn that waits for its finish check is not over yet.
    fn take_probe(&self, reply: &Value) -> Vec<String> {
        let Some(probe) = reply.get("probe").and_then(Value::as_object) else { return Vec::new() };
        let seq = reply.get("probeSeq").and_then(Value::as_u64);
        let mut state = self.state();
        let ends = ["ended", "completing"].iter().any(|section| probe.contains_key(*section));
        let before = ends.then(|| (state.probe.ended.clone(), state.probe.completing.clone()));
        let fresh = |state: &mut RouteState, section: &str| -> Option<Value> {
            let value = probe.get(section)?;
            if let Some(seq) = seq {
                if state.section_seq.get(section).copied().unwrap_or(0) > seq {
                    return None;
                }
                state.section_seq.insert(section.to_string(), seq);
            }
            (!value.is_null()).then(|| value.clone())
        };
        let strings = |value: &Value| -> HashSet<String> {
            value.as_array().map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
        };
        let object = |value: Value| match value {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        let list = |value: Value| match value {
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        if let Some(value) = fresh(&mut state, "running") {
            state.probe.running = object(value);
        }
        if let Some(value) = fresh(&mut state, "completing") {
            state.probe.completing = strings(&value);
        }
        if let Some(value) = fresh(&mut state, "ended") {
            state.probe.ended = strings(&value);
        }
        if let Some(value) = fresh(&mut state, "emptyAnswers") {
            state.probe.empty_answers = strings(&value);
        }
        if let Some(value) = fresh(&mut state, "failed") {
            let mut failed = Map::new();
            for entry in list(value) {
                if let (Some(agent), Some(turn)) = (entry.get(0).and_then(Value::as_str), entry.get(1)) {
                    failed.insert(agent.to_string(), turn.clone());
                }
            }
            state.probe.failed = failed;
        }
        if let Some(value) = fresh(&mut state, "lastEventAt") {
            state.probe.last_event_at =
                object(value).into_iter().filter_map(|(agent, at)| at.as_f64().map(|at| (agent, at))).collect();
        }
        if let Some(value) = fresh(&mut state, "waiting") {
            state.probe.waiting = object(value);
        }
        if let Some(value) = fresh(&mut state, "timings") {
            state.probe.timings = object(value);
        }
        if let Some(value) = fresh(&mut state, "states") {
            state.probe.states = object(value);
        }
        if let Some(value) = fresh(&mut state, "subagents") {
            state.probe.subagents = list(value);
        }
        if let Some(value) = fresh(&mut state, "processes") {
            state.probe.processes = list(value);
        }
        if let Some(value) = fresh(&mut state, "codexChildren") {
            state.probe.codex_children = object(value);
        }
        if let Some(value) = fresh(&mut state, "codexChildTurns") {
            state.probe.codex_child_turns = object(value);
        }
        if let Some(value) = fresh(&mut state, "quietChannel") {
            state.probe.quiet_channel = strings(&value);
        }
        if let Some(value) = fresh(&mut state, "channelNotes") {
            state.probe.channel_notes = object(value);
        }
        if let Some(value) = fresh(&mut state, "checks") {
            state.probe.checks = strings(&value);
            let gone: Vec<String> =
                state.running_checks.keys().filter(|turn| !state.probe.checks.contains(*turn)).cloned().collect();
            for turn in gone {
                if let Some(running) = state.running_checks.remove(&turn) {
                    running.task.abort();
                }
            }
        }
        let Some((ended, completing)) = before else { return Vec::new() };
        let was_over = |turn: &str| ended.contains(turn) && !completing.contains(turn);
        state.probe.ended.iter().filter(|turn| state.probe.is_over(turn) && !was_over(turn)).cloned().collect()
    }

    // ---- finish checks ----

    /// `#startCheck(check)`: runs `checkFinish(agentId, input)` and reports its end (a failed check reports `null`).
    fn start_check(&self, host: &Arc<AgentHost>, check: &Value) {
        let Some(turn_id) = check.get("turnId").and_then(Value::as_str).map(str::to_string) else { return };
        let agent_id = check.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
        let input = check.get("input").cloned().unwrap_or(Value::Null);
        if let Some(earlier) = self.state().running_checks.remove(&turn_id) {
            earlier.task.abort();
        }
        let Some(run) = self.check_finish.get().cloned() else {
            self.finish_check(host, turn_id, Value::Null);
            return;
        };
        let (task, registration) = AbortHandle::new_pair();
        let id = {
            let mut state = self.state();
            state.next_check += 1;
            let id = state.next_check;
            state.running_checks.insert(turn_id.clone(), RunningCheck { id, task });
            id
        };
        host.spawn(move |host| async move {
            let check = Abortable::new(run(Arc::clone(&host), agent_id, input), registration);
            // An aborted check (a newer check of the turn, or a probe without it) reports nothing.
            let Ok(result) = check.await else { return };
            let result = result.unwrap_or_else(|error| {
                tracing::warn!(error, "The finish check of a turn failed.");
                Value::Null
            });
            let route = host.turns();
            let current = {
                let mut state = route.state();
                let current = state.running_checks.get(&turn_id).is_some_and(|running| running.id == id);
                if current {
                    state.running_checks.remove(&turn_id);
                }
                current
            };
            if current {
                route.finish_check(&host, turn_id, result);
            }
        });
    }

    /// `#finishCheck(turnId, result)`.
    fn finish_check(&self, host: &Arc<AgentHost>, turn_id: String, result: Value) {
        self.push(host, move |host| async move {
            let route = host.turns();
            if !route.state().probe.checks.contains(&turn_id) {
                return;
            }
            route
                .operation(&host, "finishCheckDone", None, move |ctx| {
                    json!({ "ctx": ctx, "turnId": turn_id, "result": result, "now": now_ms() })
                })
                .await;
        });
    }

    // ---- engine operations ----

    /// `#engineOperation(what, client, send)`: one engine request with its own port context. False when it failed.
    async fn operation(
        &self,
        host: &Arc<AgentHost>,
        name: &str,
        client: Option<SharedClient>,
        params: impl FnOnce(&str) -> Value,
    ) -> Option<Value> {
        let ctx = self.next_ctx("o");
        host.ports().open(SCOPE, &ctx, client);
        let reply = engine(host, name, params(&ctx)).await;
        host.ports().close(SCOPE, &ctx);
        let reply = match reply {
            Ok(reply) => reply,
            Err(message) => {
                tracing::error!(what = name, message, "The Rust turn engine failed an operation.");
                return None;
            }
        };
        if reply.get("status") == Some(&json!("unsupported")) {
            self.unsupported(&reply, name, &["states", "running"]);
            return None;
        }
        self.take(host, &reply, name);
        Some(reply)
    }

    /// `#tell(work)`: an engine request that nothing waits for (not queued).
    fn tell(&self, host: &Arc<AgentHost>, name: &'static str, params: Value) {
        host.spawn(move |host| async move {
            match engine(&host, name, params).await {
                Ok(reply) => host.turns().take(&host, &reply, "call"),
                Err(message) => tracing::warn!(name, message, "A Rust turn call failed."),
            }
        });
    }

    /// `#turnOperation(turnId, what, ts, send)`: an operation of a turn, after the earlier events; `Err` with the
    /// engine's message when it failed the operation.
    ///
    /// TypeScript gives the turn to its own loop when a port call is being answered (`servingHostCalls > 0`), because
    /// the request of that port may be one of the earlier events. With no other loop, the operation waits for the
    /// earlier events, unless the caller itself is a port answer ([`crate::ports::answering`]): then it fails.
    async fn turn_operation(
        &self,
        host: &Arc<AgentHost>,
        turn_id: &str,
        name: &'static str,
        params: impl FnOnce(&str) -> Value + Send + 'static,
    ) -> Result<Value, String> {
        if crate::ports::answering().is_some() {
            tracing::warn!(what = name, turn_id, "A port answer asked for a turn operation, which cannot wait for it.");
            return Err(format!("The turn {turn_id} is busy. Try again when its current step has ended."));
        }
        let turn = turn_id.to_string();
        let done = self.enqueue(host, move |host| async move {
            let route = host.turns();
            let client_id = route.state().client_id_of_turn(&turn);
            let client = client_id.and_then(|id| host.ports().client_of_id(&id));
            route.operation(&host, name, client, params).await
        });
        match done.await {
            Ok(Some(reply)) if reply.get("status") == Some(&json!("ok")) => Ok(reply.get("result").cloned().unwrap_or(Value::Null)),
            Ok(Some(reply)) if reply.get("status") == Some(&json!("failed")) => {
                Err(reply.get("message").and_then(Value::as_str).unwrap_or_default().to_string())
            }
            Ok(Some(_)) => Ok(Value::Null),
            Ok(None) => Err(format!("The turn engine could not do the {name} operation for the turn {turn_id}.")),
            Err(_) => Err("The turn queue stopped.".to_string()),
        }
    }

    /// `requestNoUpdate(agentId, threadId, turnId, channelRun)`: `"quiet" | "shown" | "unanswered" | null`.
    pub async fn request_no_update(
        &self,
        host: &Arc<AgentHost>,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        channel_run: bool,
    ) -> Result<Value, String> {
        let (agent, thread, turn) = (agent_id.to_string(), thread_id.to_string(), turn_id.to_string());
        self.turn_operation(host, turn_id, "requestNoUpdate", move |ctx| {
            json!({ "ctx": ctx, "agentId": agent, "threadId": thread, "turnId": turn, "channelRun": channel_run, "now": now_ms() })
        })
        .await
    }

    /// `reportRoutineFailure(agentId, turnId, reason, channelRun)`.
    pub async fn report_routine_failure(
        &self,
        host: &Arc<AgentHost>,
        agent_id: &str,
        turn_id: &str,
        reason: &str,
        channel_run: bool,
    ) -> Result<bool, String> {
        let (agent, turn, reason) = (agent_id.to_string(), turn_id.to_string(), reason.to_string());
        self.turn_operation(host, turn_id, "reportRoutineFailure", move |ctx| {
            json!({ "ctx": ctx, "agentId": agent, "turnId": turn, "reason": reason, "channelRun": channel_run })
        })
        .await
        .map(|result| result.as_bool().unwrap_or(false))
    }

    /// `interruptTurnsOf(client, {keepRecoverable})`: the engine interrupts the turns of the client, after the earlier
    /// events. While a port call of a turn request is being answered, the caller does not wait (the request of that port
    /// may be one of the earlier events), as in TypeScript.
    pub async fn interrupt_turns_of(&self, host: &Arc<AgentHost>, client: SharedClient, keep_recoverable: bool) {
        let provider = lock(&client).capabilities().provider.clone();
        let encoded = host.ports().encode_client(&client, &provider, false);
        let client_id = encoded["$client"].as_str().unwrap_or_default().to_string();
        let queued = self.state().queued_from.contains_key(&client_key(&client));
        if !queued && !self.state().owns(&client_id) {
            return;
        }
        let work = self.enqueue(host, move |host| async move {
            let route = host.turns();
            // A client with queued events is checked when its turn in the queue comes.
            if queued && !route.state().owns(&client_id) {
                return;
            }
            route
                .operation(&host, "interruptTurnsOf", Some(client), move |ctx| {
                    json!({ "ctx": ctx, "clientId": client_id, "keepRecoverable": keep_recoverable, "now": now_ms() })
                })
                .await;
        });
        if host.ports().serving(SCOPE) == 0 {
            let _ = work.await;
        }
    }

    /// `settleOrphanedTurn(agentId, threadId, turnId, terminal)`: `terminal` is `failed` or `interrupted`. The engine
    /// settles every turn (TypeScript settles a turn that the engine does not know on its own loop; here the engine is
    /// the only loop). While a port call of a turn request is being answered, the caller does not wait.
    pub async fn settle_orphaned_turn(
        &self,
        host: &Arc<AgentHost>,
        agent_id: &str,
        thread_id: Option<&str>,
        turn_id: &str,
        terminal: &'static str,
    ) {
        let (agent, thread, turn) = (agent_id.to_string(), thread_id.map(str::to_string), turn_id.to_string());
        // A turn whose start is still queued gets its client when the queue comes to it.
        let early = {
            let state = self.state();
            (!state.queued_starts.contains_key(turn_id)).then(|| state.client_id_of_turn(turn_id))
        };
        let work = self.enqueue(host, move |host| async move {
            let route = host.turns();
            let client_id = early.unwrap_or_else(|| route.state().client_id_of_turn(&turn));
            let client = client_id.and_then(|id| host.ports().client_of_id(&id));
            route
                .operation(&host, "settleOrphanedTurn", client, move |ctx| {
                    json!({ "ctx": ctx, "agentId": agent, "threadId": thread, "turnId": turn, "terminal": terminal, "now": now_ms() })
                })
                .await;
        });
        if host.ports().serving(SCOPE) == 0 {
            let _ = work.await;
        }
    }

    /// `continuesAfterProviderExit(agentId, turnId, deliveryIds)`: the engine's answer (`false` when it failed).
    pub async fn continues_after_provider_exit(
        &self,
        host: &Arc<AgentHost>,
        agent_id: &str,
        turn_id: &str,
        delivery_ids: &[String],
    ) -> bool {
        let (agent, turn, deliveries) = (agent_id.to_string(), turn_id.to_string(), delivery_ids.to_vec());
        self.operation(host, "continuesAfterProviderExit", None, move |ctx| {
            json!({ "ctx": ctx, "agentId": agent, "turnId": turn, "deliveryIds": deliveries })
        })
        .await
        .and_then(|reply| reply.get("result").and_then(Value::as_bool))
        .unwrap_or(false)
    }

    /// `dispose()`: the engine disposes its turns after the earlier events (with no request context, as in
    /// TypeScript); the route forgets the engine's state.
    pub async fn dispose(&self, host: &Arc<AgentHost>) {
        let work = self.enqueue(host, |host| async move {
            match engine(&host, "dispose", json!({ "ctx": "" })).await {
                Ok(reply) => host.turns().take(&host, &reply, "dispose"),
                Err(message) => tracing::error!(what = "dispose", message, "The Rust turn engine failed an operation."),
            }
        });
        let _ = work.await;
        lock(&self.working_tasks).clear();
        let mut state = self.state();
        state.probe = Probe::default();
        state.kept_answers.clear();
        state.section_seq.clear();
        for running in state.running_checks.values() {
            running.task.abort();
        }
        state.running_checks.clear();
        state.rust_turns.clear();
    }

    /// `close()` and the close of the service's scope: the finish checks stop, and no later event or operation runs.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let mut state = self.state();
        for running in state.running_checks.values() {
            running.task.abort();
        }
        state.running_checks.clear();
    }

    // ---- what the app tells the engine ----

    /// `deliveriesStarting(deliveryIds, {pickedAt, providerStartMs})`.
    pub fn deliveries_starting(&self, host: &Arc<AgentHost>, delivery_ids: &[String], picked_at: i64, provider_start_ms: Option<i64>) {
        self.tell(
            host,
            "deliveriesStarting",
            json!({ "deliveryIds": delivery_ids, "pickedAt": picked_at, "providerStartMs": provider_start_ms }),
        );
    }

    /// `startedTask(turnId)`.
    pub fn started_task(&self, host: &Arc<AgentHost>, turn_id: &str) {
        self.tell(host, "startedTask", json!({ "turnId": turn_id }));
    }

    /// `trackItem(itemId, turnId)`.
    pub fn track_item(&self, host: &Arc<AgentHost>, item_id: &str, turn_id: &str) {
        self.tell(host, "trackItem", json!({ "itemId": item_id, "turnId": turn_id }));
    }

    /// `forgetEnded(turnId)`.
    pub fn forget_ended(&self, host: &Arc<AgentHost>, turn_id: &str) {
        self.state().probe.ended.remove(turn_id);
        self.tell(host, "forgetEnded", json!({ "turnId": turn_id }));
    }

    /// `markFailedTurn(agentId, turnId)`.
    pub fn mark_failed_turn(&self, host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) {
        self.state().probe.failed.insert(agent_id.to_string(), json!(turn_id));
        self.tell(host, "markFailedTurn", json!({ "ctx": "", "agentId": agent_id, "turnId": turn_id }));
    }

    /// `acknowledgeFailedTurn(agentId, turnId)`.
    pub fn acknowledge_failed_turn(&self, host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) {
        let known = {
            let mut state = self.state();
            let known = state.probe.failed.get(agent_id).and_then(Value::as_str) == Some(turn_id);
            if known {
                state.probe.failed.shift_remove(agent_id);
            }
            known
        };
        if known {
            self.tell(host, "acknowledgeFailedTurn", json!({ "ctx": "", "agentId": agent_id, "turnId": turn_id }));
        }
    }

    /// `forgetAgent(agentId)`.
    pub fn forget_agent(&self, host: &Arc<AgentHost>, agent_id: &str) {
        {
            let mut state = self.state();
            state.probe.failed.shift_remove(agent_id);
            state.probe.last_event_at.remove(agent_id);
        }
        self.tell(host, "forgetAgent", json!({ "ctx": "", "agentId": agent_id }));
    }

    /// `takeTurnTiming(turnId)`: the timing of a turn, once.
    pub fn take_turn_timing(&self, host: &Arc<AgentHost>, turn_id: &str) -> Option<Value> {
        let timing = self.state().probe.timings.shift_remove(turn_id)?;
        self.tell(host, "takeTurnTiming", json!({ "turnId": turn_id }));
        Some(timing)
    }

    /// `keepChannelTurnAnswers(turnId)`.
    pub fn keep_channel_turn_answers(&self, host: &Arc<AgentHost>, turn_id: &str) {
        {
            let mut state = self.state();
            if !state.is_rust(turn_id) && !state.probe.quiet_channel.contains(turn_id) {
                return;
            }
            state.kept_answers.add(turn_id);
        }
        let turn = turn_id.to_string();
        self.push(host, move |host| async move {
            let route = host.turns();
            match engine(&host, "keepChannelTurnAnswers", json!({ "turnId": turn })).await {
                Ok(reply) => route.take(&host, &reply, "keepChannelTurnAnswers"),
                Err(message) => tracing::warn!(message, "A Rust turn call failed."),
            }
            route.state().kept_answers.delete(&turn);
        });
    }

    // ---- what the app reads at once ----

    /// `failedTurns()`: agent and failed turn, in order.
    pub fn failed_turns(&self) -> Vec<(String, String)> {
        let state = self.state();
        state.probe.failed.iter().filter_map(|(agent, turn)| turn.as_str().map(|turn| (agent.clone(), turn.to_string()))).collect()
    }

    /// `turnStartedAt(turnId)`.
    pub fn turn_started_at(&self, turn_id: &str) -> Option<f64> {
        let state = self.state();
        state
            .probe
            .running
            .get(turn_id)
            .and_then(|running| running.get("startedAt"))
            .and_then(Value::as_f64)
            .or_else(|| state.starting.get(turn_id).and_then(Value::as_f64))
    }

    pub fn working_agent_ids(&self) -> HashSet<String> {
        let state = self.state();
        let agents = state.probe.running.values().filter_map(|running| running.get("agentId").and_then(Value::as_str));
        agents.map(str::to_string).collect()
    }

    /// The agents with background work after their turn ended: a thread that waits for background subagents, background
    /// commands or a wait that wakes the agent (also a routine thread and the thread of a member's or guest's agent),
    /// and a Codex subagent that still runs a turn. A restart of the app stops this work, as it stops a running turn.
    pub fn background_agent_ids(&self) -> HashSet<String> {
        let state = self.state();
        let agent = |work: &Value| work.get("agentId").and_then(Value::as_str).map(str::to_string);
        let mut agents: HashSet<String> = state.probe.waiting.values().filter_map(agent).collect();
        for thread in state.probe.codex_child_turns.keys() {
            agents.extend(state.probe.codex_children.get(thread).and_then(agent));
        }
        agents
    }

    /// Whether a thread has background work after its turn ended ([`Self::background_agent_ids`]; a Codex subagent
    /// turn counts also when its parent is not known).
    pub fn has_background_work(&self) -> bool {
        let state = self.state();
        !state.probe.waiting.is_empty() || !state.probe.codex_child_turns.is_empty()
    }

    /// `earliestRunningTurnStartedAt()`.
    pub fn earliest_running_turn_started_at(&self) -> Option<f64> {
        let state = self.state();
        state.probe.running.values().filter_map(|running| running.get("startedAt").and_then(Value::as_f64)).reduce(f64::min)
    }

    /// `lastEventAt(agentId)`.
    pub fn last_event_at(&self, agent_id: &str) -> Option<f64> {
        self.state().probe.last_event_at.get(agent_id).copied()
    }

    /// `hasEnded(turnId)`.
    pub fn has_ended(&self, turn_id: &str) -> bool {
        self.state().probe.ended.contains(turn_id)
    }

    /// The turn ended and does not wait for a finish check any more.
    pub fn is_over(&self, turn_id: &str) -> bool {
        self.state().probe.is_over(turn_id)
    }

    /// `runsAgainAfterEmptyAnswer(deliveryId)`.
    pub fn runs_again_after_empty_answer(&self, delivery_id: &str) -> bool {
        self.state().probe.empty_answers.contains(delivery_id)
    }

    /// `isCompleting(turnId)`.
    pub fn is_completing(&self, turn_id: &str) -> bool {
        self.state().probe.completing.contains(turn_id)
    }

    /// `quietChannelTurn(turnId)`.
    pub fn quiet_channel_turn(&self, turn_id: &str) -> bool {
        let state = self.state();
        state.probe.quiet_channel.contains(turn_id) && !state.kept_answers.has(turn_id)
    }

    /// `channelNote(turnId, messageId)`: `"result" | "pending" | "running"`, `None` for a turn the engine does not run.
    pub fn channel_note(&self, turn_id: &str, message_id: &str) -> Option<&'static str> {
        let state = self.state();
        let noted = state
            .probe
            .channel_notes
            .get(turn_id)
            .and_then(Value::as_array)
            .is_some_and(|notes| notes.iter().any(|note| note.as_str() == Some(message_id)));
        if noted {
            return Some("result");
        }
        let running = state.probe.states.get(turn_id)?.get("running")?;
        let narration = running.get("narration").and_then(Value::as_str);
        let step_known = running.get("narrationStepKnown") == Some(&json!(true));
        Some(if narration == Some(message_id) && !step_known { "pending" } else { "running" })
    }

    /// `subagentTurns(agentIds)`.
    pub fn subagent_turns(&self, agent_ids: &HashSet<String>) -> Vec<Value> {
        let state = self.state();
        state
            .probe
            .subagents
            .iter()
            .filter(|turn| turn.get("agentId").and_then(Value::as_str).is_some_and(|agent| agent_ids.contains(agent)))
            .cloned()
            .collect()
    }

    /// `backgroundProcesses(agentIds)`.
    pub fn background_processes(&self, agent_ids: &HashSet<String>) -> Vec<Value> {
        let state = self.state();
        state
            .probe
            .processes
            .iter()
            .filter(|process| process.get("agentId").and_then(Value::as_str).is_some_and(|agent| agent_ids.contains(agent)))
            .cloned()
            .collect()
    }

    /// `#taskForThread(agentId, externalThreadId)`.
    fn task_of(&self, host: &Arc<AgentHost>, agent_id: &str, thread: &str) -> Option<String> {
        let found = host.conversation().with(host, |runtime| {
            let public = runtime.public_thread_id(agent_id, thread);
            runtime.is_task_thread(Some(&public)).then_some(public)
        });
        self.task_for_thread.get()?(host, &found.ok()??)
    }

    fn note_working_tasks(&self, host: &Arc<AgentHost>) {
        let threads: Vec<(String, String)> = {
            let state = self.state();
            let text = |work: &Value, key: &str| work.get(key).and_then(Value::as_str).map(str::to_string);
            let running = state.probe.running.values().filter_map(|turn| Some((text(turn, "agentId")?, text(turn, "threadId")?)));
            let waiting = state.probe.waiting.iter().filter_map(|(thread, work)| Some((text(work, "agentId")?, thread.clone())));
            running.chain(waiting).collect()
        };
        let tasks = threads.into_iter().filter_map(|(agent, thread)| Some((agent.clone(), self.task_of(host, &agent, &thread)?))).collect();
        *lock(&self.working_tasks) = tasks;
    }

    /// A thread of the task runs a turn or waits for background work. It reads only the last known state, so the
    /// mailbox can ask it while the mailbox is held.
    pub fn runs_task(&self, agent_id: &str, task_id: &str) -> bool {
        lock(&self.working_tasks).contains(&(agent_id.to_string(), task_id.to_string()))
    }

    /// `backgroundWork(agentIds)`: `{agentId, taskId, since}` of each waiting thread of these agents that is a task
    /// thread or the agent's own chat, the newest [`AGENTS_LIMIT`].
    pub fn background_work(&self, host: &Arc<AgentHost>, agent_ids: &HashSet<String>) -> Vec<Value> {
        let waiting: Vec<(String, String, Value)> = {
            let state = self.state();
            state
                .probe
                .waiting
                .iter()
                .filter_map(|(thread, work)| {
                    let agent = work.get("agentId").and_then(Value::as_str)?;
                    agent_ids.contains(agent).then(|| (thread.clone(), agent.to_string(), work.get("since").cloned().unwrap_or(Value::Null)))
                })
                .collect()
        };
        let mut work = Vec::new();
        for (thread, agent, since) in waiting {
            let found = host.conversation().with(host, |runtime| {
                let public = runtime.public_thread_id(&agent, &thread);
                (runtime.is_task_thread(Some(&public)), runtime.registry.is_routine_session(&thread), public)
            });
            let Ok((task_thread, routine_session, public)) = found else { continue };
            let task_id = if task_thread {
                self.task_for_thread.get().and_then(|task_for_thread| task_for_thread(host, &public))
            } else {
                None
            };
            let own_thread = host.store().ok().and_then(|store| store.get(&agent)).and_then(|stored| {
                stored.get("threadId").and_then(Value::as_str).map(str::to_string)
            });
            let own_chat = !routine_session && own_thread.as_deref() == Some(public.as_str());
            if task_id.is_some() || own_chat {
                work.push(json!({ "agentId": agent, "taskId": task_id, "since": since }));
            }
        }
        let skip = work.len().saturating_sub(AGENTS_LIMIT);
        work.split_off(skip)
    }

    /// `workingCodexChildren(agentId, turnId)`: the child threads of Codex subagents that work for a turn of the agent
    /// that the engine no longer runs.
    pub fn working_codex_children(&self, host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> Vec<(String, String, SharedClient)> {
        let state = self.state();
        let turn_ids: HashSet<&str> = state
            .probe
            .codex_children
            .values()
            .filter(|parent| parent.get("agentId").and_then(Value::as_str) == Some(agent_id))
            .filter_map(|parent| parent.get("turnId").and_then(Value::as_str))
            .filter(|turn| !state.probe.running.contains_key(*turn))
            .collect();
        if !turn_ids.contains(turn_id) {
            return Vec::new();
        }
        let mut children = Vec::new();
        for (thread, parent) in &state.probe.codex_children {
            let Some(parent_turn) = parent.get("turnId").and_then(Value::as_str) else { continue };
            let Some(child) = state.probe.codex_child_turns.get(thread) else { continue };
            let client = child.get("clientId").and_then(Value::as_str).and_then(|id| host.ports().client_of_id(id));
            if let (true, Some(child_turn), Some(client)) =
                (turn_ids.contains(parent_turn), child.get("turnId").and_then(Value::as_str), client)
            {
                children.push((thread.clone(), child_turn.to_string(), client));
            }
        }
        let any = children.iter().any(|(thread, _, _)| {
            state.probe.codex_children.get(thread).and_then(|parent| parent.get("turnId")).and_then(Value::as_str) == Some(turn_id)
        });
        if any { children } else { Vec::new() }
    }

    /// The turn that a Codex subagent runs now, and the client that runs it. None when the child of this agent does not work.
    pub fn codex_child_turn(&self, host: &Arc<AgentHost>, agent_id: &str, child_thread_id: &str) -> Option<(String, SharedClient)> {
        let state = self.state();
        let parent = state.probe.codex_children.get(child_thread_id)?;
        if parent.get("agentId").and_then(Value::as_str) != Some(agent_id) {
            return None;
        }
        let child = state.probe.codex_child_turns.get(child_thread_id)?;
        let client = child.get("clientId").and_then(Value::as_str).and_then(|id| host.ports().client_of_id(id))?;
        Some((child.get("turnId").and_then(Value::as_str)?.to_string(), client))
    }

    /// `codexSubagentParent(childThreadId)`: `{agentId, threadId, turnId}`.
    pub fn codex_subagent_parent(&self, child_thread_id: &str) -> Option<Value> {
        self.state().probe.codex_children.get(child_thread_id).cloned()
    }

    /// The running turn of the engine (`RunningTurnView`: `agentId`, `threadId`, `clientId`, `startedAt`).
    pub fn running_turn(&self, turn_id: &str) -> Option<Value> {
        self.state().probe.running.get(turn_id).cloned()
    }

    /// The engine's events that nobody asked for (`runtime:turns.changed {cause, reply | error}`).
    pub fn changed(&self, host: &Arc<AgentHost>, payload: &Value) {
        let Some(cause) = payload.get("cause").and_then(Value::as_str).filter(|cause| CHANGED_CAUSES.contains(cause))
        else {
            return;
        };
        if let Some(reply) = payload.get("reply") {
            self.take(host, reply, cause);
        }
        if let Some(error) = payload.get("error") {
            tracing::warn!(cause, %error, "A Rust turn timer or finish check failed.");
        }
    }

    /// `handedOver()`: the count of each reason of an `unsupported` reply.
    pub fn handed_over(&self) -> Map<String, Value> {
        self.state().handed_over.clone()
    }
}

/// One turn engine request (`runtime:turns.<name>`).
async fn engine(host: &Arc<AgentHost>, name: &str, params: Value) -> Result<Value, String> {
    host.engine_call(&format!("runtime:turns.{name}"), params).await.map_err(|error| error.message)
}

/// Starts the turn route of a new host: the queue, and the engine's events.
pub(crate) fn install(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    host.ports().on_event(codebot_runtime::host_ports::engines::TURNS_CHANGED_EVENT, move |payload| {
        if let Some(host) = weak.upgrade() {
            host.turns().changed(&host, payload);
        }
    });
    host.turns().start(host);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_turn_of_an_event_is_its_turn_id_or_its_turn() {
        assert_eq!(turn_id_of(&json!({ "turnId": "t1" })), Some("t1".into()));
        assert_eq!(turn_id_of(&json!({ "turnId": "", "turn": { "id": "t2" } })), Some("t2".into()));
        assert_eq!(turn_id_of(&json!({ "turn": { "id": "" } })), None);
    }

    #[test]
    fn a_bounded_set_keeps_its_newest_entries_in_order() {
        let mut set = Bounded::default();
        for index in 0..(OWNER_LIMIT + 2) {
            set.add(&format!("t{index}"));
        }
        assert!(!set.has("t0") && !set.has("t1") && set.has("t2"));
        set.add("t2");
        assert_eq!(set.order.keys().next_back().map(String::as_str), Some("t2"), "an added entry becomes the newest");
    }

    #[test]
    fn the_probe_keeps_the_newest_section_and_a_null_section_changes_nothing() {
        let route = TurnRoute::default();
        route.take_probe(&json!({
            "probe": { "running": { "t1": { "agentId": "a", "clientId": "c1", "startedAt": 5 } }, "failed": [["a", "t0"]] },
            "probeSeq": 2
        }));
        assert_eq!(route.turn_started_at("t1"), Some(5.0));
        assert_eq!(route.failed_turns(), vec![("a".to_string(), "t0".to_string())]);
        route.take_probe(&json!({ "probe": { "running": {} }, "probeSeq": 1 }));
        assert_eq!(route.turn_started_at("t1"), Some(5.0), "an older section is ignored");
        route.take_probe(&json!({ "probe": { "running": null, "ended": ["t1"] }, "probeSeq": 3 }));
        assert_eq!(route.turn_started_at("t1"), Some(5.0), "a null section is not taken");
        assert!(route.has_ended("t1"));
        assert_eq!(route.earliest_running_turn_started_at(), Some(5.0));
    }

    #[test]
    fn a_turn_is_over_after_its_finish_check() {
        let route = TurnRoute::default();
        let take = |probe: Value| route.take_probe(&json!({ "probe": probe }));
        assert!(take(json!({ "running": { "t1": { "agentId": "a", "startedAt": 5 } } })).is_empty());
        assert!(take(json!({ "running": {}, "ended": ["t1"], "completing": ["t1"] })).is_empty());
        assert_eq!(take(json!({ "completing": [] })), ["t1"]);
        assert!(take(json!({ "completing": [] })).is_empty());
        assert_eq!(take(json!({ "ended": ["t1", "t2"] })), ["t2"]);
    }

    #[test]
    fn a_channel_note_is_a_result_or_the_narration_state() {
        let route = TurnRoute::default();
        route.take_probe(&json!({ "probe": {
            "channelNotes": { "t1": ["m1"] },
            "states": { "t1": { "turnId": "t1", "running": { "narration": "m2", "narrationStepKnown": false } } }
        } }));
        assert_eq!(route.channel_note("t1", "m1"), Some("result"));
        assert_eq!(route.channel_note("t1", "m2"), Some("pending"));
        assert_eq!(route.channel_note("t1", "m3"), Some("running"));
        assert_eq!(route.channel_note("t9", "m1"), None);
    }
}
