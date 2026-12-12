//! The routine scheduler inside core: `codebot_workflows::scheduler` (the `processDue` decision loop) over the Rust
//! database, driven by `codebot_workflows::timer::RoutineTimer`.
//!
//! Two adapters, one controller:
//! - [`DbRoutineBackend`] implements `RoutineBackend` over `codebot_db::routines::RoutineStore` through the shared
//!   `MainDb` (the connection that `db:*` uses). Store calls are synchronous SQLite calls, as in the TS code.
//! - [`HostHooks`] implements `SchedulerHooks`. The agent side of the scheduler (which agents are paused, the usage
//!   limit, live runs, the mailbox) lives on the agent side. A caller can PUSH that state in; in the app the scheduler
//!   also reads it before each pass (`StateSource`). The hooks send the effects out as bridge events. Nothing here talks to a model or to the mailbox.
//! - [`RoutineScheduler`] owns the timer task. It is idle until `workflows:scheduler.start` (the app's lifecycle step
//!   "the routine scheduler" calls it through `routine_consumer`).
//!
//! Wire (all names are main-only, `workflows:` prefix, hidden from the renderer):
//!
//! | Method | Params | Result |
//! | --- | --- | --- |
//! | `workflows:scheduler.start` | none (needs `db:init` first) | `{ started }` (false when already running) |
//! | `workflows:scheduler.stop` | none | `{ running: false }` |
//! | `workflows:scheduler.arm` | none; call after routine writes | `{ running }` |
//! | `workflows:scheduler.suspend`, `.resume`, `.hold`, `.release` | none | `{ running }` |
//! | `workflows:scheduler.state` | `{ excludedAgents?, usageLimitedAgents?, liveRuns?: [{ agentId, routineId }] }` | `{ running }` |
//! | `workflows:scheduler.enqueued` | `{ runId, error? }`: the host's answer to an enqueue event | `{ matched }` |
//!
//! Events the scheduler sends: `workflows:scheduler.enqueue` `{ run }` (queue this run into the agent's mailbox, then
//! answer with `enqueued`; no answer in 30 s counts as a failed delivery), `workflows:scheduler.changed` `{ agentId }`
//! (`routines-changed`), `workflows:scheduler.error` `{ code, error, agentId? }`.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{EventSink, Registry};
use codebot_db::endpoints::MainDb;
use codebot_db::routines::RoutineStore;
use codebot_workflows::schedule::to_iso;
use codebot_workflows::scheduler::{
    self, BoxFuture, Cause, Due, Routine, RoutineBackend, Run, SchedulerHooks, Trigger,
};
use codebot_workflows::timer::{DueSource, RoutineTimer, system_clock};
use serde_json::{Value, json};
use tokio::sync::oneshot;

pub const METHODS: &[&str] = &[
    "workflows:scheduler.start",
    "workflows:scheduler.stop",
    "workflows:scheduler.arm",
    "workflows:scheduler.suspend",
    "workflows:scheduler.resume",
    "workflows:scheduler.hold",
    "workflows:scheduler.release",
    "workflows:scheduler.state",
    "workflows:scheduler.enqueued",
];

/// How long the host has to answer an enqueue event.
const ENQUEUE_ANSWER: Duration = Duration::from_secs(30);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn routine_of(value: &Value) -> Result<Routine, Cause> {
    let trigger = value
        .get("trigger")
        .filter(|t| t.is_object())
        .ok_or("The routine has no schedule trigger.")?;
    Ok(Routine {
        id: text(value, "id"),
        owner_id: text(value, "ownerId"),
        name: text(value, "name"),
        instruction: text(value, "instruction"),
        active: value
            .get("active")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        timezone: text(value, "timezone"),
        limit_policy: text(value, "limitPolicy"),
        trigger: Trigger {
            id: text(trigger, "id"),
            schedule: trigger.get("schedule").cloned().unwrap_or(Value::Null),
            next_run_at: text(trigger, "nextRunAt"),
        },
    })
}

/// The routine fields that `RoutineStore` reads from its `routine` argument.
fn routine_json(routine: &Routine) -> Value {
    json!({
        "id": routine.id, "ownerId": routine.owner_id, "name": routine.name, "instruction": routine.instruction,
        "active": routine.active, "timezone": routine.timezone, "limitPolicy": routine.limit_policy,
        "trigger": { "id": routine.trigger.id, "schedule": routine.trigger.schedule, "nextRunAt": routine.trigger.next_run_at },
    })
}

