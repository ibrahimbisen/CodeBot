//! `RoutineTimer` of `src/backend/routine-timer.ts` on tokio: one task, one sleep, at most 60 s long.
//!
//! The task owns the sleep. `arm()` wakes it to compute a new delay from the earliest due time of all sources:
//! `max(0, min(dueAt - now, 60 s), lastFiredAt + 2 s - now)`. When the sleep ends before the due time (the wall
//! clock is behind), it arms again; otherwise it fires: every source gets `process_due(now, active)` in turn, the
//! `active` check turns false when the timer is suspended or held, and a failing source is reported as
//! `routine_scheduler_failed` and does not stop the others. After a pass the 2 s re-fire gap starts and the timer arms.
//!
//! Rules from `69bec9a41:docs/rust-migration/runtime-pattern.md`: the task is owned (`RoutineTimer::stop` joins it), it takes a
//! `CancellationToken`, and it ends when the token is cancelled, also in the middle of a pass.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::routines::{MAX_DELAY_MS, MIN_REFIRE_GAP_MS, earliest_due, timer_delay_ms};
use crate::schedule::parse_js_date;
use crate::scheduler::{BoxFuture, Cause};

/// One thing the timer wakes up for (`RoutineDueSource`): the routine scheduler, the channel routine scheduler, workflow triggers.
pub trait DueSource: Send + Sync {
    fn next_due_at(&self) -> Option<String>;
    /// Handle everything due at `now_ms`. `active` is false once the timer is suspended or held: stop early.
    fn process_due<'a>(
        &'a self,
        now_ms: i64,
        active: &'a (dyn Fn() -> bool + Sync),
    ) -> BoxFuture<'a, Result<(), Cause>>;
}

type Sources = dyn Fn() -> Vec<Arc<dyn DueSource>> + Send + Sync;
type OnError = dyn Fn(&str, &str) + Send + Sync;
type Clock = dyn Fn() -> i64 + Send + Sync;

/// The wall clock in epoch milliseconds (`Date.now()`).
pub fn system_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

struct Shared {
    suspended: AtomicBool,
    held: AtomicBool,
    wake: Notify,
}

impl Shared {
    fn paused(&self) -> bool {
        self.suspended.load(Ordering::SeqCst) || self.held.load(Ordering::SeqCst)
    }
}

/// The handle. Methods match the TS class: `arm`, `suspend`, `resume`, `hold`, `release`, `held`, `dispose` (`stop`).
pub struct RoutineTimer {
    shared: Arc<Shared>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
    sources: Arc<Sources>,
}

impl RoutineTimer {
    /// Starts the timer task on the current tokio runtime. `is_running` tells whether the app is up (the TS `isRunning`).
    pub fn start(
        sources: impl Fn() -> Vec<Arc<dyn DueSource>> + Send + Sync + 'static,
        is_running: impl Fn() -> bool + Send + Sync + 'static,
        on_error: impl Fn(&str, &str) + Send + Sync + 'static,
    ) -> Self {
        Self::start_with_clock(sources, is_running, on_error, system_clock, CancellationToken::new())
    }

    /// Like `start`, with a clock and a token (tests, and a supervisor that owns the root token).
    pub fn start_with_clock(
        sources: impl Fn() -> Vec<Arc<dyn DueSource>> + Send + Sync + 'static,
        is_running: impl Fn() -> bool + Send + Sync + 'static,
        on_error: impl Fn(&str, &str) + Send + Sync + 'static,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
        cancel: CancellationToken,
    ) -> Self {
        let shared =
            Arc::new(Shared { suspended: AtomicBool::new(false), held: AtomicBool::new(false), wake: Notify::new() });
        let sources: Arc<Sources> = Arc::new(sources);
        let runner = Runner {
            shared: Arc::clone(&shared),
            sources: Arc::clone(&sources),
            is_running: Box::new(is_running),
            on_error: Box::new(on_error),
            clock: Box::new(clock),
        };
        let token = cancel.clone();
        let task = tokio::spawn(async move { runner.run(token).await });
        Self { shared, cancel, task: Some(task), sources }
    }

    /// Compute the delay again (a routine changed, the timer was released, the app started).
    pub fn arm(&self) {
        self.shared.wake.notify_one();
    }

