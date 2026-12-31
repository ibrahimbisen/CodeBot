//! The routine scheduler decision loop: `RoutineScheduler.processDue` and `nextDueAt` of
//! `src/backend/agent/routine-scheduler.ts`, on two traits.
//!
//! The store side (`RoutineBackend`) mirrors the `AgentRoutineStore` calls that `processDue` makes. The db crate
//! owns the SQLite store (`codebot_db::routines::RoutineStore`: `due`, `get`, `create_run`, `advance_trigger`,
//! `complete_trigger`, `skip_occurrences`, `next_due_at`); core wires it to this trait. This crate does not depend
//! on the db crate (the db crate depends on this one), so the loop is tested on `MemoryRoutineBackend`.
//! The agent side (`SchedulerHooks`) is what the TS code reads from `RoutineHooks` and the mailbox:
//! excluded agents, usage limit, live runs, errors, and the enqueue of a run into the agent's queue.
//!
//! One pass reads the due triggers and handles them one by one, in the order of the store. For each one it
//! re-reads the routine, checks that the trigger did not change, then: a `once` routine queues its run and
//! completes the trigger; any other routine collapses the missed occurrences (`schedule::collapse_missed`),
//! and either skips them (a live run is open, or the usage limit blocks a `skip` policy) or queues one run
//! at the newest occurrence and advances the trigger. A run without a delivery is enqueued after the store step.
//! A failure to read the due triggers ends the pass; a failure of one routine is reported and the pass goes on. Both are
//! `routine_scheduler_failed`; an enqueue failure is `routine_delivery_failed`. Agents whose routines changed get `state_changed` at the end,
//! also after a failure.
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use serde_json::Value;

use crate::schedule::{self, parse_js_date, to_iso};

/// A failure text from a store or a hook. The TS code passes the cause on to `emitError`.
pub type Cause = String;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const SKIPPED_RUN_OPEN: &str = "Skipped: the last run had not finished";
pub const SKIPPED_USAGE_LIMIT: &str = "Skipped: usage limit reached";

/// The schedule trigger of a routine (`Routine.trigger` when `kind` is `schedule`).
#[derive(Debug, Clone, PartialEq)]
pub struct Trigger {
    pub id: String,
    pub schedule: Value,
    pub next_run_at: String,
}

/// The fields of a routine that `processDue` reads.
#[derive(Debug, Clone, PartialEq)]
pub struct Routine {
    pub id: String,
    /// `agentId` in TS (`ownerId` in the db crate).
    pub owner_id: String,
    pub name: String,
    pub instruction: String,
    pub active: bool,
    pub timezone: String,
    /// `wait` or `skip`.
    pub limit_policy: String,
    pub trigger: Trigger,
}

/// One entry of `due()`.
#[derive(Debug, Clone, PartialEq)]
pub struct Due {
    pub routine: Routine,
    pub trigger_id: String,
    pub next_run_at: String,
}

/// A run row. `handle_id` is `deliveryId` in TS.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub id: String,
    pub owner_id: String,
    pub routine_id: String,
    pub handle_id: Option<String>,
    pub scheduled_for: String,
    pub status: String,
}