fn run_of(value: &Value) -> Run {
    Run {
        id: text(value, "id"),
        owner_id: text(value, "ownerId"),
        routine_id: text(value, "routineId"),
        handle_id: value
            .get("handleId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        scheduled_for: text(value, "scheduledFor"),
        status: text(value, "status"),
    }
}

/// The run as the host sees it in an enqueue event (the shape of `RoutineRun` in TS).
fn run_json(run: &Run) -> Value {
    json!({
        "id": run.id, "agentId": run.owner_id, "routineId": run.routine_id, "deliveryId": run.handle_id,
        "scheduledFor": run.scheduled_for, "status": run.status,
    })
}

/// `RoutineBackend` over the Rust database. `kind` is `agent` or `channel` (the two routine tables).
pub struct DbRoutineBackend {
    db: Arc<MainDb>,
    kind: &'static str,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl DbRoutineBackend {
    pub fn new(db: Arc<MainDb>, kind: &'static str) -> Self {
        Self {
            db,
            kind,
            clock: Arc::new(system_clock),
        }
    }

    fn now(&self) -> String {
        to_iso((self.clock)())
    }

    fn with_store<T>(
        &self,
        work: impl FnOnce(&RoutineStore<'_>) -> codebot_db::schema::Result<T>,
    ) -> Result<T, Cause> {
        match self
            .db
            .with_db(|db| RoutineStore::new(db, self.kind).and_then(|store| work(&store)))
        {
            None => Err("The database is not open.".into()),
            Some(result) => result.map_err(|e| e.to_string()),
        }
    }
}

impl RoutineBackend for DbRoutineBackend {
    fn due(&self, now_ms: i64, excluded: &HashSet<String>) -> Result<Vec<Due>, Cause> {
        let excluded: Vec<String> = excluded.iter().cloned().collect();
        let rows = self.with_store(|store| store.due(&to_iso(now_ms), &excluded))?;
        rows.iter()
            .map(|row| {
                Ok(Due {
                    routine: routine_of(&row["routine"])?,
                    trigger_id: text(row, "triggerId"),
                    next_run_at: text(row, "nextRunAt"),
                })
            })
            .collect()
    }

    fn next_due_at(&self, excluded: &HashSet<String>) -> Result<Option<String>, Cause> {
        let excluded: Vec<String> = excluded.iter().cloned().collect();
        self.with_store(|store| store.next_due_at(&excluded))
    }

    fn get(&self, owner_id: &str, routine_id: &str) -> Result<Option<Routine>, Cause> {
        self.with_store(|store| store.get(owner_id, routine_id))?
            .map(|value| routine_of(&value))
            .transpose()
    }

    fn create_run(
        &self,
        routine: &Routine,
        trigger_id: &str,
        scheduled_for: &str,
    ) -> Result<Run, Cause> {
        let (run_id, now) = (uuid::Uuid::new_v4().to_string(), self.now());
        let value = self.with_store(|store| {
            store.create_run(
                &routine_json(routine),
                Some(trigger_id),
                "scheduled",
                scheduled_for,
                &run_id,
                "",
                &now,
            )
        })?;
        Ok(run_of(&value))
    }

    fn complete_trigger(
        &self,
        routine_id: &str,
        trigger_id: &str,
        now_ms: i64,
    ) -> Result<(), Cause> {
        self.with_store(|store| store.complete_trigger(routine_id, trigger_id, &to_iso(now_ms)))
    }

    fn skip_occurrences(
        &self,
        routine: &Routine,
        due_at: &str,
        scheduled_for: &str,
        next_run_at: &str,
        reason: &str,
    ) -> Result<(), Cause> {
        let (run_id, now) = (uuid::Uuid::new_v4().to_string(), self.now());
        self.with_store(|store| {
            store.skip_occurrences(
                &routine_json(routine),
                due_at,
                scheduled_for,
                next_run_at,
                reason,
                &run_id,
                &now,
            )
        })
    }

    fn advance_trigger(
        &self,
        routine_id: &str,
        trigger_id: &str,
        next_run_at: &str,
    ) -> Result<(), Cause> {
        let now = self.now();
        self.with_store(|store| store.advance_trigger(routine_id, trigger_id, next_run_at, &now))
    }
}

/// The names of the parameters of `workflows:scheduler.state` for one kind of owner.
pub struct StateKeys {
    excluded: &'static str,
    usage_limited: &'static str,
    live: &'static str,
    owner: &'static str,
}

pub const AGENT_KEYS: StateKeys = StateKeys {
    excluded: "excludedAgents",
    usage_limited: "usageLimitedAgents",
    live: "liveRuns",
    owner: "agentId",
};

/// The channel routines have their own names in the same push.
pub const CHANNEL_KEYS: StateKeys = StateKeys {
    excluded: "excludedChannels",
    usage_limited: "usageLimitedChannels",
    live: "liveChannelRuns",
    owner: "channelId",
};

/// What the host told the scheduler about the agent side.
#[derive(Default)]
pub struct PushedState {
    excluded: HashSet<String>,
    usage_limited: HashSet<String>,
    live: HashSet<(String, String)>,
}

impl PushedState {
    /// Replaces the parts that `params` names (`excludedAgents`, `usageLimitedAgents`, `liveRuns`); the rest stays.
    pub fn apply(&mut self, params: &Value) {
        self.apply_keys(params, &AGENT_KEYS);
    }

    /// Like [`Self::apply`], for the parameter names of one kind of owner ([`AGENT_KEYS`], [`CHANNEL_KEYS`]).
    pub fn apply_keys(&mut self, params: &Value, keys: &StateKeys) {
        let names = |key: &str| -> Option<HashSet<String>> {
            params.get(key).and_then(Value::as_array).map(|l| {
                l.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
        };
        if let Some(excluded) = names(keys.excluded) {
            self.excluded = excluded;
        }
        if let Some(limited) = names(keys.usage_limited) {
            self.usage_limited = limited;
        }
        if let Some(runs) = params.get(keys.live).and_then(Value::as_array) {
            self.live = runs
                .iter()
                .map(|run| (text(run, keys.owner), text(run, "routineId")))
                .collect();
        }
    }
}

/// `SchedulerHooks` backed by what the host pushed (`workflows:scheduler.state`) and by bridge events.
pub struct HostHooks {
    /// `agent` or `channel`: which routine owner these hooks serve.
    kind: &'static str,
    state: Mutex<PushedState>,
    events: EventSink,
    waiting: Mutex<HashMap<String, oneshot::Sender<Result<(), Cause>>>>,
    answer_within: Duration,
}

impl HostHooks {
    pub fn new(events: EventSink) -> Self {
        Self::with_answer_time(events, ENQUEUE_ANSWER)
    }

    pub fn with_answer_time(events: EventSink, answer_within: Duration) -> Self {
        Self::of_kind("agent", events, answer_within)
    }

    /// The hooks of the channel routines: the events carry `ownerKind: "channel"` and `channelId`.
    pub fn for_channels(events: EventSink) -> Self {
        Self::of_kind("channel", events, ENQUEUE_ANSWER)
    }

    fn of_kind(kind: &'static str, events: EventSink, answer_within: Duration) -> Self {
        Self {
            kind,
            state: Mutex::default(),
            events,
            waiting: Mutex::default(),
            answer_within,
        }
    }

    /// Replaces the parts of the pushed state that `params` names.
    pub fn set_state(&self, params: &Value) {
        let keys = if self.kind == "channel" { &CHANNEL_KEYS } else { &AGENT_KEYS };
        lock(&self.state).apply_keys(params, keys);
    }

    /// The event payload of an owner: agents keep `{ agentId }`, channels get `{ channelId, ownerKind }`.
    fn owner_payload(&self, owner_id: Option<&str>) -> Value {
        if self.kind == "channel" {
            json!({ "channelId": owner_id, "ownerKind": "channel" })
        } else {
            json!({ "agentId": owner_id })
        }
    }

    /// The host's answer to an enqueue event. False when no enqueue waits for `run_id` (it timed out already).
    pub fn answer_enqueue(&self, run_id: &str, error: Option<String>) -> bool {
        let Some(sender) = lock(&self.waiting).remove(run_id) else {
            return false;
        };
        sender.send(error.map_or(Ok(()), Err)).is_ok()
    }

    /// Sends an event from a synchronous hook: the send is a task, so order across calls is not guaranteed.
    fn emit_later(&self, event: &'static str, payload: Value) {
        let sink = self.events.clone();
        tokio::spawn(async move {
            sink.emit(event, payload).await;
        });
    }
}

impl SchedulerHooks for HostHooks {
    fn excluded_agents(&self) -> HashSet<String> {
        lock(&self.state).excluded.clone()
    }

    fn usage_limited(&self, agent_id: &str) -> bool {
        lock(&self.state).usage_limited.contains(agent_id)
    }

    fn has_live_run(&self, agent_id: &str, routine_id: &str) -> bool {
        lock(&self.state)
            .live
            .contains(&(agent_id.to_owned(), routine_id.to_owned()))
    }

    fn state_changed(&self, agent_id: &str) {
        self.emit_later("workflows:scheduler.changed", self.owner_payload(Some(agent_id)));
    }

    fn emit_error(&self, code: &str, error: &str, agent_id: Option<&str>) {
        let mut payload = self.owner_payload(agent_id);
        payload["code"] = json!(code);
        payload["error"] = json!(error);
        self.emit_later("workflows:scheduler.error", payload);
    }

    fn enqueue_run<'a>(&'a self, run: &'a Run) -> BoxFuture<'a, Result<(), Cause>> {
        Box::pin(async move {
            let (sender, receiver) = oneshot::channel();
            lock(&self.waiting).insert(run.id.clone(), sender);
            let mut payload = json!({ "run": run_json(run) });
            if self.kind == "channel" {
                payload = json!({ "run": run_json(run), "ownerKind": "channel" });
            }
            if !self.events.emit("workflows:scheduler.enqueue", payload).await
            {
                lock(&self.waiting).remove(&run.id);
                return Err("The host connection is closed.".into());
            }
            match tokio::time::timeout(self.answer_within, receiver).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(_)) => Err("The host dropped the enqueue request.".into()),
                Err(_) => {
                    lock(&self.waiting).remove(&run.id);
                    Err("The host did not answer the enqueue request.".into())
                }
            }
        })
    }
}

/// The `DueSource` of the timer: the agent routine scheduler.
struct SchedulerSource {
    backend: Arc<DbRoutineBackend>,
    hooks: Arc<HostHooks>,
    refresh: Option<StateSource>,
    /// The hooks of the other owner kind, which read the same state push.
    also: Option<Arc<HostHooks>>,
}

/// Reads the agent side state (`workflows:scheduler.state` params) before each pass: in the app the agent host is in
/// this process, so nobody has to push it. `None`: the host has no answer, the last state stays.
pub type StateSource = Arc<dyn Fn() -> BoxFuture<'static, Option<Value>> + Send + Sync>;

impl DueSource for SchedulerSource {
    fn next_due_at(&self) -> Option<String> {
        scheduler::next_due_at(&*self.backend, &*self.hooks)
            .ok()
            .flatten()
    }

    fn process_due<'a>(
        &'a self,
        now_ms: i64,
        active: &'a (dyn Fn() -> bool + Sync),
    ) -> BoxFuture<'a, Result<(), Cause>> {
        Box::pin(async move {
            if let Some(refresh) = &self.refresh
                && let Some(state) = refresh().await
            {
                self.hooks.set_state(&state);
                if let Some(also) = &self.also {
                    also.set_state(&state);
                }
            }
            scheduler::process_due(&*self.backend, &*self.hooks, now_ms, active).await;
            Ok(())
        })
    }
}

