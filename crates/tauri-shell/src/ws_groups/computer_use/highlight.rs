//! The Computer Use highlight (`ComputerUseHighlightController`, `computer-use-highlight-window.ts`): one
//! click-through overlay window per display that frames the window the agent works in, with its title, the parts
//! other windows cover, and the agent's cursor. The page (`surface=computer-use-highlight`) draws what the event
//! `computer-use:highlight-placement` gives it.
//!
//! Each tick reads the target from the core (`computer-use:highlight-read`: the driver's live session and windows,
//! `readTarget` / `readPointer` / `idle`). Ticks run every 33 ms while a window is framed and every 250 ms while none
//! is; with no target, no overlay and no running turn they stop. Overlays hidden for 60 s are closed; a page that
//! failed to load is retried after 5 s. The windows are Electron's (`createComputerUseHighlightWindow`): transparent,
//! frameless, never focused, click-through, without shadow, in no task bar, above other windows and on every Space
//! (full-screen ones too on macOS), covering the display.
//!
//! Start: Electron starts the ticks on the driver's MCP server change, its warm-up and each `turn-started` event.
//! Here a wake check reads the core once a second while the ticks are stopped and starts them when the driver serves
//! its tools and a turn runs (up to a second later than Electron). Drawn only where Electron draws it
//! (`drawsComputerUseHighlight`: not on Linux with a separate agent display, not under Wayland). The test mode
//! (`CODEBOT_SHELL_TEST`) shows no overlay.
use crate::shell;
use codebot_remote::highlight::{self, Point, Rect};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::oneshot;

/// `IPC_ENDPOINTS.computerUse.highlightPlacement`.
pub const PLACEMENT_EVENT: &str = "computer-use:highlight-placement";
pub(super) const LABEL_PREFIX: &str = "computer-use-highlight-";
const DEFAULT_POLL: Duration = Duration::from_millis(33);
const SEARCH_POLL: Duration = Duration::from_millis(250);
const IDLE_OVERLAY: Duration = Duration::from_secs(60);
const LOAD_RETRY: Duration = Duration::from_secs(5);
/// The wake check while the ticks are stopped.
const WAKE_POLL: Duration = Duration::from_secs(1);
const PAGE_LOAD_LIMIT: Duration = Duration::from_secs(30);

/// A display: an id and its bounds in points (`HighlightDisplay`).
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub id: String,
    pub bounds: Rect,
}

struct Overlay {
    label: String,
    loaded: bool,
    bounds: Rect,
}

#[derive(Default)]
struct State {
    overlays: HashMap<String, Overlay>,
    target: Option<Value>,
    logged_window: Option<f64>,
    /// The tick interval while the ticks run (`#timer`).
    interval: Option<Duration>,
    hidden_at: Option<Instant>,
    load_failed_at: Option<Instant>,
    generation: u64,
    next_label: u64,
}

/// The controller (one per app).
pub struct Highlight {
    app: AppHandle,
    state: Mutex<State>,
}

impl Highlight {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `visible`: an overlay shows (a reason for the app not to sleep the display, `index.ts`).
    pub fn visible(&self) -> bool {
        let labels: Vec<String> = self.state().overlays.values().map(|overlay| overlay.label.clone()).collect();
        labels.iter().any(|label| self.app.get_webview_window(label).is_some_and(|w| w.is_visible().unwrap_or(false)))
    }