    /// `nextDueAt`: the earliest due time across the sources.
    pub fn next_due_at(&self) -> Option<String> {
        earliest_due(&(self.sources)().iter().map(|source| source.next_due_at()).collect::<Vec<_>>())
    }

    pub fn suspend(&self) {
        self.shared.suspended.store(true, Ordering::SeqCst);
        self.shared.wake.notify_one();
    }

    pub fn resume(&self) {
        self.shared.suspended.store(false, Ordering::SeqCst);
        self.arm();
    }

    pub fn hold(&self) {
        self.shared.held.store(true, Ordering::SeqCst);
        self.shared.wake.notify_one();
    }

    pub fn release(&self) {
        self.shared.held.store(false, Ordering::SeqCst);
        self.arm();
    }

    pub fn held(&self) -> bool {
        self.shared.held.load(Ordering::SeqCst)
    }

    /// `dispose`: cancel the task and wait for it.
    pub async fn stop(mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for RoutineTimer {
    fn drop(&mut self) {
        // A timer that is dropped without `stop` still ends its task.
        self.cancel.cancel();
    }
}

struct Runner {
    shared: Arc<Shared>,
    sources: Arc<Sources>,
    is_running: Box<dyn Fn() -> bool + Send + Sync>,
    on_error: Box<OnError>,
    clock: Box<Clock>,
}

impl Runner {
    async fn run(self, cancel: CancellationToken) {
        let mut last_fired: Option<Instant> = None;
        loop {
            let plan = self.plan(last_fired);
            let wait = async {
                match &plan {
                    Some(plan) => tokio::time::sleep(plan.delay).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.shared.wake.notified() => continue,
                () = wait => {}
            }
            let Some(plan) = plan else { continue };
            if (self.clock)() < plan.due_at_ms {
                continue;
            }
            let fire = self.fire();
            tokio::select! {
                () = cancel.cancelled() => return,
                () = fire => {}
            }
            last_fired = Some(Instant::now());
        }
    }

    /// `arm()`: no timer while paused or not running, or when nothing is due.
    fn plan(&self, last_fired: Option<Instant>) -> Option<Plan> {
        if self.shared.paused() || !(self.is_running)() {
            return None;
        }
        let sources = (self.sources)();
        let earliest = earliest_due(&sources.iter().map(|source| source.next_due_at()).collect::<Vec<_>>())?;
        let now = (self.clock)();
        let refire_gap_ms = last_fired.map_or(i64::MIN, |at| {
            let since = i64::try_from(at.elapsed().as_millis()).unwrap_or(i64::MAX);
            MIN_REFIRE_GAP_MS - since
        });
        // A text that does not parse is `NaN` in TS: its timer fires at once (and then again every millisecond, since
        // `Math.max` with `NaN` drops the re-fire gap). Here it fires too, so the other sources still run, but the
        // 2 s gap holds. Waiting for it instead would stop every source until something re-arms the timer.
        let due_at_ms = parse_js_date(&earliest).unwrap_or(i64::MIN);
        let delay_ms = timer_delay_ms(due_at_ms.max(now - MAX_DELAY_MS), now, refire_gap_ms)
            .clamp(0, MAX_DELAY_MS.max(MIN_REFIRE_GAP_MS));
        Some(Plan { due_at_ms, delay: Duration::from_millis(u64::try_from(delay_ms).unwrap_or(0)) })
    }

    async fn fire(&self) {
        let now = (self.clock)();
        let active = || !self.shared.paused();
        for source in (self.sources)() {
            if self.shared.paused() {
                break;
            }
            if let Err(cause) = source.process_due(now, &active).await {
                (self.on_error)("routine_scheduler_failed", &cause);
            }
        }
    }
}

struct Plan {
    due_at_ms: i64,
    delay: Duration,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    const BASE: i64 = 1_800_000_000_000;

    /// A wall clock that follows tokio's (paused) time.
    fn clock() -> impl Fn() -> i64 + Send + Sync + 'static {
        let start = Instant::now();
        move || BASE + i64::try_from(start.elapsed().as_millis()).unwrap_or(0)
    }

    struct Source {
        due: Mutex<Option<String>>,
        passes: AtomicUsize,
        times: Mutex<Vec<i64>>,
        fails: AtomicBool,
        clear_on_pass: bool,
    }

    impl Source {
        fn new(due: Option<i64>, clear_on_pass: bool) -> Arc<Self> {
            Arc::new(Self {
                due: Mutex::new(due.map(crate::schedule::to_iso)),
                passes: AtomicUsize::new(0),
                times: Mutex::new(Vec::new()),
                fails: AtomicBool::new(false),
                clear_on_pass,
            })
        }
        fn set_due(&self, due: Option<i64>) {
            *self.due.lock().unwrap() = due.map(crate::schedule::to_iso);
        }
    }

    impl DueSource for Source {
        fn next_due_at(&self) -> Option<String> {
            self.due.lock().unwrap().clone()
        }
        fn process_due<'a>(
            &'a self,
            now_ms: i64,
            _active: &'a (dyn Fn() -> bool + Sync),
        ) -> BoxFuture<'a, Result<(), Cause>> {
            Box::pin(async move {
                self.passes.fetch_add(1, Ordering::SeqCst);
                self.times.lock().unwrap().push(now_ms);
                if self.clear_on_pass {
                    *self.due.lock().unwrap() = None;
                }
                if self.fails.load(Ordering::SeqCst) { Err("boom".into()) } else { Ok(()) }
            })
        }
    }