struct Running {
    timer: RoutineTimer,
    hooks: Arc<HostHooks>,
    channel_hooks: Arc<HostHooks>,
}

impl Running {
    /// Gives the state push to the agent and the channel routines.
    fn set_state(&self, params: &Value) {
        self.hooks.set_state(params);
        self.channel_hooks.set_state(params);
    }

    /// The answer to an enqueue event: the run belongs to one of the two owner kinds.
    fn answer_enqueue(&self, run_id: &str, error: Option<String>) -> bool {
        self.hooks.answer_enqueue(run_id, error.clone()) || self.channel_hooks.answer_enqueue(run_id, error)
    }
}

/// Owns the timer task. One per process.
pub struct RoutineScheduler {
    db: Arc<MainDb>,
    running: Mutex<Option<Running>>,
    /// More sources of the timer (the workflow schedule triggers), added by their owners.
    extra: Arc<Mutex<Vec<Arc<dyn DueSource>>>>,
}

impl RoutineScheduler {
    pub fn new(db: Arc<MainDb>) -> Arc<Self> {
        Arc::new(Self {
            db,
            running: Mutex::new(None),
            extra: Arc::default(),
        })
    }

    /// Adds a source to the timer (`RoutineTimer` sources of the TS app: routines, channel routines, workflow
    /// triggers). It counts from the next pass on, also when the timer runs already.
    pub fn add_source(&self, source: Arc<dyn DueSource>) {
        lock(&self.extra).push(source);
        self.arm();
    }

