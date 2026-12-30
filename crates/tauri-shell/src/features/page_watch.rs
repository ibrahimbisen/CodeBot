//! The watch for an app window that froze. Every `PING_EVERY` a shown window's page runs a small script: it answers
//! only when its JavaScript runs, and it says how long the page waits for its next frame. After `STUCK_AFTER` without
//! an answer, or without a frame while the user is at the window, a sample of the page's process goes to the log
//! folder, the process ends and `renderer_recovery` loads the page again. The agents keep working. A page that answers
//! again during the sample stays. It also writes to the log when the main thread does not answer.
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use tauri::{AppHandle, Manager};

use super::{core_watch, health, low_memory, renderer_recovery, window_rebuild};

const PING_EVERY: Duration = Duration::from_secs(5);
const SLEPT_AFTER: Duration = Duration::from_secs(20);
const SLOW_AFTER: Duration = Duration::from_secs(10);
const STUCK_AFTER: Duration = Duration::from_secs(30);
const STUCK_AFTER_ON_LOW_MEMORY: Duration = Duration::from_secs(90);
const USER_AWAY_AFTER_SECONDS: u64 = 60;
const LOW_FREE_PERCENT: u64 = 10;
const RELOADS_MAX: usize = 3;
const RELOADS_WINDOW: Duration = Duration::from_secs(30 * 60);
const MAIN_SILENT_SAMPLE_AFTER: Duration = Duration::from_secs(30);
const RECHECK_WAIT: Duration = Duration::from_secs(3);
const END_WAIT: Duration = Duration::from_secs(10);

const PROBE: &str = r#"(() => {
  const beat = window.__codebotBeat || (window.__codebotBeat = { asked: 0 });
  const now = performance.now();
  if (document.visibilityState !== "visible") beat.asked = 0;
  else if (!beat.asked) {
    beat.asked = now;
    requestAnimationFrame(() => { beat.asked = 0; });
  }
  const blocked = !!document.body && getComputedStyle(document.body).pointerEvents === "none"
    && !document.querySelector("[role=dialog],[role=alertdialog],[role=menu],[role=listbox]");
  const visible = document.visibilityState === "visible";
  return { frameWaitMs: beat.asked ? Math.round(now - beat.asked) : 0, blocked, visible };
})()"#;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Beat {
    frame_wait_ms: u64,
    blocked: bool,
    visible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    NoAnswer,
    NoFrame,
}

impl Why {
    fn name(self) -> &'static str {
        match self {
            Self::NoAnswer => "the page runs no script",
            Self::NoFrame => "the page draws no frame",
        }
    }
}

type Inbox = Arc<Mutex<Option<Beat>>>;

struct Page {
    inbox: Inbox,
    answered_at: Instant,
    frame_wait: Duration,
    told_silent: bool,
    told_blocked: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Told {
    silent: Option<u64>,
    back: Option<u64>,
    blocked: bool,
    visible: bool,
}

impl Page {
    fn new(now: Instant) -> Self {
        Self {
            inbox: Inbox::default(),
            answered_at: now,
            frame_wait: Duration::ZERO,
            told_silent: false,
            told_blocked: false,
        }
    }

    fn take(&mut self, now: Instant) -> Told {
        let beat = self.inbox.lock().unwrap_or_else(PoisonError::into_inner).take();
        let silent = now.saturating_duration_since(self.answered_at);
        let mut told = Told::default();
        match beat {
            Some(beat) => {
                if std::mem::take(&mut self.told_silent) {
                    told.back = Some(silent.as_secs());
                }
                told.blocked = beat.blocked && !self.told_blocked;
                self.told_blocked = beat.blocked;
                self.answered_at = now;
                self.frame_wait = Duration::from_millis(beat.frame_wait_ms);
            }
            None if silent >= SLOW_AFTER && !self.told_silent => {
                self.told_silent = true;
                told.silent = Some(silent.as_secs());
            }
            None => {}
        }
        told
    }