/// The store calls of `processDue`. Every method is synchronous (a SQLite call); an adapter that runs on an async
/// task should wrap the pass in `spawn_blocking` or accept the short block, like the TS code (it is synchronous there).
pub trait RoutineBackend: Send + Sync {
    /// Active triggers with `next_run_at <= now`, owners in `excluded` left out, ordered by `next_run_at`, `trigger_id`.
    fn due(&self, now_ms: i64, excluded: &HashSet<String>) -> Result<Vec<Due>, Cause>;
    /// The earliest `next_run_at` of an active trigger of an owner that is not excluded.
    fn next_due_at(&self, excluded: &HashSet<String>) -> Result<Option<String>, Cause>;
    fn get(&self, owner_id: &str, routine_id: &str) -> Result<Option<Routine>, Cause>;
    /// `createRun(routine, triggerId, "scheduled", scheduledFor)`.
    fn create_run(&self, routine: &Routine, trigger_id: &str, scheduled_for: &str) -> Result<Run, Cause>;
    /// `completeTrigger`: the routine becomes inactive.
    fn complete_trigger(&self, routine_id: &str, trigger_id: &str, now_ms: i64) -> Result<(), Cause>;
    /// `skipOccurrences(routine, due, scheduledFor, nextRunAt, reason)`: records the skipped run and advances the trigger.
    fn skip_occurrences(
        &self,
        routine: &Routine,
        due_at: &str,
        scheduled_for: &str,
        next_run_at: &str,
        reason: &str,
    ) -> Result<(), Cause>;
    fn advance_trigger(&self, routine_id: &str, trigger_id: &str, next_run_at: &str) -> Result<(), Cause>;
}

/// What the TS scheduler reads from `RoutineHooks` and the mailbox.
pub trait SchedulerHooks: Send + Sync {
    fn excluded_agents(&self) -> HashSet<String>;
    fn usage_limited(&self, agent_id: &str) -> bool;
    /// `#hasLiveRun`: an active run of the routine whose delivery is queued, starting or running.
    fn has_live_run(&self, agent_id: &str, routine_id: &str) -> bool;
    /// `stateChanged`: sends `routines-changed`.
    fn state_changed(&self, agent_id: &str);
    /// `emitError(code, error, agentId?)`.
    fn emit_error(&self, code: &str, error: &str, agent_id: Option<&str>);
    /// `#enqueueRunEffect`: puts the run into the agent's queue. The hook owns the retries and the status change on failure.
    fn enqueue_run<'a>(&'a self, run: &'a Run) -> BoxFuture<'a, Result<(), Cause>>;
}

/// `RoutineScheduler.nextDueAt`.
pub fn next_due_at(backend: &dyn RoutineBackend, hooks: &dyn SchedulerHooks) -> Result<Option<String>, Cause> {
    backend.next_due_at(&hooks.excluded_agents())
}

fn cause_of(error: impl std::fmt::Display) -> Cause {
    error.to_string()
}

/// What one store step did.
enum Step {
    Nothing,
    Queued(Run),
}

/// `RoutineScheduler.processDue`. `active` is polled before each due routine (the timer sets it to "not suspended").
pub async fn process_due(
    backend: &dyn RoutineBackend,
    hooks: &dyn SchedulerHooks,
    now_ms: i64,
    active: &(dyn Fn() -> bool + Sync),
) {
    // In the order the agents changed (a JS `Set`).
    let mut changed: Vec<String> = Vec::new();
    let outcome = pass(backend, hooks, now_ms, active, &mut changed).await;
    if let Err(cause) = outcome {
        hooks.emit_error("routine_scheduler_failed", &cause, None);
    }
    for agent_id in &changed {
        hooks.state_changed(agent_id);
    }
}

async fn pass(
    backend: &dyn RoutineBackend,
    hooks: &dyn SchedulerHooks,
    now_ms: i64,
    active: &(dyn Fn() -> bool + Sync),
    changed: &mut Vec<String>,
) -> Result<(), Cause> {
    let due_routines = backend.due(now_ms, &hooks.excluded_agents())?;
    for due in due_routines {
        if !active() {
            break;
        }
        if hooks.excluded_agents().contains(&due.routine.owner_id) {
            continue;
        }
        let step = match store_step(backend, hooks, now_ms, &due, changed) {
            Ok(step) => step,
            Err(cause) => {
                hooks.emit_error("routine_scheduler_failed", &cause, Some(&due.routine.owner_id));
                continue;
            }
        };
        if let Step::Queued(run) = step
            && run.handle_id.is_none()
            && let Err(cause) = hooks.enqueue_run(&run).await
        {
            hooks.emit_error("routine_delivery_failed", &cause, Some(&due.routine.owner_id));
        }
    }
    Ok(())
}