    pub fn is_running(&self) -> bool {
        lock(&self.running).is_some()
    }

    /// Starts the timer on the current tokio runtime. False when it already runs. Needs an open database.
    pub fn start(&self, events: EventSink) -> Result<bool, Cause> {
        self.start_with_state(events, None)
    }

    /// Like [`Self::start`], with a source of the agent side state that the timer reads before each pass.
    pub fn start_with_state(&self, events: EventSink, refresh: Option<StateSource>) -> Result<bool, Cause> {
        let mut running = lock(&self.running);
        if running.is_some() {
            return Ok(false);
        }
        if self.db.with_db(|_| ()).is_none() {
            return Err("The database is not open. Call db:init first.".into());
        }
        let hooks = Arc::new(HostHooks::new(events.clone()));
        let channel_hooks = Arc::new(HostHooks::for_channels(events));
        let source: Arc<dyn DueSource> = Arc::new(SchedulerSource {
            backend: Arc::new(DbRoutineBackend::new(Arc::clone(&self.db), "agent")),
            hooks: Arc::clone(&hooks),
            refresh: refresh.clone(),
            also: Some(Arc::clone(&channel_hooks)),
        });
        let channel_source: Arc<dyn DueSource> = Arc::new(SchedulerSource {
            backend: Arc::new(DbRoutineBackend::new(Arc::clone(&self.db), "channel")),
            hooks: Arc::clone(&channel_hooks),
            refresh,
            also: Some(Arc::clone(&hooks)),
        });
        let report = Arc::clone(&hooks);
        let extra = Arc::clone(&self.extra);
        let timer = RoutineTimer::start(
            move || {
                let mut sources = vec![Arc::clone(&source), Arc::clone(&channel_source)];
                sources.extend(lock(&extra).iter().cloned());
                sources
            },
            || true,
            move |code, error| report.emit_error(code, error, None),
        );
        timer.arm();
        *running = Some(Running { timer, hooks, channel_hooks });
        Ok(true)
    }