    /// `start()`: the ticks, unless they run.
    fn start(self: &Arc<Self>) {
        let generation = {
            let mut state = self.state();
            if state.interval.is_some() {
                return;
            }
            state.interval = Some(DEFAULT_POLL);
            state.generation
        };
        let highlight = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            loop {
                highlight.refresh().await;
                let interval = {
                    let state = highlight.state();
                    if state.generation != generation {
                        return;
                    }
                    match state.interval {
                        Some(interval) => interval,
                        None => return,
                    }
                };
                tokio::time::sleep(interval).await;
            }
        });
    }

    /// `stop()`: no ticks, overlays closed.
    fn stop(&self) {
        {
            let mut state = self.state();
            state.generation += 1;
            state.interval = None;
        }
        self.hide();
        self.retire_all();
    }

    /// `refresh()`: one tick; a failure hides the highlight.
    async fn refresh(self: &Arc<Self>) {
        if let Err(error) = self.tick().await {
            tracing::debug!(target: "computer-use-highlight", %error, "Computer Use highlight could not be placed");
            self.hide();
        }
    }

    async fn tick(self: &Arc<Self>) -> Result<(), String> {
        let (generation, previous) = {
            let state = self.state();
            (state.generation, state.target.clone())
        };
        let read = read(&self.app, previous).await?;
        let stale = || self.state().generation != generation;
        if stale() {
            return Ok(());
        }
        if read.get("active") != Some(&Value::Bool(true)) {
            // `onMcpServerChanged` with no MCP server: `computerUseHighlight.stop()`.
            self.stop();
            return Ok(());
        }
        let target = read.get("target").filter(|target| !target.is_null()).cloned();
        let pointer = read.get("pointer").and_then(point);
        let window_id = target.as_ref().and_then(|target| target["windowId"].as_f64());
        {
            let mut state = self.state();
            state.target = target.clone();
            if window_id != state.logged_window {
                state.logged_window = window_id;
                tracing::debug!(target: "computer-use-highlight", window = ?window_id, "Computer Use highlight moved");
            }
        }
        let Some(target) = target else {
            self.hide();
            let idle = read.get("idle") == Some(&Value::Bool(true));
            let mut state = self.state();
            if state.overlays.is_empty() && idle {
                state.interval = None;
            } else if state.interval.is_some() {
                state.interval = Some(SEARCH_POLL);
            }
            return Ok(());
        };
        {
            let mut state = self.state();
            if state.interval.is_some() {
                state.interval = Some(DEFAULT_POLL);
            }
        }
        let displays = displays(&self.app);
        let gone: Vec<String> = {
            let state = self.state();
            state.overlays.keys().filter(|id| !displays.iter().any(|display| &display.id == *id)).cloned().collect()
        };
        for id in gone {
            self.retire(&id);
        }
        let target = parse_target(&target).ok_or("The highlight target is not readable.")?;
        for display in &displays {
            let label = {
                let mut state = self.state();
                let exists = state
                    .overlays
                    .get(&display.id)
                    .is_some_and(|overlay| self.app.get_webview_window(&overlay.label).is_some());
                if !exists {
                    if state.load_failed_at.is_some_and(|at| at.elapsed() < LOAD_RETRY) {
                        continue;
                    }
                    state.next_label += 1;
                    let label = format!("{LABEL_PREFIX}{}", state.next_label);
                    state.overlays.insert(display.id.clone(), Overlay { label, loaded: false, bounds: display.bounds });
                }
                state.overlays[&display.id].label.clone()
            };
            let loaded = self.state().overlays.get(&display.id).is_some_and(|overlay| overlay.loaded);
            if !loaded {
                // A window whose page never loaded was retired (`load_failed`), so an unloaded overlay is a new one.
                let page = match create_window(&self.app, &label, display.bounds) {
                    Ok((_, page)) => page,
                    Err(error) => {
                        self.load_failed(&display.id, &label, stale());
                        return Err(error);
                    }
                };
                let loaded = match tokio::time::timeout(PAGE_LOAD_LIMIT, page).await {
                    Ok(Ok(())) => Ok(()),
                    _ => Err("The Computer Use highlight page did not load.".to_owned()),
                };
                if let Err(error) = loaded {
                    self.load_failed(&display.id, &label, stale());
                    return Err(error);
                }
                if stale() || self.app.get_webview_window(&label).is_none() {
                    return Ok(());
                }
                let mut state = self.state();
                if let Some(overlay) = state.overlays.get_mut(&display.id) {
                    overlay.loaded = true;
                }
                state.load_failed_at = None;
            }
            let Some(window) = self.app.get_webview_window(&label) else { continue };
            let moved = {
                let mut state = self.state();
                let overlay = state.overlays.get_mut(&display.id);
                match overlay {
                    Some(overlay) if overlay.bounds != display.bounds => {
                        overlay.bounds = display.bounds;
                        true
                    }
                    _ => false,
                }
            };
            if moved {
                set_bounds(&window, display.bounds);
            }
            self.place(&window, &target, display.bounds, pointer);
        }
        Ok(())
    }

    /// A page that did not load: retried after 5 s, its window closed.
    fn load_failed(&self, display: &str, label: &str, stale: bool) {
        let mut state = self.state();
        if !stale {
            state.load_failed_at = Some(Instant::now());
        }
        if state.overlays.get(display).is_some_and(|overlay| overlay.label == label) {
            drop(state);
            self.retire(display);
        }
    }

    /// `#place`.
    fn place(&self, window: &WebviewWindow, target: &highlight::Target, display: Rect, pointer: Option<Point>) {
        let placement = highlight::placement(target, display, pointer, highlight::CORNER_RADIUS);
        let _ = shell::emit_to_window(&self.app, window.label(), PLACEMENT_EVENT, placement);
        if !window.is_visible().unwrap_or(false) {
            show_inactive(window);
        }
        self.state().hidden_at = None;
    }

    /// `#hide`: hides the overlays; after 60 s hidden, closes them.
    fn hide(&self) {
        let labels: Vec<String> = {
            let mut state = self.state();
            state.target = None;
            let hidden_at = *state.hidden_at.get_or_insert_with(Instant::now);
            if hidden_at.elapsed() >= IDLE_OVERLAY {
                drop(state);
                self.retire_all();
                return;
            }
            state.overlays.values().map(|overlay| overlay.label.clone()).collect()
        };
        for label in labels {
            if let Some(window) = self.app.get_webview_window(&label)
                && window.is_visible().unwrap_or(false)
            {
                let _ = window.hide();
            }
        }
    }

    fn retire_all(&self) {
        let ids: Vec<String> = self.state().overlays.keys().cloned().collect();
        for id in ids {
            self.retire(&id);
        }
    }

    fn retire(&self, id: &str) {
        let overlay = self.state().overlays.remove(id);
        if let Some(window) = overlay.and_then(|overlay| self.app.get_webview_window(&overlay.label)) {
            let _ = window.destroy();
        }
    }
}