fn add_changed(changed: &mut Vec<String>, agent_id: &str) {
    if !changed.iter().any(|known| known == agent_id) {
        changed.push(agent_id.to_string());
    }
}

fn store_step(
    backend: &dyn RoutineBackend,
    hooks: &dyn SchedulerHooks,
    now_ms: i64,
    due: &Due,
    changed: &mut Vec<String>,
) -> Result<Step, Cause> {
    let Some(current) = backend.get(&due.routine.owner_id, &due.routine.id)? else { return Ok(Step::Nothing) };
    if !current.active || current.trigger.id != due.trigger_id || current.trigger.next_run_at != due.next_run_at {
        return Ok(Step::Nothing);
    }
    let is_once = current.trigger.schedule.get("kind").and_then(Value::as_str) == Some("once");
    if is_once {
        let queued = backend.create_run(&current, &current.trigger.id, &current.trigger.next_run_at)?;
        backend.complete_trigger(&current.id, &current.trigger.id, now_ms)?;
        add_changed(changed, &current.owner_id);
        return Ok(Step::Queued(queued));
    }
    let from =
        parse_js_date(&current.trigger.next_run_at).ok_or_else(|| cause_of("The routine trigger time is invalid."))?;
    let (scheduled_for, next_run_at) =
        schedule::collapse_missed(&current.trigger.schedule, &current.timezone, from, now_ms).map_err(cause_of)?;
    let skip_reason = if hooks.has_live_run(&current.owner_id, &current.id) {
        Some(SKIPPED_RUN_OPEN)
    } else if current.limit_policy == "skip" && hooks.usage_limited(&current.owner_id) {
        Some(SKIPPED_USAGE_LIMIT)
    } else {
        None
    };
    add_changed(changed, &current.owner_id);
    if let Some(reason) = skip_reason {
        backend.skip_occurrences(
            &current,
            &current.trigger.next_run_at,
            &to_iso(scheduled_for),
            &to_iso(next_run_at),
            reason,
        )?;
        return Ok(Step::Nothing);
    }
    let queued = backend.create_run(&current, &current.trigger.id, &to_iso(scheduled_for))?;
    backend.advance_trigger(&current.id, &current.trigger.id, &to_iso(next_run_at))?;
    Ok(Step::Queued(queued))
}

/// An in-memory `RoutineBackend`: the fake for tests and for hosts that have no database yet. Ids come from a counter.
#[derive(Default)]
pub struct MemoryRoutineBackend {
    state: Mutex<MemoryState>,
}

#[derive(Default)]
struct MemoryState {
    routines: Vec<Routine>,
    runs: Vec<Run>,
    skipped: Vec<SkippedOccurrence>,
    next_id: u64,
    fail_next: Option<Cause>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkippedOccurrence {
    pub routine_id: String,
    pub due_at: String,
    pub scheduled_for: String,
    pub next_run_at: String,
    pub reason: String,
}

impl MemoryRoutineBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, routine: Routine) {
        self.lock().routines.push(routine);
    }

    pub fn routines(&self) -> Vec<Routine> {
        self.lock().routines.clone()
    }

    pub fn runs(&self) -> Vec<Run> {
        self.lock().runs.clone()
    }

    pub fn skipped(&self) -> Vec<SkippedOccurrence> {
        self.lock().skipped.clone()
    }

    /// Mark the delivery of a run (what `attachDelivery` does).
    pub fn attach_handle(&self, run_id: &str, handle_id: &str) {
        if let Some(run) = self.lock().runs.iter_mut().find(|run| run.id == run_id) {
            run.handle_id = Some(handle_id.to_string());
        }
    }

    /// The next store call fails with this text (a store failure in a pass).
    pub fn fail_next(&self, cause: &str) {
        self.lock().fail_next = Some(cause.to_string());
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn check_failure(state: &mut MemoryState) -> Result<(), Cause> {
        state.fail_next.take().map_or(Ok(()), Err)
    }
}