    fn troubled(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.answered_at) >= SLOW_AFTER || self.frame_wait >= SLOW_AFTER
    }

    fn stuck(&self, now: Instant, user_here: bool, after: Duration) -> Option<(Why, u64)> {
        let silent = now.saturating_duration_since(self.answered_at);
        if silent >= after {
            return Some((Why::NoAnswer, silent.as_secs()));
        }
        (user_here && self.frame_wait >= after).then(|| (Why::NoFrame, self.frame_wait.as_secs()))
    }
}

#[derive(Default)]
struct Reloads(Vec<Instant>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Help {
    Reload,
    NewWindows,
    Wait,
}

impl Reloads {
    fn next(&mut self, now: Instant, windows: bool) -> Help {
        self.0.retain(|at| now.saturating_duration_since(*at) < RELOADS_WINDOW);
        if self.0.len() >= RELOADS_MAX {
            return Help::Wait;
        }
        self.0.push(now);
        if windows && self.0.len() > 1 { Help::NewWindows } else { Help::Reload }
    }
}

#[derive(Default)]
struct State {
    pages: HashMap<String, Page>,
    recovering: HashSet<String>,
    reloads: Reloads,
}

#[derive(Clone, Default)]
struct Watch(Arc<Mutex<State>>);

impl Watch {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub fn start(app: &AppHandle) {
    let watch = Watch::default();
    app.manage(watch.clone());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let main_thread_waits = Arc::new(AtomicBool::new(false));
        let mut ticked_at = SystemTime::now();
        let mut blocked_since: Option<Instant> = None;
        let mut sampled_main = false;
        loop {
            tokio::time::sleep(PING_EVERY).await;
            let slept = ticked_at.elapsed().is_ok_and(|gap| gap > SLEPT_AFTER);
            ticked_at = SystemTime::now();
            if slept {
                watch.lock().pages.clear();
                blocked_since = None;
                continue;
            }
            if main_thread_waits.load(Ordering::SeqCst) {
                let since = blocked_since.get_or_insert_with(Instant::now);
                let silent = since.elapsed() + PING_EVERY;
                if silent >= MAIN_SILENT_SAMPLE_AFTER && !std::mem::replace(&mut sampled_main, true) {
                    tracing::warn!(
                        seconds = silent.as_secs(),
                        "The main thread does not answer. No window and no connection gets a message."
                    );
                    let file = logs(&app).join("main-stuck-sample.txt");
                    std::thread::spawn(move || core_watch::sample_process(std::process::id(), &file));
                }
                watch.lock().pages.clear();
                continue;
            }
            if let Some(since) = blocked_since.take().filter(|_| std::mem::take(&mut sampled_main)) {
                tracing::warn!(seconds = since.elapsed().as_secs(), "The main thread answers again.");
            }
            main_thread_waits.store(true, Ordering::SeqCst);
            let now = Instant::now();
            let troubled = watch.lock().pages.values().any(|page| page.troubled(now));
            let low = troubled && low_on_memory().await;
            let user_here = crate::shell::test_mode()
                || codebot_os::idle::idle_seconds().is_ok_and(|seconds| seconds < USER_AWAY_AFTER_SECONDS);
            let (handle, watch, waits) = (app.clone(), watch.clone(), main_thread_waits.clone());
            let _ = app.run_on_main_thread(move || {
                waits.store(false, Ordering::SeqCst);
                ping(&handle, &watch, user_here, low);
            });
        }
    });
}

fn logs(app: &AppHandle) -> PathBuf {
    crate::user_data_dir(app).join("logs").join("main")
}

async fn low_on_memory() -> bool {
    let memory = codebot_os::machine::read_memory().await;
    memory.is_some_and(|memory| {
        low_memory::free_percent(memory.available_bytes, memory.total_bytes).is_some_and(|free| free < LOW_FREE_PERCENT)
            || health::swaps_heavily(memory.total_bytes)
    })
}

