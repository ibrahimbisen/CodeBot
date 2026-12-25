//! The hidden reload of the main window in the Tauri shell: the driver of `followHiddenReload`
//! (`codebot_workspace_app::hidden_reload::Watch`) and the `hidden-reload:answer` handler. Electron:
//! `src/main/main-window-hidden-reload.ts`, `main-window.ts` (`canReload`, `reloadInNewRenderer`) and
//! `ipc/hidden-reload-handlers.ts`.
//!
//! The driver runs the watch's interval every `checkMs` and the open request's time limit (the interval first when
//! both are due), adopts the main window when it appears (a new watch per window, as Electron makes one per window),
//! forgets the request on focus (`focus`) and ends the watch when the window is destroyed (`closed`).
//!
//! Known differences: Tauri has no `show`/`restore` window events (the check sees a shown window itself, and the
//! answer checks the window again before a reload), no `isCurrentlyAudible` (no `audio` blocker) and no Computer Use
//! highlight yet (no `computer-use` blocker).
use crate::features::renderer_recovery::{can_reload_main, main_page_busy, main_page_navigated_at, reload_main_in_new_process};
use codebot_core::channels::hidden_reload::watch::{self as logic, Answer, Host, Level, Policy, Watch};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, WindowEvent};

pub const ANSWER_CHANNEL: &str = logic::ANSWER_CHANNEL;

const MAIN: &str = crate::shell::MAIN_LABEL;
/// How often the driver looks for a main window when it has none.
const ADOPT_POLL: Duration = Duration::from_secs(1);

/// The policy now (`hiddenReloadPolicy()`): the environment, and the packaged flag of the build.
fn policy() -> Option<Policy> {
    logic::read_policy(|name| std::env::var(name).ok(), !tauri::is_dev() && !crate::shell::test_mode())
}

struct Watched {
    watch: Watch,
    epoch: u64,
    navigated: Option<Instant>,
}

/// The driver's state (app state `Shared`).
struct State {
    origin: Instant,
    epochs: AtomicU64,
    current: Mutex<Option<Watched>>,
}

struct Shared(Arc<State>);

impl State {
    /// Milliseconds since the driver started (the watch's clock).
    fn millis(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.origin).as_secs_f64() * 1_000.0
    }

    fn now(&self) -> f64 {
        self.millis(Instant::now())
    }

    fn instant(&self, millis: f64) -> tokio::time::Instant {
        tokio::time::Instant::from_std(self.origin + Duration::from_secs_f64(millis.max(0.0) / 1_000.0))
    }

    /// Runs `work` on the watch of window `epoch`, if it is still the current one.
    fn with_epoch(&self, epoch: u64, work: impl FnOnce(&mut Watch)) {
        let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(watched) = current.as_mut().filter(|watched| watched.epoch == epoch) {
            work(&mut watched.watch);
        }
    }
}

/// The main window, the app and the effects as the watch sees them.
struct ShellHost {
    app: AppHandle,
    state: Arc<State>,
    epoch: u64,
}

impl Host for ShellHost {
    fn policy(&self) -> Option<Policy> {
        policy()
    }

    fn window_destroyed(&self) -> bool {
        self.app.get_webview_window(MAIN).is_none()
    }

    fn hidden(&self) -> bool {
        let Some(window) = self.app.get_webview_window(MAIN) else { return true };
        !window.is_visible().unwrap_or(true) || window.is_minimized().unwrap_or(false)
    }

    fn page_busy(&self) -> bool {
        self.window_destroyed() || main_page_busy(&self.app)
    }

    fn can_reload(&self) -> bool {
        can_reload_main(&self.app)
    }

    /// `hiddenReloadBlockers` of `index.ts`.
    fn app_blockers(&self) -> Vec<String> {
        let mut blockers = Vec::new();
        if !crate::features::working_agents(&self.app).is_empty() {
            blockers.push("agents-working".to_owned());
        }
        if crate::browser::visible(&self.app) {
            blockers.push("browser".to_owned());
        }
        blockers
    }

    fn audible(&self) -> bool {
        false
    }

    fn devtools_open(&self) -> bool {
        self.app.get_webview_window(MAIN).is_some_and(|window| window.is_devtools_open())
    }

    fn new_request_id(&mut self) -> String {
        random_uuid()
    }

    fn send_request(&mut self, request_id: &str) -> bool {
        crate::shell::emit_to_main_window(&self.app, logic::REQUEST_EVENT, json!({ "requestId": request_id })).is_ok()
    }

    fn reload(&mut self) {
        let (app, state, epoch) = (self.app.clone(), Arc::clone(&self.state), self.epoch);
        tauri::async_runtime::spawn(async move {
            let result = reload_main_in_new_process(&app).await;
            let mut host = ShellHost { app, state: Arc::clone(&state), epoch };
            state.with_epoch(epoch, |watch| watch.reload_settled(result, &mut host));
        });
    }