    fn timer_for(source: &Arc<Source>, errors: &Arc<Mutex<Vec<(String, String)>>>) -> RoutineTimer {
        timer_for_all(&[source], errors)
    }

    fn timer_for_all(sources: &[&Arc<Source>], errors: &Arc<Mutex<Vec<(String, String)>>>) -> RoutineTimer {
        let list: Vec<Arc<dyn DueSource>> =
            sources.iter().map(|source| Arc::clone(source) as Arc<dyn DueSource>).collect();
        let errors = Arc::clone(errors);
        RoutineTimer::start_with_clock(
            move || list.clone(),
            || true,
            move |code, cause| errors.lock().unwrap().push((code.into(), cause.into())),
            clock(),
            CancellationToken::new(),
        )
    }

    async fn advance(ms: u64) {
        tokio::time::advance(Duration::from_millis(ms)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn fires_when_a_routine_is_due() {
        let source = Source::new(Some(BASE + 5_000), true);
        let errors = Arc::default();
        let timer = timer_for(&source, &errors);
        advance(1).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 0);
        advance(4_998).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 0, "not yet due");
        advance(5).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 1);
        assert!(source.times.lock().unwrap()[0] >= BASE + 5_000);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn waits_at_most_a_minute_and_arms_again() {
        // Due in 150 s: the timer wakes at 60 s and 120 s without a pass, then fires at 150 s.
        let source = Source::new(Some(BASE + 150_000), true);
        let timer = timer_for(&source, &Arc::default());
        advance(130_000).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 0);
        advance(20_100).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 1);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn keeps_two_seconds_between_passes() {
        // The source stays due: passes come 2 s apart, not in a tight loop.
        let source = Source::new(Some(BASE), false);
        let timer = timer_for(&source, &Arc::default());
        advance(1).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 1);
        advance(1_000).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 1);
        advance(1_100).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 2);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn suspend_and_hold_stop_the_timer_and_release_starts_it() {
        let source = Source::new(Some(BASE + 1_000), true);
        let timer = timer_for(&source, &Arc::default());
        timer.suspend();
        advance(5_000).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 0);
        timer.hold();
        timer.resume();
        advance(5_000).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 0, "still held");
        assert!(timer.held());
        timer.release();
        advance(1).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 1);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn arm_picks_up_an_earlier_due_time() {
        let source = Source::new(Some(BASE + 50_000), true);
        let timer = timer_for(&source, &Arc::default());
        advance(10).await;
        source.set_due(Some(BASE + 3_000));
        timer.arm();
        advance(3_000).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 1);
        assert_eq!(timer.next_due_at(), None);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_failing_source_is_reported_and_the_next_one_still_runs() {
        let first = Source::new(Some(BASE), true);
        first.fails.store(true, Ordering::SeqCst);
        let second = Source::new(Some(BASE), true);
        let list: Vec<Arc<dyn DueSource>> =
            vec![first.clone() as Arc<dyn DueSource>, second.clone() as Arc<dyn DueSource>];
        let errors: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let sink = Arc::clone(&errors);
        let timer = RoutineTimer::start_with_clock(
            move || list.clone(),
            || true,
            move |code, cause| sink.lock().unwrap().push((code.into(), cause.into())),
            clock(),
            CancellationToken::new(),
        );
        advance(1).await;
        assert_eq!(first.passes.load(Ordering::SeqCst), 1);
        assert_eq!(second.passes.load(Ordering::SeqCst), 1);
        assert_eq!(*errors.lock().unwrap(), vec![("routine_scheduler_failed".to_string(), "boom".to_string())]);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_stopped_app_does_not_arm() {
        let source = Source::new(Some(BASE), true);
        let list: Vec<Arc<dyn DueSource>> = vec![source.clone() as Arc<dyn DueSource>];
        let running = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&running);
        let timer = RoutineTimer::start_with_clock(
            move || list.clone(),
            move || flag.load(Ordering::SeqCst),
            |_, _| {},
            clock(),
            CancellationToken::new(),
        );
        advance(10_000).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 0);
        running.store(true, Ordering::SeqCst);
        timer.arm();
        advance(1).await;
        assert_eq!(source.passes.load(Ordering::SeqCst), 1);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_due_text_that_does_not_parse_fires_with_the_gap_and_the_others_still_run() {
        // TS: `new Date("!bad")` is NaN, its timer fires at once. Waiting forever here would stop the other source.
        let broken = Source::new(None, false);
        *broken.due.lock().unwrap() = Some("!bad".into());
        let other = Source::new(Some(BASE + 60_000), true);
        let timer = timer_for_all(&[&broken, &other], &Arc::default());
        advance(1).await;
        assert_eq!(broken.passes.load(Ordering::SeqCst), 1);
        assert_eq!(other.passes.load(Ordering::SeqCst), 1, "every source gets the pass");
        advance(1_000).await;
        assert_eq!(broken.passes.load(Ordering::SeqCst), 1, "the 2 s gap holds, no tight loop");
        advance(1_100).await;
        assert_eq!(broken.passes.load(Ordering::SeqCst), 2);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_due_text_counts_as_nothing_due() {
        let empty = Source::new(None, false);
        *empty.due.lock().unwrap() = Some(String::new());
        let due = Source::new(Some(BASE + 5_000), true);
        let timer = timer_for_all(&[&empty, &due], &Arc::default());
        assert_eq!(timer.next_due_at(), Some(crate::schedule::to_iso(BASE + 5_000)));
        advance(4_000).await;
        assert_eq!(due.passes.load(Ordering::SeqCst), 0);
        advance(1_100).await;
        assert_eq!(due.passes.load(Ordering::SeqCst), 1);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_due_time_past_year_9999_does_not_starve_an_earlier_one() {
        // `+010000-…` sorts before `2027-…` as text; by time it is the later one.
        let far = Source::new(Some(253_402_300_800_001), false);
        let soon = Source::new(Some(BASE + 5_000), true);
        let timer = timer_for_all(&[&far, &soon], &Arc::default());
        assert_eq!(timer.next_due_at(), Some(crate::schedule::to_iso(BASE + 5_000)));
        advance(5_100).await;
        assert_eq!(soon.passes.load(Ordering::SeqCst), 1);
        timer.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_ends_the_task_in_the_middle_of_a_pass() {
        struct Slow;
        impl DueSource for Slow {
            fn next_due_at(&self) -> Option<String> {
                Some(crate::schedule::to_iso(BASE))
            }
            fn process_due<'a>(&'a self, _: i64, _: &'a (dyn Fn() -> bool + Sync)) -> BoxFuture<'a, Result<(), Cause>> {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(3_600)).await;
                    Ok(())
                })
            }
        }
        let list: Vec<Arc<dyn DueSource>> = vec![Arc::new(Slow)];
        let cancel = CancellationToken::new();
        let timer = RoutineTimer::start_with_clock(move || list.clone(), || true, |_, _| {}, clock(), cancel.clone());
        advance(10).await;
        cancel.cancel();
        timer.stop().await;
    }
}