impl RoutineBackend for MemoryRoutineBackend {
    fn due(&self, now_ms: i64, excluded: &HashSet<String>) -> Result<Vec<Due>, Cause> {
        let mut state = self.lock();
        Self::check_failure(&mut state)?;
        let now = to_iso(now_ms);
        let mut due: Vec<Due> = state
            .routines
            .iter()
            .filter(|routine| {
                routine.active && routine.trigger.next_run_at <= now && !excluded.contains(&routine.owner_id)
            })
            .map(|routine| Due {
                routine: routine.clone(),
                trigger_id: routine.trigger.id.clone(),
                next_run_at: routine.trigger.next_run_at.clone(),
            })
            .collect();
        due.sort_by(|a, b| (&a.next_run_at, &a.trigger_id).cmp(&(&b.next_run_at, &b.trigger_id)));
        Ok(due)
    }

    fn next_due_at(&self, excluded: &HashSet<String>) -> Result<Option<String>, Cause> {
        let state = self.lock();
        Ok(state
            .routines
            .iter()
            .filter(|routine| routine.active && !excluded.contains(&routine.owner_id))
            .map(|routine| routine.trigger.next_run_at.clone())
            .min())
    }

    fn get(&self, owner_id: &str, routine_id: &str) -> Result<Option<Routine>, Cause> {
        let state = self.lock();
        Ok(state.routines.iter().find(|routine| routine.owner_id == owner_id && routine.id == routine_id).cloned())
    }

    fn create_run(&self, routine: &Routine, _trigger_id: &str, scheduled_for: &str) -> Result<Run, Cause> {
        let mut state = self.lock();
        Self::check_failure(&mut state)?;
        state.next_id += 1;
        let run = Run {
            id: format!("run-{}", state.next_id),
            owner_id: routine.owner_id.clone(),
            routine_id: routine.id.clone(),
            handle_id: None,
            scheduled_for: scheduled_for.to_string(),
            status: "queued".into(),
        };
        state.runs.push(run.clone());
        Ok(run)
    }

    fn complete_trigger(&self, routine_id: &str, _trigger_id: &str, _now_ms: i64) -> Result<(), Cause> {
        let mut state = self.lock();
        if let Some(routine) = state.routines.iter_mut().find(|routine| routine.id == routine_id) {
            routine.active = false;
        }
        Ok(())
    }

    fn skip_occurrences(
        &self,
        routine: &Routine,
        due_at: &str,
        scheduled_for: &str,
        next_run_at: &str,
        reason: &str,
    ) -> Result<(), Cause> {
        let mut state = self.lock();
        state.skipped.push(SkippedOccurrence {
            routine_id: routine.id.clone(),
            due_at: due_at.to_string(),
            scheduled_for: scheduled_for.to_string(),
            next_run_at: next_run_at.to_string(),
            reason: reason.to_string(),
        });
        if let Some(stored) = state.routines.iter_mut().find(|stored| stored.id == routine.id) {
            stored.trigger.next_run_at = next_run_at.to_string();
        }
        Ok(())
    }

    fn advance_trigger(&self, routine_id: &str, _trigger_id: &str, next_run_at: &str) -> Result<(), Cause> {
        let mut state = self.lock();
        if let Some(routine) = state.routines.iter_mut().find(|routine| routine.id == routine_id) {
            routine.trigger.next_run_at = next_run_at.to_string();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Default)]
    struct Recorder {
        excluded: Mutex<HashSet<String>>,
        limited: Mutex<HashSet<String>>,
        live: Mutex<HashSet<String>>,
        changed: Mutex<Vec<String>>,
        errors: Mutex<Vec<(String, String, Option<String>)>>,
        enqueued: Mutex<Vec<String>>,
        enqueue_fails: Mutex<bool>,
    }