    /// Stops the timer task and waits for it. Safe to call when it is not running.
    pub async fn stop(&self) {
        let running = lock(&self.running).take();
        if let Some(running) = running {
            running.timer.stop().await;
        }
    }

    /// The answer to an enqueue event, in process (`workflows:scheduler.enqueued` of the bridge): `error` is the
    /// failed delivery. False when the scheduler is not running or no enqueue of `run_id` waits.
    pub fn answer_enqueue(&self, run_id: &str, error: Option<String>) -> bool {
        self.with_running(|running| running.answer_enqueue(run_id, error)).unwrap_or(false)
    }

    /// Computes the timer's delay again (a routine changed). False when the scheduler does not run.
    pub fn arm(&self) -> bool {
        self.with_running(|running| running.timer.arm()).is_some()
    }

    /// `workflows:scheduler.suspend`: the timer stops (the computer goes to sleep).
    pub fn suspend(&self) -> bool {
        self.with_running(|running| running.timer.suspend()).is_some()
    }

    /// `workflows:scheduler.resume`: the timer goes on (the computer woke) and catches up what is overdue.
    pub fn resume(&self) -> bool {
        self.with_running(|running| running.timer.resume()).is_some()
    }

    /// `holdRoutines`: new runs wait (an update restarts the app).
    pub fn hold(&self) -> bool {
        self.with_running(|running| running.timer.hold()).is_some()
    }

    /// `releaseRoutines`.
    pub fn release(&self) -> bool {
        self.with_running(|running| running.timer.release()).is_some()
    }

    fn with_running<T>(&self, work: impl FnOnce(&Running) -> T) -> Option<T> {
        lock(&self.running).as_ref().map(work)
    }
}