/// Starts the controller and its wake check (where the app draws the highlight).
pub fn start(app: &AppHandle) {
    if !draws_highlight(std::env::consts::OS, |name| std::env::var(name).ok()) {
        return;
    }
    let highlight = Arc::new(Highlight { app: app.clone(), state: Mutex::new(State::default()) });
    app.manage(Arc::clone(&highlight));
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(WAKE_POLL).await;
            if highlight.state().interval.is_some() {
                continue;
            }
            let Ok(read) = read(&highlight.app, None).await else { continue };
            if read.get("active") == Some(&Value::Bool(true)) && read.get("idle") == Some(&Value::Bool(false)) {
                highlight.start();
            }
        }
    });
}

/// `drawsComputerUseHighlight`: the agents share this display (`!hasSeparateAgentDisplay`), and on Linux the
/// windows are X11 ones (`usesX11Windows`).
pub fn draws_highlight(os: &str, variable: impl Fn(&str) -> Option<String>) -> bool {
    let present = |name: &str| variable(name).is_some_and(|value| !value.is_empty());
    if os != "linux" {
        return true;
    }
    let separate_agent_display = present("CODEBOT_AGENT_DISPLAY");
    let wayland = variable("GDK_BACKEND").as_deref() != Some("x11") && present("WAYLAND_DISPLAY");
    !separate_agent_display && !wayland
}

/// `computer-use:highlight-read` of the core, with this app's covering windows.
async fn read(app: &AppHandle, previous: Option<Value>) -> Result<Value, String> {
    let core =
        app.try_state::<Arc<crate::core::Core>>().map(|core| Arc::clone(&core)).ok_or("The core is not ready.")?;
    let covering: Vec<u64> = covering_window_ids(app).await.into_iter().collect();
    let params = json!({ "previous": previous, "ownCoveringWindowIds": covering });
    let read = core.request(codebot_core::channels::computer_use::HIGHLIGHT_READ, params).await.map_err(|e| e.message)?;
    crate::features::power::hold_display(read.get("holdDisplay") == Some(&Value::Bool(true)));
    Ok(read)
}