    impl SchedulerHooks for Recorder {
        fn excluded_agents(&self) -> HashSet<String> {
            self.excluded.lock().unwrap().clone()
        }
        fn usage_limited(&self, agent_id: &str) -> bool {
            self.limited.lock().unwrap().contains(agent_id)
        }
        fn has_live_run(&self, _agent_id: &str, routine_id: &str) -> bool {
            self.live.lock().unwrap().contains(routine_id)
        }
        fn state_changed(&self, agent_id: &str) {
            self.changed.lock().unwrap().push(agent_id.to_string());
        }
        fn emit_error(&self, code: &str, error: &str, agent_id: Option<&str>) {
            self.errors.lock().unwrap().push((code.into(), error.into(), agent_id.map(str::to_string)));
        }
        fn enqueue_run<'a>(&'a self, run: &'a Run) -> BoxFuture<'a, Result<(), Cause>> {
            Box::pin(async move {
                if *self.enqueue_fails.lock().unwrap() {
                    return Err("mailbox closed".into());
                }
                self.enqueued.lock().unwrap().push(run.id.clone());
                Ok(())
            })
        }
    }

    fn at(text: &str) -> i64 {
        parse_js_date(text).unwrap()
    }

    fn interval_routine(id: &str, owner: &str, next: &str) -> Routine {
        Routine {
            id: id.into(),
            owner_id: owner.into(),
            name: format!("Routine {id}"),
            instruction: "Do it".into(),
            active: true,
            timezone: "UTC".into(),
            limit_policy: "wait".into(),
            trigger: Trigger {
                id: format!("trigger-{id}"),
                schedule: json!({"kind":"interval","amount":10,"unit":"minutes","anchorAt":"2026-12-09T09:00:00.000Z"}),
                next_run_at: next.into(),
            },
        }
    }

    fn once_routine(id: &str, owner: &str, next: &str) -> Routine {
        let mut routine = interval_routine(id, owner, next);
        routine.trigger.schedule = json!({"kind":"once","date":"2026-12-09","time":"10:00"});
        routine
    }

    fn quiet() -> bool {
        true
    }

    #[tokio::test]
    async fn queues_one_run_and_advances_the_trigger() {
        let backend = MemoryRoutineBackend::new();
        backend.insert(interval_routine("a", "agent-1", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        let runs = backend.runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].scheduled_for, "2026-12-09T10:00:00.000Z");
        assert_eq!(*hooks.enqueued.lock().unwrap(), vec!["run-1".to_string()]);
        assert_eq!(backend.routines()[0].trigger.next_run_at, "2026-12-09T10:10:00.000Z");
        assert_eq!(*hooks.changed.lock().unwrap(), vec!["agent-1".to_string()]);
        assert!(hooks.errors.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn collapses_missed_occurrences_into_one_run() {
        let backend = MemoryRoutineBackend::new();
        backend.insert(interval_routine("a", "agent-1", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        process_due(&backend, &hooks, at("2026-12-09T10:35:00.000Z"), &quiet).await;
        let runs = backend.runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].scheduled_for, "2026-12-09T10:30:00.000Z");
        assert_eq!(backend.routines()[0].trigger.next_run_at, "2026-12-09T10:40:00.000Z");
    }

    #[tokio::test]
    async fn a_live_run_skips_the_occurrence() {
        let backend = MemoryRoutineBackend::new();
        backend.insert(interval_routine("a", "agent-1", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        hooks.live.lock().unwrap().insert("a".into());
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        assert!(backend.runs().is_empty());
        let skipped = backend.skipped();
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].reason, SKIPPED_RUN_OPEN);
        assert_eq!(skipped[0].due_at, "2026-12-09T10:00:00.000Z");
        assert_eq!(skipped[0].next_run_at, "2026-12-09T10:10:00.000Z");
        assert_eq!(*hooks.changed.lock().unwrap(), vec!["agent-1".to_string()]);
    }

    #[tokio::test]
    async fn usage_limit_skips_only_the_skip_policy() {
        let backend = MemoryRoutineBackend::new();
        let mut skipping = interval_routine("skip", "agent-1", "2026-12-09T10:00:00.000Z");
        skipping.limit_policy = "skip".into();
        backend.insert(skipping);
        backend.insert(interval_routine("wait", "agent-1", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        hooks.limited.lock().unwrap().insert("agent-1".into());
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        let skipped = backend.skipped();
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].reason, SKIPPED_USAGE_LIMIT);
        assert_eq!(skipped[0].routine_id, "skip");
        let runs = backend.runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].routine_id, "wait");
        // One state change for the agent, even with two routines.
        assert_eq!(*hooks.changed.lock().unwrap(), vec!["agent-1".to_string()]);
    }