/// Registers `workflows:scheduler.*`.
pub fn register(registry: &mut Registry, scheduler: Arc<RoutineScheduler>) {
    for method in METHODS {
        let scheduler = Arc::clone(&scheduler);
        registry.register(method, move |call| {
            let scheduler = Arc::clone(&scheduler);
            async move {
                let running =
                    |scheduler: &RoutineScheduler| json!({ "running": scheduler.is_running() });
                match call.method.as_str() {
                    "workflows:scheduler.start" => scheduler
                        .start(call.events.clone())
                        .map(|started| json!({ "started": started }))
                        .map_err(RpcError::internal),
                    "workflows:scheduler.stop" => {
                        scheduler.stop().await;
                        Ok(running(&scheduler))
                    }
                    "workflows:scheduler.arm" => Ok(act(&scheduler, |r| r.timer.arm())),
                    "workflows:scheduler.suspend" => Ok(act(&scheduler, |r| r.timer.suspend())),
                    "workflows:scheduler.resume" => Ok(act(&scheduler, |r| r.timer.resume())),
                    "workflows:scheduler.hold" => Ok(act(&scheduler, |r| r.timer.hold())),
                    "workflows:scheduler.release" => Ok(act(&scheduler, |r| r.timer.release())),
                    "workflows:scheduler.state" => {
                        Ok(act(&scheduler, |r| r.set_state(&call.params)))
                    }
                    "workflows:scheduler.enqueued" => {
                        let run_id = call
                            .params
                            .get("runId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let error = call
                            .params
                            .get("error")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let matched = scheduler
                            .with_running(|r| r.answer_enqueue(&run_id, error))
                            .unwrap_or(false);
                        Ok(json!({ "matched": matched }))
                    }
                    other => Err(RpcError::new(
                        codebot_bridge::protocol::code::METHOD_NOT_FOUND,
                        format!("Unknown method {other}"),
                    )),
                }
            }
        });
    }
}

fn act(scheduler: &RoutineScheduler, work: impl FnOnce(&Running)) -> Value {
    json!({ "running": scheduler.with_running(work).is_some() })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The in-process answer of an enqueue finds nothing while the scheduler does not run.
    #[test]
    fn an_enqueue_answer_without_a_running_scheduler_matches_nothing() {
        let scheduler = RoutineScheduler::new(Arc::new(MainDb::new(None)));
        assert!(!scheduler.answer_enqueue("run-1", None));
        assert!(!scheduler.answer_enqueue("run-1", Some("no mailbox".to_owned())));
    }

    #[test]
    fn routines_convert_both_ways() {
        let stored = json!({
            "id": "r1", "ownerId": "a1", "name": "Daily", "instruction": "Do it", "active": true, "timezone": "UTC",
            "limitPolicy": "skip", "missedPolicy": "run-once",
            "trigger": { "id": "t1", "schedule": { "kind": "interval", "everyMinutes": 5 }, "nextRunAt": "2026-01-01T00:00:00.000Z" }
        });
        let routine = routine_of(&stored).unwrap();
        assert_eq!(
            (
                routine.id.as_str(),
                routine.owner_id.as_str(),
                routine.limit_policy.as_str()
            ),
            ("r1", "a1", "skip")
        );
        assert_eq!(routine.trigger.schedule["everyMinutes"], 5);
        let back = routine_json(&routine);
        assert_eq!(back["trigger"]["id"], "t1");
        assert_eq!(routine_of(&back).unwrap(), routine);
        assert_eq!(
            routine_of(&json!({ "id": "x" })).unwrap_err(),
            "The routine has no schedule trigger."
        );
        let run = run_of(
            &json!({ "id": "u1", "ownerId": "a1", "routineId": "r1", "handleId": null, "scheduledFor": "s", "status": "queued" }),
        );
        assert_eq!(
            (run.handle_id.clone(), run_json(&run)["agentId"].clone()),
            (None, json!("a1"))
        );
    }

    #[test]
    fn pushed_state_replaces_only_the_named_parts() {
        let mut state = PushedState::default();
        state.apply(&json!({ "excludedAgents": ["a"], "usageLimitedAgents": ["b"], "liveRuns": [{ "agentId": "c", "routineId": "r9" }] }));
        assert!(state.excluded.contains("a") && state.usage_limited.contains("b"));
        assert!(state.live.contains(&("c".to_owned(), "r9".to_owned())));
        state.apply(&json!({ "excludedAgents": [] }));
        assert!(
            state.excluded.is_empty() && state.usage_limited.contains("b") && state.live.len() == 1
        );
        state.apply(&json!({ "liveRuns": "nonsense", "usageLimitedAgents": null }));
        assert!(
            state.usage_limited.contains("b") && state.live.len() == 1,
            "wrong shapes change nothing"
        );
    }

    #[test]
    fn the_backend_says_so_when_the_database_is_closed() {
        let backend = DbRoutineBackend::new(Arc::new(MainDb::new(None)), "agent");
        assert_eq!(
            backend.due(0, &HashSet::new()).unwrap_err(),
            "The database is not open."
        );
        assert!(backend.next_due_at(&HashSet::new()).is_err());
    }
}