fn point(value: &Value) -> Option<Point> {
    Some(Point { x: value.get("x")?.as_f64()?, y: value.get("y")?.as_f64()? })
}

fn rect(value: &Value) -> Option<Rect> {
    let number = |key: &str| value.get(key).and_then(Value::as_f64);
    Some(Rect::new(number("x")?, number("y")?, number("width")?, number("height")?))
}

fn parse_target(value: &Value) -> Option<highlight::Target> {
    Some(highlight::Target {
        window_id: value.get("windowId")?.as_f64()?,
        title: value.get("title")?.as_str()?.to_owned(),
        bounds: rect(value.get("bounds")?)?,
        covered: value.get("covered")?.as_array()?.iter().filter_map(rect).collect(),
    })
}

/// `computerUseDisplays()`: every display, in points.
fn displays(app: &AppHandle) -> Vec<Display> {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|monitor| {
            let scale = monitor.scale_factor();
            let (position, size) = (monitor.position(), monitor.size());
            let bounds = Rect::new(
                (f64::from(position.x) / scale).round(),
                (f64::from(position.y) / scale).round(),
                (f64::from(size.width) / scale).round(),
                (f64::from(size.height) / scale).round(),
            );
            let id = format!("{}@{},{}", monitor.name().map(String::as_str).unwrap_or(""), position.x, position.y);
            Display { id, bounds }
        })
        .collect()
}

/// The windows of this app that can cover the agent's window: not the highlight, and not a Team WebRTC page, whose
/// window is on the screen but transparent.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn can_cover(label: &str) -> bool {
    !label.starts_with(LABEL_PREFIX) && !crate::team_webrtc::is_page(label)
}

/// `computerUseCoveringWindowIds()`: the window numbers of this app's visible windows (not the overlays); macOS only
/// (the driver's window ids are `CGWindowID`s there).
async fn covering_window_ids(app: &AppHandle) -> HashSet<u64> {
    #[cfg(target_os = "macos")]
    {
        let windows: Vec<WebviewWindow> = app
            .webview_windows()
            .into_values()
            .filter(|window| can_cover(window.label()))
            .filter(|window| window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false))
            .collect();
        let (sender, receiver) = oneshot::channel();
        let read = app.run_on_main_thread(move || {
            let _ = sender.send(windows.iter().filter_map(macos::window_number).collect::<HashSet<u64>>());
        });
        if read.is_err() {
            return HashSet::new();
        }
        receiver.await.unwrap_or_default()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        HashSet::new()
    }
}

pub(super) fn page() -> String {
    format!("index.html?mode={}&surface=computer-use-highlight", shell::render_mode())
}

/// `createComputerUseHighlightWindow(bounds)` with `loadComputerUseHighlightRenderer`'s page; the receiver ends when
/// the page has loaded (dropped when the window goes first).
fn create_window(app: &AppHandle, label: &str, bounds: Rect) -> Result<(WebviewWindow, oneshot::Receiver<()>), String> {
    let (sender, receiver) = oneshot::channel::<()>();
    let sender = Mutex::new(Some(sender));
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page().into()))
        .title("CodeBot")
        .visible(false)
        .transparent(true)
        .decorations(false)
        .focused(false)
        .focusable(false)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .shadow(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .zoom_hotkeys_enabled(false)
        .background_color(tauri::window::Color(0, 0, 0, 0))
        .position(bounds.x, bounds.y)
        .inner_size(bounds.width, bounds.height)
        .on_page_load(move |_, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
                && let Some(sender) = sender.lock().unwrap_or_else(PoisonError::into_inner).take()
            {
                let _ = sender.send(());
            }
        });
    let builder = crate::test_render::builder_options(builder);
    let builder = crate::web_data::apply(app, builder);
    let builder = crate::features::app_window_builder(builder);
    let window = builder.build().map_err(|e| e.to_string())?;
    crate::test_render::order_in(&window);
    crate::features::navigation::guard(&window);
    let _ = window.set_ignore_cursor_events(true);
    #[cfg(target_os = "macos")]
    {
        let configured = window.clone();
        let _ = window.run_on_main_thread(move || macos::configure(&configured));
    }
    Ok((window, receiver))
}