    #[tokio::test]
    async fn a_once_routine_runs_at_its_time_and_completes() {
        let backend = MemoryRoutineBackend::new();
        backend.insert(once_routine("o", "agent-1", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        process_due(&backend, &hooks, at("2026-12-09T12:00:00.000Z"), &quiet).await;
        let runs = backend.runs();
        assert_eq!(runs.len(), 1);
        // A once routine keeps its own time, even when it is late.
        assert_eq!(runs[0].scheduled_for, "2026-12-09T10:00:00.000Z");
        assert!(!backend.routines()[0].active);
        // A second pass finds nothing.
        process_due(&backend, &hooks, at("2026-12-09T12:01:00.000Z"), &quiet).await;
        assert_eq!(backend.runs().len(), 1);
    }

    #[tokio::test]
    async fn excluded_agents_and_inactive_passes_do_nothing() {
        let backend = MemoryRoutineBackend::new();
        backend.insert(interval_routine("a", "hidden", "2026-12-09T10:00:00.000Z"));
        backend.insert(interval_routine("b", "agent-2", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        hooks.excluded.lock().unwrap().insert("hidden".into());
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &|| false).await;
        assert!(backend.runs().is_empty(), "an inactive timer handles nothing");
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        let runs = backend.runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].owner_id, "agent-2");
        assert_eq!(next_due_at(&backend, &hooks).unwrap(), Some("2026-12-09T10:10:00.000Z".to_string()));
    }

    #[tokio::test]
    async fn a_run_with_a_delivery_is_not_enqueued_again() {
        struct Attached(MemoryRoutineBackend);
        impl RoutineBackend for Attached {
            fn due(&self, n: i64, e: &HashSet<String>) -> Result<Vec<Due>, Cause> {
                self.0.due(n, e)
            }
            fn next_due_at(&self, e: &HashSet<String>) -> Result<Option<String>, Cause> {
                self.0.next_due_at(e)
            }
            fn get(&self, o: &str, r: &str) -> Result<Option<Routine>, Cause> {
                self.0.get(o, r)
            }
            fn create_run(&self, routine: &Routine, t: &str, s: &str) -> Result<Run, Cause> {
                let mut run = self.0.create_run(routine, t, s)?;
                run.handle_id = Some("delivery-1".into());
                Ok(run)
            }
            fn complete_trigger(&self, r: &str, t: &str, n: i64) -> Result<(), Cause> {
                self.0.complete_trigger(r, t, n)
            }
            fn skip_occurrences(&self, r: &Routine, d: &str, s: &str, n: &str, why: &str) -> Result<(), Cause> {
                self.0.skip_occurrences(r, d, s, n, why)
            }
            fn advance_trigger(&self, r: &str, t: &str, n: &str) -> Result<(), Cause> {
                self.0.advance_trigger(r, t, n)
            }
        }
        let backend = Attached(MemoryRoutineBackend::new());
        backend.0.insert(interval_routine("a", "agent-1", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        assert!(hooks.enqueued.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_enqueue_is_reported_and_the_pass_goes_on() {
        let backend = MemoryRoutineBackend::new();
        backend.insert(interval_routine("a", "agent-1", "2026-12-09T10:00:00.000Z"));
        backend.insert(interval_routine("b", "agent-2", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        *hooks.enqueue_fails.lock().unwrap() = true;
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        assert_eq!(backend.runs().len(), 2);
        let errors = hooks.errors.lock().unwrap().clone();
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0], ("routine_delivery_failed".into(), "mailbox closed".into(), Some("agent-1".into())));
        assert_eq!(errors[1].2.as_deref(), Some("agent-2"));
        // `state_changed` in the order the agents changed, once each.
        assert_eq!(*hooks.changed.lock().unwrap(), vec!["agent-1".to_string(), "agent-2".to_string()]);
    }

    #[tokio::test]
    async fn a_store_failure_ends_the_pass_and_is_reported() {
        let backend = MemoryRoutineBackend::new();
        backend.insert(interval_routine("a", "agent-1", "2026-12-09T10:00:00.000Z"));
        backend.fail_next("database is locked");
        let hooks = Recorder::default();
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        assert_eq!(
            *hooks.errors.lock().unwrap(),
            vec![("routine_scheduler_failed".to_string(), "database is locked".to_string(), None)]
        );
        // The next pass works.
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        assert_eq!(backend.runs().len(), 1);
    }

    #[tokio::test]
    async fn a_failure_of_one_routine_does_not_stop_the_later_ones() {
        let backend = MemoryRoutineBackend::new();
        let mut broken = interval_routine("a", "agent-1", "2026-12-09T09:50:00.000Z");
        broken.timezone = "No/Such_Zone".into();
        backend.insert(broken);
        backend.insert(interval_routine("b", "agent-2", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        assert_eq!(backend.runs().iter().map(|run| run.routine_id.clone()).collect::<Vec<_>>(), vec!["b".to_string()]);
        let errors = hooks.errors.lock().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!((errors[0].0.as_str(), errors[0].2.as_deref()), ("routine_scheduler_failed", Some("agent-1")));
    }

    #[tokio::test]
    async fn a_changed_trigger_is_not_run() {
        // The routine changed between `due` and `get`: here the trigger id differs from the due entry.
        struct Racing(MemoryRoutineBackend);
        impl RoutineBackend for Racing {
            fn due(&self, n: i64, e: &HashSet<String>) -> Result<Vec<Due>, Cause> {
                let mut due = self.0.due(n, e)?;
                for entry in &mut due {
                    entry.trigger_id = "old-trigger".into();
                }
                Ok(due)
            }
            fn next_due_at(&self, e: &HashSet<String>) -> Result<Option<String>, Cause> {
                self.0.next_due_at(e)
            }
            fn get(&self, o: &str, r: &str) -> Result<Option<Routine>, Cause> {
                self.0.get(o, r)
            }
            fn create_run(&self, routine: &Routine, t: &str, s: &str) -> Result<Run, Cause> {
                self.0.create_run(routine, t, s)
            }
            fn complete_trigger(&self, r: &str, t: &str, n: i64) -> Result<(), Cause> {
                self.0.complete_trigger(r, t, n)
            }
            fn skip_occurrences(&self, r: &Routine, d: &str, s: &str, n: &str, why: &str) -> Result<(), Cause> {
                self.0.skip_occurrences(r, d, s, n, why)
            }
            fn advance_trigger(&self, r: &str, t: &str, n: &str) -> Result<(), Cause> {
                self.0.advance_trigger(r, t, n)
            }
        }
        let backend = Racing(MemoryRoutineBackend::new());
        backend.0.insert(interval_routine("a", "agent-1", "2026-12-09T10:00:00.000Z"));
        let hooks = Recorder::default();
        process_due(&backend, &hooks, at("2026-12-09T10:00:30.000Z"), &quiet).await;
        assert!(backend.0.runs().is_empty());
        assert!(hooks.changed.lock().unwrap().is_empty());
    }
}