fn shows(window: &tauri::Window) -> bool {
    crate::shell::test_mode() || (window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true))
}

fn ask(page: &tauri::Webview, inbox: &Inbox) {
    let inbox = inbox.clone();
    let answered = move |answer: String| {
        if let Ok(beat) = serde_json::from_str::<Beat>(&answer) {
            *inbox.lock().unwrap_or_else(PoisonError::into_inner) = Some(beat);
        }
    };
    if let Err(error) = page.eval_with_callback(PROBE, answered) {
        tracing::debug!(window = %page.label(), %error, "The page was not asked");
    }
}

fn ping(app: &AppHandle, watch: &Watch, user_here: bool, low: bool) {
    if window_rebuild::runs() {
        watch.lock().pages.clear();
        return;
    }
    let after = if low { STUCK_AFTER_ON_LOW_MEMORY } else { STUCK_AFTER };
    for (label, webview) in app.webviews() {
        if !renderer_recovery::recovers(&label) || watch.lock().recovering.contains(&label) {
            continue;
        }
        let window = webview.window();
        let now = Instant::now();
        let mut state = watch.lock();
        if !shows(&window) || renderer_recovery::page_stopped_or_loading(app, &label) {
            state.pages.remove(&label);
            continue;
        }
        let page = state.pages.entry(label.clone()).or_insert_with(|| Page::new(now));
        let told = page.take(now);
        if let Some(seconds) = told.silent {
            tracing::warn!(window = %label, seconds, low_memory = low, "The page of a window did not answer.");
        }
        if let Some(seconds) = told.back {
            tracing::warn!(window = %label, seconds, "The page of a window answers again.");
        }
        if told.blocked {
            tracing::warn!(window = %label, "The page of a window takes no presses and shows no dialog.");
        }
        let looks = user_here && (crate::shell::test_mode() || window.is_focused().unwrap_or(false));
        let Some((why, seconds)) = page.stuck(now, looks, after) else {
            ask(&webview, &page.inbox);
            continue;
        };
        state.pages.remove(&label);
        let help = state.reloads.next(now, cfg!(windows));
        drop(state);
        tracing::warn!(window = %label, seconds, why = why.name(), low_memory = low, "A window is frozen.");
        if help == Help::NewWindows {
            window_rebuild::start(app, window_rebuild::Why::PageStaysFrozen);
            return;
        }
        if help == Help::Reload {
            watch.lock().recovering.insert(label.clone());
            let (app, watch) = (app.clone(), watch.clone());
            tauri::async_runtime::spawn(async move {
                recover(&app, &label, why, after).await;
                watch.lock().recovering.remove(&label);
            });
        } else {
            tracing::warn!(window = %label, "The window started again too often. It stays as it is.");
        }
    }
}

async fn recover(app: &AppHandle, label: &str, why: Why, after: Duration) {
    let Some(page) = app.get_webview(label) else { return };
    if let Some(pid) = renderer_recovery::page_process(app, label).await {
        let file = logs(app).join("window-stuck-sample.txt");
        let _ = tokio::task::spawn_blocking(move || core_watch::sample_process(pid, &file)).await;
    }
    let inbox = Inbox::default();
    let asked = inbox.clone();
    let _ = app.run_on_main_thread(move || ask(&page, &asked));
    tokio::time::sleep(RECHECK_WAIT).await;
    let beat = inbox.lock().unwrap_or_else(PoisonError::into_inner).take();
    let works = beat.is_some_and(|beat| why == Why::NoAnswer || Duration::from_millis(beat.frame_wait_ms) < after);
    if works {
        tracing::warn!(window = %label, frame_wait_ms = beat.map(|beat| beat.frame_wait_ms), visible = beat.map(|beat| beat.visible), "The window works again, so it does not start again.");
        return;
    }
    tracing::warn!(window = %label, "The window starts again. The agents keep working.");
    renderer_recovery::end_stuck_page(app, label);
    tokio::time::sleep(END_WAIT).await;
}