fn set_bounds(window: &WebviewWindow, bounds: Rect) {
    let _ = window.set_position(tauri::LogicalPosition::new(bounds.x, bounds.y));
    let _ = window.set_size(tauri::LogicalSize::new(bounds.width, bounds.height));
}

/// `showInactive()`.
fn show_inactive(window: &WebviewWindow) {
    if shell::test_mode() {
        eprintln!("[shell-effect] {}", json!({ "effect": "show-window", "label": window.label() }));
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let shown = window.clone();
        let _ = window.run_on_main_thread(move || macos::order_front(&shown));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window.show();
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use objc2_app_kit::{NSWindow, NSWindowCollectionBehavior};
    use tauri::WebviewWindow;

    /// Main thread only (the callers use `run_on_main_thread`).
    fn with_ns_window<T>(window: &WebviewWindow, run: impl FnOnce(&NSWindow) -> T) -> Option<T> {
        let pointer = window.ns_window().ok()?;
        // SAFETY: Tauri gives the live `NSWindow` of this window; it is only used on this call.
        let ns_window = unsafe { (pointer as *const NSWindow).as_ref()? };
        Some(run(ns_window))
    }

    /// `type: "panel"`, `hiddenInMissionControl`, `setAlwaysOnTop(true, "floating")` and
    /// `setVisibleOnAllWorkspaces(true, { visibleOnFullScreen: true })`.
    pub fn configure(window: &WebviewWindow) {
        with_ns_window(window, |ns_window| {
            ns_window.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::IgnoresCycle
                    | NSWindowCollectionBehavior::Transient,
            );
            ns_window.setHidesOnDeactivate(false);
            ns_window.setHasShadow(false);
        });
    }

    /// Shows the window without making the app active (`showInactive`).
    pub fn order_front(window: &WebviewWindow) {
        with_ns_window(window, |ns_window| ns_window.orderFrontRegardless());
    }

    /// The `CGWindowID` of a window (`getMediaSourceId()`'s number).
    pub fn window_number(window: &WebviewWindow) -> Option<u64> {
        with_ns_window(window, |ns_window| u64::try_from(ns_window.windowNumber()).ok()).flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_the_user_cannot_see_covers_nothing() {
        assert!(can_cover(shell::MAIN_LABEL) && can_cover("chat-1"));
        assert!(!can_cover(crate::team_webrtc::LABEL) && !can_cover("team-webrtc-1"));
        assert!(!can_cover("computer-use-highlight-1"));
    }

    #[test]
    fn drawn_as_draws_computer_use_highlight() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned())
        };
        assert!(draws_highlight("macos", env(&[("CODEBOT_AGENT_DISPLAY", ":9")])));
        assert!(draws_highlight("windows", env(&[])));
        assert!(draws_highlight("linux", env(&[("DISPLAY", ":0")])));
        assert!(!draws_highlight("linux", env(&[("DISPLAY", ":0"), ("CODEBOT_AGENT_DISPLAY", ":9")])));
        assert!(!draws_highlight("linux", env(&[("WAYLAND_DISPLAY", "wayland-0")])));
        assert!(draws_highlight("linux", env(&[("WAYLAND_DISPLAY", "wayland-0"), ("GDK_BACKEND", "x11")])));
    }

    #[test]
    fn targets_read_back_from_the_core_answer() {
        let answer = json!({ "windowId": 4, "title": "Notes", "bounds": { "x": 1, "y": 2, "width": 300, "height": 200 },
            "covered": [{ "x": 1, "y": 2, "width": 3, "height": 4 }, { "x": "bad" }] });
        let target = parse_target(&answer).unwrap();
        assert_eq!((target.window_id, target.title.as_str()), (4.0, "Notes"));
        assert_eq!(target.bounds, Rect::new(1.0, 2.0, 300.0, 200.0));
        assert_eq!(target.covered, vec![Rect::new(1.0, 2.0, 3.0, 4.0)]);
        assert_eq!(parse_target(&json!({ "windowId": 4 })), None);
        assert_eq!(point(&json!({ "x": 1.5, "y": -2 })), Some(Point { x: 1.5, y: -2.0 }));
        assert_eq!(point(&Value::Null), None);
    }
}