    fn log(&mut self, level: Level, message: &str, fields: Value) {
        match level {
            Level::Info => tracing::info!(target: "main-window-hidden-reload", %fields, "{message}"),
            Level::Warn => tracing::warn!(target: "main-window-hidden-reload", %fields, "{message}"),
        }
    }
}

/// `randomUUID()`: a version 4 id from 128 random bits (the process's random hash keys).
fn random_uuid() -> String {
    use std::hash::{BuildHasher, RandomState};
    let mut bytes = [0_u8; 16];
    for (index, chunk) in bytes.chunks_mut(8).enumerate() {
        let value = RandomState::new().hash_one((index, Instant::now()));
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    uuid::Builder::from_random_bytes(bytes).into_uuid().to_string()
}

/// Starts the driver when the policy is on (Electron: no watch when `hiddenReloadPolicy()` is null at the start).
pub fn start(app: &AppHandle) {
    let Some(start) = policy() else { return };
    let state = Arc::new(State { origin: Instant::now(), epochs: AtomicU64::new(0), current: Mutex::new(None) });
    app.manage(Shared(Arc::clone(&state)));
    tauri::async_runtime::spawn(drive(app.clone(), state, start.check_ms));
}

/// A new watch for the main window, if there is one: its interval starts now.
fn adopt(app: &AppHandle, state: &Arc<State>) -> bool {
    let Some(window) = app.get_webview_window(MAIN) else { return false };
    let epoch = state.epochs.fetch_add(1, Ordering::Relaxed) + 1;
    let watched = Watched { watch: Watch::new(state.now()), epoch, navigated: main_page_navigated_at(app) };
    *state.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(watched);
    let events = Arc::clone(state);
    window.on_window_event(move |event| match event {
        WindowEvent::Focused(true) => events.with_epoch(epoch, Watch::shown),
        WindowEvent::Destroyed => {
            let mut current = events.current.lock().unwrap_or_else(|e| e.into_inner());
            if current.as_ref().is_some_and(|watched| watched.epoch == epoch) {
                if let Some(watched) = current.as_mut() {
                    watched.watch.closed();
                }
                *current = None;
            }
        }
        _ => {}
    });
    true
}

/// One tick of the interval: a navigation since the last step first (`did-navigate`), then `check`.
fn check(app: &AppHandle, state: &Arc<State>) {
    let now = state.now();
    let navigated = main_page_navigated_at(app);
    let mut current = state.current.lock().unwrap_or_else(|e| e.into_inner());
    let Some(watched) = current.as_mut() else { return };
    if let Some(at) = navigated.filter(|at| watched.navigated.is_none_or(|seen| *at > seen)) {
        watched.navigated = Some(at);
        watched.watch.navigated(state.millis(at));
    }
    let mut host = ShellHost { app: app.clone(), state: Arc::clone(state), epoch: watched.epoch };
    watched.watch.check(now, &mut host);
}

fn answer_deadline(state: &State) -> Option<tokio::time::Instant> {
    let current = state.current.lock().unwrap_or_else(|e| e.into_inner());
    current.as_ref().and_then(|watched| watched.watch.answer_deadline()).map(|at| state.instant(at))
}

async fn drive(app: AppHandle, state: Arc<State>, check_ms: f64) {
    let period = Duration::from_secs_f64(check_ms / 1_000.0);
    let far = || tokio::time::Instant::now() + Duration::from_secs(86_400 * 365);
    let mut next_check: Option<tokio::time::Instant> = None;
    loop {
        let watching = state.current.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if !watching {
            next_check = None;
            if adopt(&app, &state) {
                next_check = Some(tokio::time::Instant::now() + period);
            } else {
                tokio::time::sleep(ADOPT_POLL).await;
                continue;
            }
        }
        let deadline = answer_deadline(&state);
        tokio::select! {
            biased;
            () = tokio::time::sleep_until(next_check.unwrap_or_else(far)), if next_check.is_some() => {
                next_check = next_check.map(|at| at + period);
                check(&app, &state);
            }
            () = tokio::time::sleep_until(deadline.unwrap_or_else(far)), if deadline.is_some() => {
                let now = state.now();
                let mut current = state.current.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(watched) = current.as_mut() {
                    watched.watch.answer_timeout(now);
                }
            }
        }
    }
}

/// `hidden-reload:answer`: from the main window only, a valid answer, given to the current window's watch.
pub fn answer(app: &AppHandle, label: &str, payload: &Value) -> Result<Value, String> {
    let reply: Answer = logic::answer_request(label == MAIN, payload).map_err(str::to_owned)?;
    if let Some(shared) = app.try_state::<Shared>() {
        let state = Arc::clone(&shared.0);
        let mut current = state.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(watched) = current.as_mut() {
            let mut host = ShellHost { app: app.clone(), state: Arc::clone(&state), epoch: watched.epoch };
            watched.watch.answer(&reply, &mut host);
        }
    }
    Ok(Value::Null)
}