pub fn note_at_quit(app: &AppHandle) {
    let Some(watch) = app.try_state::<Watch>() else { return };
    let now = Instant::now();
    let swap_mb = health::swap_used_mb();
    for (label, page) in &watch.lock().pages {
        tracing::info!(
            window = %label,
            seconds_since_answer = now.saturating_duration_since(page.answered_at).as_secs(),
            frame_wait_ms = page.frame_wait.as_millis() as u64,
            swap_mb,
            "The state of a window at the quit."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn answer(page: &Page, frame_wait_ms: u64) {
        *page.inbox.lock().unwrap() = Some(Beat { frame_wait_ms, blocked: false, visible: true });
    }

    #[test]
    fn a_silent_page_is_told_once_then_frozen_after_the_limit() {
        let start = Instant::now();
        let mut page = Page::new(start);
        assert_eq!(page.take(start + seconds(5)), Told::default());
        assert!(!page.troubled(start + seconds(5)) && page.troubled(start + seconds(10)));
        assert_eq!(page.take(start + seconds(10)).silent, Some(10));
        assert_eq!(page.take(start + seconds(15)), Told::default());
        assert_eq!(page.stuck(start + seconds(29), true, STUCK_AFTER), None);
        assert_eq!(page.stuck(start + seconds(30), false, STUCK_AFTER), Some((Why::NoAnswer, 30)));
        assert_eq!(page.stuck(start + seconds(30), false, STUCK_AFTER_ON_LOW_MEMORY), None);
    }

    #[test]
    fn a_page_that_is_slow_for_a_moment_stays() {
        let start = Instant::now();
        let mut page = Page::new(start);
        assert_eq!(page.take(start + seconds(25)).silent, Some(25));
        answer(&page, 0);
        assert_eq!(page.take(start + seconds(28)).back, Some(28));
        assert_eq!(page.stuck(start + seconds(40), true, STUCK_AFTER), None);
    }

    #[test]
    fn a_page_without_frames_is_frozen_only_while_the_user_is_there() {
        let start = Instant::now();
        let mut page = Page::new(start);
        answer(&page, 31_000);
        page.take(start + seconds(35));
        assert_eq!(page.stuck(start + seconds(35), true, STUCK_AFTER), Some((Why::NoFrame, 31)));
        assert_eq!(page.stuck(start + seconds(35), false, STUCK_AFTER), None);
    }

    #[test]
    fn a_window_starts_again_at_most_three_times_in_half_an_hour() {
        let start = Instant::now();
        let mut reloads = Reloads::default();
        assert!((0..3).all(|minute| reloads.next(start + seconds(minute * 60), false) == Help::Reload));
        assert_eq!(reloads.next(start + seconds(200), false), Help::Wait);
        assert_eq!(reloads.next(start + RELOADS_WINDOW + seconds(1), false), Help::Reload);
    }

    #[test]
    fn on_windows_a_page_that_stays_frozen_after_one_reload_gets_new_windows() {
        let start = Instant::now();
        let mut reloads = Reloads::default();
        assert_eq!(reloads.next(start, true), Help::Reload);
        assert_eq!(reloads.next(start + seconds(150), true), Help::NewWindows);
        assert_eq!(reloads.next(start + seconds(300), true), Help::NewWindows);
        assert_eq!(reloads.next(start + seconds(450), true), Help::Wait);
        assert_eq!(reloads.next(start + RELOADS_WINDOW + seconds(150), true), Help::NewWindows);
    }

    #[test]
    fn the_answer_of_the_probe_is_read() {
        let beat: Beat = serde_json::from_str(r#"{"frameWaitMs":12,"blocked":true,"visible":true}"#).unwrap();
        assert_eq!(beat, Beat { frame_wait_ms: 12, blocked: true, visible: true });
    }
}
