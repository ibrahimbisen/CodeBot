//! The Dynamic Island, the agent dock and browser Picture in Picture in the Tauri shell: transparent windows above the
//! other apps, ported from the Electron main process (`src/main/dynamic-island-window.ts`, `agent-dock-window.ts`,
//! `browser-picture-in-picture.ts` and their IPC handlers). The pages are the existing SolidJS surfaces
//! (`src/renderer/src/helper.tsx`), mounted by `web/src/overlays/surface.ts`.
//!
//! On by default, as in Electron: [`handles`] takes the channels of the `dynamicIsland`, `agentDock` and `browserDock`
//! groups and the Picture in Picture channels of the `browser` group, and the renderer uses the real preload groups
//! for them. `CODEBOT_TAURI_OVERLAYS=0` (or `false`, `off`, `no`) turns them off. The controllers (`island.rs`,
//! `dock.rs`, `pip.rs`, `browser_dock.rs`) are plain state machines over [`host::Host`]; every call into them runs on
//! the main thread through one job queue ([`Overlays::run`]), so a window event that AppKit sends while a job changes a
//! window waits for that job instead of re-entering it. The island's and dock's agent actions go to the core
//! (`agents.rs`).
pub mod agents;
pub mod browser_dock;
pub mod checks;
pub mod contract;
pub mod dock;
pub mod dock_seats;
pub mod geometry;
pub mod host;
pub mod island;
pub mod pip;
pub mod pointer;
pub mod screens;
mod tauri_host;

// The window settings of each system are open to the shell's other overlay-like windows (WS-B's Computer Use
// highlight): `macos::configure` (non-activating panel, level, spaces), `forward_pointer`; `windows_os` (tool window,
// no activation, shape); `linux::configure_overlay`, `set_input_shape`.
#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(windows)]
pub(crate) mod windows_os;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tokio::sync::oneshot;

use browser_dock::BrowserDock;
use contract::{DockAction, IslandAction, IslandPreference};
use dock::Dock;
use geometry::WindowKind;
use host::{Host, MAIN_LABEL, Timer};
use island::Island;
use pip::PictureInPicture;
use tauri_host::{HostData, TauriHost};

/// The switch of the overlay windows.
pub const FLAG_ENV: &str = "CODEBOT_TAURI_OVERLAYS";
pub const MENU_HIDE_ISLAND: &str = "overlay-hide-dynamic-island";
const DISPLAY_WATCH_MS: u64 = 1000;
const WAKE_GAP: Duration = Duration::from_secs(5);
/// `error.app.notReady`: the core has no agent service method for the action yet (`agents.rs`), as in Electron before
/// its services have started.
pub const TEXT_NOT_READY: &str = "CodeBot is not ready.";

/// The channels of the overlay windows: the Electron channels, and three of the shell (`shell:overlays-*`) for the
/// renderer shim and the test run.
pub const CHANNELS: &[&str] = &[
    "dynamic-island:get-preference",
    "dynamic-island:set-preference",
    "dynamic-island:publish-presentation",
    "dynamic-island:get-presentation",
    "dynamic-island:get-built-in-display-geometry",
    "dynamic-island:perform-action",
    "dynamic-island:perform-haptic",
    "dynamic-island:open-browser-takeover",
    "dynamic-island:set-interactive",
    "dynamic-island:set-input-region",
    "dynamic-island:set-xwayland",
    "agent-dock:publish-presentation",
    "agent-dock:get-presentation",
    "agent-dock:perform-action",
    "agent-dock:set-interactive",
    "agent-dock:set-input-region",
    "agent-dock:set-extent",
    "agent-dock:set-xwayland",
    "agent-dock:list-displays",
    "agent-dock:drag",
    "browser-dock:publish-presentation",
    "browser-dock:get-presentation",
    "browser-dock:perform-action",
    "browser-dock:set-frame",
    "browser:picture-in-picture-open",
    "browser:picture-in-picture-close",
    "browser:picture-in-picture-dock",
    "browser:picture-in-picture-hide",
    "shell:overlays-state",
    "shell:overlays-context-menu",
    "shell:overlays-report",
    "shell:overlays-reclaim",
];

/// Whether the overlay windows are on: yes, unless [`FLAG_ENV`] turns them off ([`enabled_from`]).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled_from(std::env::var(FLAG_ENV).ok().as_deref()))
}

/// On for every value but the false values of the app's switches (`0`, `false`, `off`, `no`).
pub fn enabled_from(value: Option<&str>) -> bool {
    !value.is_some_and(|value| ["0", "false", "off", "no"].contains(&value.trim().to_ascii_lowercase().as_str()))
}

/// Runs a script in an overlay window (the screenshot run hovers the island with it). Only a test build knows it.
const TEST_CHANNEL: &str = "shell:overlays-test-eval";

pub fn handles(channel: &str) -> bool {
    enabled() && (CHANNELS.contains(&channel) || (crate::shell::TEST_BUILD && channel == TEST_CHANNEL))
}

/// `dynamicIsland.available` (`app:get-info`, `app_info.rs`): the overlays are on and this system has a window kind
/// above other apps (`windowKind !== null`).
pub fn island_available() -> bool {
    enabled() && island_window_kind().is_some()
}

fn island_window_kind() -> Option<WindowKind> {
    window_kind().filter(|_| above_apps_support() != Some("no-compositor"))
}

/// `aboveAppsWindowKind`: an NSPanel on macOS, a tool window on Windows, an X11 window on Linux (none on Wayland).
fn window_kind() -> Option<WindowKind> {
    if cfg!(target_os = "macos") {
        Some(WindowKind::Panel)
    } else if cfg!(windows) {
        Some(WindowKind::Tool)
    } else {
        #[cfg(target_os = "linux")]
        if linux::x11_session() {
            return Some(WindowKind::X11);
        }
        None
    }
}

/// The facts of `aboveAppsScreenSupport` (Linux): the windows of the app are X11 windows (`usesX11Windows`), the
/// session is a Wayland one (`onXWayland` with X11 windows), the app is packaged, the session has an X display for
/// XWayland, and GTK picked Wayland by itself (`chromiumChoosesWayland`: `GDK_BACKEND` was not set by the user).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct AboveAppsFacts {
    pub x11: bool,
    pub wayland_session: bool,
    pub packaged: bool,
    pub x_display: bool,
    pub backend_chosen_by_gtk: bool,
}

/// `aboveAppsScreenSupport`: what the island and dock settings say about the windows above other apps on Linux.
/// `None` when they work. With X11 windows: `no-compositor` when no compositing manager runs (outside XWayland), as
/// the transparent windows would be black. With Wayland windows: `restart` when a start on XWayland gives them (a
/// packaged app with an X display that GTK did not pick by itself), else `unsupported`. `compositor` is asked only when
/// needed.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn above_apps_support_from(facts: AboveAppsFacts, compositor: impl FnOnce() -> bool) -> Option<&'static str> {
    if facts.x11 {
        return if facts.wayland_session || compositor() { None } else { Some("no-compositor") };
    }
    if facts.packaged && facts.x_display && facts.backend_chosen_by_gtk { Some("restart") } else { Some("unsupported") }
}

/// `aboveAppsSupport` of `app:get-info` for this system: Linux only.
pub fn above_apps_support() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        let facts = AboveAppsFacts {
            x11: linux::x11_session(),
            wayland_session: set("WAYLAND_DISPLAY") || std::env::var("XDG_SESSION_TYPE").is_ok_and(|value| value == "wayland"),
            packaged: crate::features::packaged(),
            x_display: set("DISPLAY"),
            backend_chosen_by_gtk: !set("GDK_BACKEND"),
        };
        above_apps_support_from(facts, linux::x11_compositor_running)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// `setAboveAppsXWayland` with `restart`: `relaunchApp(app, process.argv.slice(1))` and `app.quit()`. The marker file
/// makes the next start use XWayland (`before_start`).
#[cfg(target_os = "linux")]
fn restart_on_xwayland(app: &AppHandle, feature: &str) {
    tracing::info!("The {feature} shows above other apps, so CodeBot starts again on XWayland.");
    if let Some(early) = app.try_state::<crate::features::Early>() {
        early.life.request_relaunch(std::env::args().skip(1).collect());
    }
    crate::features::lifecycle::quit(app, "quit");
}

/// `readAppVariant`: `CODEBOT_APP_VARIANT`, else `dev` for a debug build and `production` for a release build.
fn app_variant() -> String {
    match std::env::var("CODEBOT_APP_VARIANT") {
        Ok(variant) if ["production", "dev", "preview"].contains(&variant.as_str()) => variant,
        _ if cfg!(debug_assertions) => "dev".into(),
        _ => "production".into(),
    }
}

/// What happened to a window, a page or a timer; handled on the main thread in [`Controllers::handle`].
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    PageStarted(String),
    PageLoaded(String),
    Moved(String),
    Resized(String),
    Blurred(String),
    Closed(String),
    MainMoved,
    MainClosed(String),
    MainLoaded,
    /// The web content process of a window ended (macOS; Electron `render-process-gone`).
    RendererGone(String),
    HideIsland,
    Timer(Timer),
}

pub struct Controllers {
    pub island: Island,
    pub dock: Dock,
    pub pip: PictureInPicture,
    pub browser_dock: BrowserDock,
    /// The XWayland markers (Linux).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    user_data: PathBuf,
    display_signature: String,
    last_watch: Option<Instant>,
}

impl Controllers {
    fn handle(&mut self, host: &TauriHost<'_>, event: Event) {
        match event {
            Event::PageStarted(label) => host.data.borrow_mut().page_started(&label),
            Event::PageLoaded(label) => {
                host.data.borrow_mut().page_loaded(&label);
                if label.starts_with(island::LABEL_PREFIX) {
                    self.island.on_loaded(host, &label);
                } else if label.starts_with(dock::LABEL_PREFIX) {
                    self.dock.on_loaded(host, &label);
                } else if label.starts_with(pip::LABEL_PREFIX) {
                    self.pip.on_loaded(host, &label);
                }
            }
            Event::Moved(label) => {
                if label.starts_with(island::LABEL_PREFIX) {
                    self.island.on_moved(host, &label);
                } else if label.starts_with(dock::LABEL_PREFIX) {
                    self.dock.on_moved(host, &label);
                } else {
                    self.pip.on_bounds_changed(host, &label);
                }
            }
            Event::Resized(label) => self.pip.on_bounds_changed(host, &label),
            Event::Blurred(label) => {
                if self.island.is_island(&label) {
                    self.island.on_blur(host, &label);
                }
            }
            Event::Closed(label) => {
                self.island.on_closed(&label);
                self.dock.on_closed(host, &label);
                self.pip.on_closed(host, &label);
                self.browser_dock.on_closed(host, &label);
                host.data.borrow_mut().forget(&label);
            }
            Event::MainMoved => self.dock.on_main_moved(host),
            Event::MainClosed(label) => host.data.borrow_mut().forget(&label),
            Event::MainLoaded => self.dock.on_main_loaded(host),
            Event::RendererGone(label) => {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX));
                self.dock.on_renderer_gone(host, &label, now_ms);
            }
            Event::HideIsland => {
                if let Err(error) = self.island.hide(host) {
                    tracing::warn!(%error, "The Dynamic Island did not turn off.");
                }
                #[cfg(target_os = "linux")]
                let _ = linux::set_xwayland(&self.user_data, "dynamic-island", false, None);
            }
            Event::Timer(timer) => self.timer(host, timer),
        }
    }

    fn timer(&mut self, host: &TauriHost<'_>, timer: Timer) {
        match timer {
            Timer::IslandCollapse { display, generation } => self.island.collapse_due(host, display, generation),
            Timer::PipHover { generation } => self.pip.hover_tick(host, generation),
            Timer::PointerPoll => host.poll_gate(),
            Timer::Topmost => host.keep_topmost(),
            Timer::DisplayWatch => self.watch_displays(host),
            Timer::IslandReclaim { display, generation } => self.island.reclaim_due(host, display, generation),
            Timer::IslandCatchUp { display } => self.island.catch_up_due(host, display),
            Timer::DockReclaim { generation } => self.dock.reclaim_due(host, generation),
            Timer::BrowserDockShrink { generation } => self.browser_dock.shrink_due(host, generation),
        }
    }

    /// `display-added`, `display-removed`, `display-metrics-changed` and `powerMonitor` `resume`: the windows are
    /// placed again when the displays change or the computer wakes up.
    fn watch_displays(&mut self, host: &TauriHost<'_>) {
        let signature = screens::signature(&host.displays());
        let now = Instant::now();
        let woke = self.last_watch.is_some_and(|last| now.duration_since(last) > WAKE_GAP);
        if signature != self.display_signature || woke {
            if self.last_watch.is_some() {
                self.island.reconcile(host);
                self.dock.reconcile(host);
            }
            self.display_signature = signature;
        }
        self.last_watch = Some(now);
        host.schedule(DISPLAY_WATCH_MS, Timer::DisplayWatch);
    }
}

type Job = Box<dyn FnOnce(&mut Controllers, &TauriHost<'_>) + Send>;

struct State {
    controllers: Controllers,
    host: RefCell<HostData>,
}

type Waiters = HashMap<String, Vec<oneshot::Sender<Result<(), String>>>>;

pub struct Overlays {
    app: AppHandle,
    kind: Option<WindowKind>,
    /// The XWayland markers (Linux).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    user_data: PathBuf,
    state: Mutex<State>,
    jobs: Mutex<VecDeque<Job>>,
    in_flight: Mutex<Waiters>,
    open_chat: Mutex<Option<Value>>,
    chat_change_waits: AtomicBool,
    /// The thread of the event loop ([`setup`] runs there).
    main_thread: std::thread::ThreadId,
}

/// Runs a window event on the main thread (no-op while the overlays are off).
pub(crate) fn run_event(app: &AppHandle, event: Event) {
    if let Some(overlays) = app.try_state::<Arc<Overlays>>() {
        Arc::clone(overlays.inner()).run(Box::new(move |controllers, host| controllers.handle(host, event)));
    }
}

pub fn open_again(app: &AppHandle) {
    let Some(overlays) = app.try_state::<Arc<Overlays>>() else { return };
    Arc::clone(overlays.inner()).run(Box::new(|controllers, host| {
        controllers.island.reconcile(host);
        controllers.dock.reconcile(host);
    }));
}

pub fn cloak(app: &AppHandle, windows: Vec<String>) {
    let Some(overlays) = app.try_state::<Arc<Overlays>>() else { return };
    Arc::clone(overlays.inner()).run(Box::new(move |_, host| host.cloak(&windows)));
}

/// The web content process of a web view ended (macOS): the dock closes that window and opens a new one, at most
/// three times a minute (`render-process-gone` of `AgentDockWindowController`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn renderer_gone(webview: &tauri::Webview) {
    run_event(webview.app_handle(), Event::RendererGone(webview.label().to_owned()));
}

/// `CODEBOT_OVERLAYS_RECLAIM_MS`, only in the shell's test mode: a short wait before windows that show nothing close
/// (the screenshot and memory run).
fn reclaim_ms_for_test() -> Option<u64> {
    if !crate::shell::test_mode() {
        return None;
    }
    std::env::var("CODEBOT_OVERLAYS_RECLAIM_MS").ok()?.trim().parse().ok()
}

/// Starts the overlays when the flag is on: reads the island preference (the same file as the Electron app) and opens
/// the islands. Called once from the shell's `setup`.
pub fn setup(app: &AppHandle, user_data: PathBuf) {
    // GTK's backend, asked here on the main thread, so that IPC threads (`app:get-info`) read the same answer.
    #[cfg(target_os = "linux")]
    linux::x11_session();
    if !enabled() {
        return;
    }
    let kind = island_window_kind();
    let mut island = Island::new(
        kind,
        &app_variant(),
        Some(user_data.join(island::PREFERENCE_FILE)),
        IslandPreference::defaults(cfg!(debug_assertions)),
    );
    if let Err(error) = island.initialize() {
        tracing::error!(%error, "Unable to initialize Dynamic Island");
    }
    let mut dock = Dock::new(kind);
    dock.set_seat_edits(dock_seats::SeatEdits::load(user_data.join(dock_seats::FILE)));
    if let Some(reclaim_ms) = reclaim_ms_for_test() {
        island.set_reclaim_ms(reclaim_ms);
        dock.set_reclaim_ms(reclaim_ms);
    }
    let overlays = Arc::new(Overlays {
        app: app.clone(),
        kind,
        user_data: user_data.clone(),
        state: Mutex::new(State {
            controllers: Controllers {
                island,
                dock,
                pip: PictureInPicture::new(),
                browser_dock: BrowserDock::new(),
                user_data,
                display_signature: String::new(),
                last_watch: None,
            },
            host: RefCell::new(HostData::default()),
        }),
        jobs: Mutex::new(VecDeque::new()),
        in_flight: Mutex::new(HashMap::new()),
        open_chat: Mutex::new(None),
        chat_change_waits: AtomicBool::new(false),
        main_thread: std::thread::current().id(),
    });
    app.manage(Arc::clone(&overlays));
    overlays.run(Box::new(|controllers, host| {
        controllers.island.reconcile(host);
        controllers.watch_displays(host);
    }));
}

/// The longest wait of [`shutdown`] off the main thread for the windows to close.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

/// The shell is quitting: the windows close (teardown of the Electron controllers) and the native state of the
/// windows goes (the pointer forwarding, which keeps its windows alive). When this returns, the overlay windows are
/// destroyed, so that the test mode can remove the web data store (`web_data::drop_store`): on the main thread at
/// once, from another thread after the main thread has run the job (at most [`SHUTDOWN_WAIT`]).
pub fn shutdown(app: &AppHandle) {
    let Some(overlays) = app.try_state::<Arc<Overlays>>() else { return };
    let overlays = Arc::clone(overlays.inner());
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let job: Job = Box::new(move |controllers, host| {
        controllers.pip.close(host);
        controllers.browser_dock.destroy(host);
        controllers.dock.destroy(host);
        controllers.island.destroy(host);
        host.release_native();
        let _ = done.send(());
    });
    if std::thread::current().id() == overlays.main_thread {
        overlays.jobs.lock().unwrap_or_else(|error| error.into_inner()).push_back(job);
        overlays.drain();
        return;
    }
    overlays.run(job);
    if finished.recv_timeout(SHUTDOWN_WAIT).is_err() {
        tracing::warn!("The overlay windows did not close in time for the quit.");
    }
}

/// `restartOnXWaylandForAboveApps` (Linux): call at the start of `main`, before GTK starts.
pub fn before_start(user_data: Option<PathBuf>) {
    #[cfg(target_os = "linux")]
    if enabled()
        && let Some(user_data) = user_data
    {
        linux::prefer_x11_for_overlays(&user_data);
    }
    let _ = user_data;
}

const CHAT_CHANGE_WAIT: Duration = Duration::from_millis(300);

fn changes_chat(open: &Value, channel: &str, value: &Value) -> bool {
    let (seat, event) = (&open["seat"], &value["event"]);
    if channel != "agent:event" || open["serverId"] != value["serverId"] {
        return false;
    }
    let id = match seat["kind"].as_str() {
        Some("channel") => &event["channelId"],
        _ => ["snapshot", "page", "turn"]
            .iter()
            .map(|part| &event[*part]["agentId"])
            .find(|id| id.is_string())
            .unwrap_or(&event["agentId"]),
    };
    id.is_string() && *id == seat["id"]
}

pub fn app_event(app: &AppHandle, channel: &str, value: &Value) {
    let Some(overlays) = app.try_state::<Arc<Overlays>>() else { return };
    let changes = overlays
        .open_chat
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .is_some_and(|open| changes_chat(open, channel, value));
    if !changes || overlays.chat_change_waits.swap(true, Ordering::AcqRel) {
        return;
    }
    let overlays = Arc::clone(overlays.inner());
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(CHAT_CHANGE_WAIT).await;
        overlays.chat_change_waits.store(false, Ordering::Release);
        let _ = overlays.ask(|controllers, host| controllers.dock.chat_changed(host)).await;
    });
}

fn rejected_island(name: &str) -> String {
    format!("Rejected Dynamic Island IPC request outside the {name}.")
}

fn rejected_dock(name: &str) -> String {
    format!("Rejected agent dock IPC request outside the {name}.")
}

impl Overlays {
    /// Runs a job on the main thread, after the jobs before it.
    fn run(self: Arc<Self>, job: Job) {
        self.jobs.lock().unwrap_or_else(|error| error.into_inner()).push_back(job);
        let overlays = Arc::clone(&self);
        if self.app.run_on_main_thread(move || overlays.drain()).is_err() {
            tracing::warn!("The overlay windows cannot reach the main thread.");
        }
    }

    /// Runs the queued jobs, unless a job is running already (then it runs them when it is done).
    fn drain(&self) {
        loop {
            let mut state = match self.state.try_lock() {
                Ok(state) => state,
                Err(TryLockError::Poisoned(state)) => state.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            let Some(job) = self.jobs.lock().unwrap_or_else(|error| error.into_inner()).pop_front() else { return };
            let State { controllers, host } = &mut *state;
            let host = TauriHost { app: &self.app, data: host, kind: self.kind };
            job(controllers, &host);
        }
    }

    async fn ask<R: Send + 'static>(
        self: &Arc<Self>,
        job: impl FnOnce(&mut Controllers, &TauriHost<'_>) -> R + Send + 'static,
    ) -> Result<R, String> {
        let (sender, receiver) = oneshot::channel();
        Arc::clone(self).run(Box::new(move |controllers, host| {
            let _ = sender.send(job(controllers, host));
        }));
        receiver.await.map_err(|_| "The overlay windows stopped.".to_owned())
    }

    /// One run per key at a time: a second request with the same key waits for the first one and gets its result
    /// (`#criticalActions` of the island, `#sends` of the dock).
    async fn once<F: Future<Output = Result<(), String>>>(&self, key: String, work: F) -> Result<(), String> {
        let waiting = {
            let mut in_flight = self.in_flight.lock().unwrap_or_else(|error| error.into_inner());
            match in_flight.get_mut(&key) {
                Some(waiters) => {
                    let (sender, receiver) = oneshot::channel();
                    waiters.push(sender);
                    Some(receiver)
                }
                None => {
                    in_flight.insert(key.clone(), Vec::new());
                    None
                }
            }
        };
        if let Some(receiver) = waiting {
            return receiver.await.unwrap_or_else(|_| Err(TEXT_NOT_READY.into()));
        }
        let result = work.await;
        let waiters = self.in_flight.lock().unwrap_or_else(|error| error.into_inner()).remove(&key).unwrap_or_default();
        for waiter in waiters {
            let _ = waiter.send(result.clone());
        }
        result
    }

    /// The agent service behind the island's critical actions and the dock's messages (`agents.rs`): the core's
    /// method of the renderer's channel for each one; "not ready" until the core has it.
    async fn agent_call(&self, call: agents::AgentCall) -> Result<Value, String> {
        let core = self.app.try_state::<Arc<crate::core::Core>>().map(|core| Arc::clone(core.inner()));
        agents::run(core.as_ref().map(|core| core as &dyn agents::AgentService), call).await
    }

    async fn island_critical(self: &Arc<Self>, action: IslandAction) -> Result<(), String> {
        let key = action.critical_key();
        let overlays = Arc::clone(self);
        self.once(key, async move {
            let tells_main = matches!(action.kind.as_str(), "answer-prompt" | "respond-approval");
            if tells_main {
                overlays.ask(|_, host| host.ensure_main_window()).await??;
            }
            overlays.agent_call(agents::island_call(&action)).await?;
            if tells_main {
                overlays.ask(move |controllers, host| controllers.island.after_critical_action(host, &action)).await?;
            }
            Ok(())
        })
        .await
    }

    async fn dock_send(self: &Arc<Self>, action: DockAction) -> Result<(), String> {
        let key = action.send_key();
        let overlays = Arc::clone(self);
        self.once(key, async move {
            let answer = overlays.agent_call(agents::dock_call(&action)).await?;
            if action.kind != "start-thread" {
                return Ok(());
            }
            // A new thread opens in the main window (Electron: `performAction(0, open-thread)`).
            let open = json!({
                "type": "open-thread",
                "serverId": action.value["serverId"],
                "agentId": action.value["agentId"],
                "threadId": answer.get("id").cloned().unwrap_or(Value::Null),
                "started": true,
            });
            let open = contract::dock_action(&open)?;
            overlays.ask(move |controllers, host| controllers.dock.route_action(host, "", &open)).await?
        })
        .await
    }
}

/// The overlay channels (when [`handles`] says yes). `sender` is the label of the calling window; the sender rules
/// are Electron's: the main renderer publishes and sets, the island and dock windows act on their own window.
pub async fn call(app: &AppHandle, sender: &str, channel: &str, args: &[Value]) -> Result<Value, String> {
    let overlays = Arc::clone(app.try_state::<Arc<Overlays>>().ok_or("The overlay windows are off.")?.inner());
    let input = args.first().cloned().unwrap_or(Value::Null);
    let sender = sender.to_owned();
    let from_main = sender == MAIN_LABEL;
    let island_name = "Dynamic Island renderer";
    let dock_name = "agent dock window";
    let null = |_| Value::Null;
    match channel {
        "dynamic-island:get-preference" => {
            overlays
                .ask(move |controllers, _| {
                    if from_main || controllers.island.is_island(&sender) {
                        Ok(controllers.island.preference().to_json())
                    } else {
                        Err(rejected_island("main or Dynamic Island renderer"))
                    }
                })
                .await?
        }
        "dynamic-island:set-preference" => {
            if !from_main {
                return Err(rejected_island("main renderer"));
            }
            let preference = IslandPreference::parse(&input).ok_or("Dynamic Island preference is invalid.")?;
            let (was_enabled, saved) = overlays
                .ask(move |controllers, host| {
                    let was_enabled = controllers.island.preference().enabled;
                    controllers.island.set_preference(host, preference).map(|saved| (was_enabled, saved))
                })
                .await??;
            #[cfg(target_os = "linux")]
            {
                let effect = match (saved.enabled, was_enabled) {
                    (true, true) => Ok(()),
                    (true, false) => linux::keep_xwayland(&overlays.user_data, "dynamic-island"),
                    (false, _) => linux::set_xwayland(&overlays.user_data, "dynamic-island", false, None).map(|_| ()),
                };
                if let Err(error) = effect {
                    tracing::warn!(%error, "Dynamic Island XWayland marker");
                }
            }
            let _ = was_enabled;
            Ok(saved.to_json())
        }
        "dynamic-island:publish-presentation" => {
            if !from_main {
                return Err(rejected_island("main renderer"));
            }
            let presentation = contract::island_presentation(&input)?;
            overlays.ask(move |controllers, host| controllers.island.publish(host, presentation)).await.map(null)
        }
        "dynamic-island:get-built-in-display-geometry" => {
            if !from_main {
                return Err(rejected_island("main renderer"));
            }
            overlays.ask(|controllers, host| controllers.island.built_in_geometry(host)).await
        }
        "dynamic-island:get-presentation" => {
            overlays
                .ask(move |controllers, host| {
                    if controllers.island.is_island(&sender) {
                        Ok(controllers.island.presentation_for(host, &sender))
                    } else {
                        Err(rejected_island(island_name))
                    }
                })
                .await?
        }
        "dynamic-island:perform-action" => {
            let from_island = overlays.ask(move |controllers, _| controllers.island.is_island(&sender)).await?;
            if !from_island {
                return Err(rejected_island(island_name));
            }
            let action = contract::island_action(&input)?;
            if action.critical() {
                return overlays.island_critical(action).await.map(null);
            }
            overlays.ask(move |controllers, host| controllers.island.route_action(host, &action)).await?.map(null)
        }
        "dynamic-island:open-browser-takeover" => {
            if !sender.starts_with("chat-") {
                return Err(rejected_island("chat windows"));
            }
            let page = contract::browser_takeover_page(&input)?;
            let mut value = json!({ "type": "open-browser-takeover" });
            if let (Some(target), Some(fields)) = (value.as_object_mut(), page.as_object()) {
                target.extend(fields.clone());
            }
            let action = IslandAction { kind: "open-browser-takeover".into(), value };
            overlays.ask(move |controllers, host| controllers.island.route_action(host, &action)).await?.map(null)
        }
        "dynamic-island:perform-haptic" => {
            overlays
                .ask(move |controllers, host| {
                    if !controllers.island.is_island(&sender) {
                        return Err(rejected_island(island_name));
                    }
                    controllers.island.perform_haptic(host);
                    Ok(Value::Null)
                })
                .await?
        }
        "dynamic-island:set-interactive" => {
            overlays
                .ask(move |controllers, host| {
                    if !controllers.island.is_island(&sender) {
                        return Err(rejected_island(island_name));
                    }
                    let state = contract::island_interactive(&input)?;
                    controllers.island.set_interactive(host, &sender, state);
                    Ok(Value::Null)
                })
                .await?
        }
        "dynamic-island:set-input-region" => {
            overlays
                .ask(move |controllers, host| {
                    if !controllers.island.is_island(&sender) {
                        return Err(rejected_island(island_name));
                    }
                    let rects = contract::input_region(&input, "Dynamic Island")?;
                    controllers.island.set_input_region(host, &sender, rects);
                    Ok(Value::Null)
                })
                .await?
        }
        "dynamic-island:set-xwayland" | "agent-dock:set-xwayland" => {
            let island = channel.starts_with("dynamic-island");
            if !from_main {
                return Err(if island { rejected_island("main renderer") } else { rejected_dock("main renderer") });
            }
            let enabled = contract::xwayland(&input, if island { "Dynamic Island" } else { "Agent dock" })?;
            #[cfg(target_os = "linux")]
            {
                let feature = if island { "dynamic-island" } else { "agent-dock" };
                if linux::set_xwayland(&overlays.user_data, feature, enabled, above_apps_support())? {
                    restart_on_xwayland(app, feature);
                }
            }
            let _ = enabled;
            Ok(Value::Null)
        }
        "agent-dock:publish-presentation" => {
            if !from_main {
                return Err(rejected_dock("main renderer"));
            }
            let placement = contract::dock_presentation(&input)?;
            let presentation = placement.map(|placement| (input, placement));
            overlays.ask(move |controllers, host| controllers.dock.publish(host, presentation)).await.map(null)
        }
        "agent-dock:get-presentation" => {
            overlays
                .ask(move |controllers, _| {
                    if controllers.dock.is_dock(&sender) {
                        Ok(controllers.dock.presentation())
                    } else {
                        Err(rejected_dock(dock_name))
                    }
                })
                .await?
        }
        "agent-dock:perform-action" => {
            let check = sender.clone();
            if !overlays.ask(move |controllers, _| controllers.dock.is_dock(&check)).await? {
                return Err(rejected_dock(dock_name));
            }
            let action = contract::dock_action(&input)?;
            if matches!(action.kind.as_str(), "send" | "start-thread") {
                return overlays.dock_send(action).await.map(null);
            }
            if matches!(action.kind.as_str(), "add" | "remove" | "move") {
                return overlays.ask(move |controllers, host| controllers.dock.edit_seats(host, &action)).await?.map(null);
            }
            let open_chat = overlays
                .ask(move |controllers, host| {
                    controllers.dock.route_action(host, &sender, &action).map(|()| controllers.dock.open_chat().cloned())
                })
                .await??;
            *overlays.open_chat.lock().unwrap_or_else(|error| error.into_inner()) = open_chat;
            Ok(Value::Null)
        }
        "agent-dock:set-interactive" => {
            dock_call(&overlays, sender, input, contract::dock_interactive, |controllers, host, label, state| {
                controllers.dock.set_interactive(host, label, state);
            })
            .await
        }
        "agent-dock:set-input-region" => {
            let parse = |input: &Value| contract::input_region(input, "Agent dock");
            dock_call(&overlays, sender, input, parse, |controllers, host, label, rects| {
                controllers.dock.set_input_region(host, label, rects);
            })
            .await
        }
        "agent-dock:set-extent" => {
            dock_call(&overlays, sender, input, contract::dock_extent, |controllers, host, label, extent| {
                controllers.dock.set_extent(host, label, extent);
            })
            .await
        }
        "agent-dock:drag" => {
            dock_call(&overlays, sender, input, contract::drag_phase, |controllers, host, label, phase| {
                controllers.dock.drag(host, label, phase);
            })
            .await
        }
        "agent-dock:list-displays" => {
            if !from_main {
                return Err(rejected_dock("main renderer"));
            }
            overlays.ask(|controllers, host| controllers.dock.list_displays(host)).await
        }
        "browser:picture-in-picture-open" => {
            let saved = contract::browser_bounds(&input)?;
            let live = crate::browser::picture_in_picture_live_view(app).await.map(|clipboard| pip::LiveView { clipboard });
            overlays.ask(move |controllers, host| controllers.pip.open(host, saved, live)).await?
        }
        "browser:picture-in-picture-close" => overlays.ask(|controllers, host| controllers.pip.close(host)).await.map(null),
        "browser:picture-in-picture-dock" => overlays.ask(|controllers, host| controllers.pip.dock(host)).await.map(null),
        "browser:picture-in-picture-hide" => overlays.ask(|controllers, host| controllers.pip.hide(host)).await.map(null),
        // The renderer asks this when a page starts; for the main window it is also Electron's `did-finish-load` of
        // the main window (the dock's chat owner is told to close its chat).
        "shell:overlays-state" => {
            overlays
                .ask(move |controllers, host| {
                    if from_main {
                        controllers.handle(host, Event::MainLoaded);
                    }
                    json!({ "available": controllers.island.available(), "platform": std::env::consts::OS })
                })
                .await
        }
        "shell:overlays-context-menu" => {
            let check = sender.clone();
            if !overlays.ask(move |controllers, _| controllers.island.is_island(&check)).await? {
                return Err(rejected_island(island_name));
            }
            let menu_app = app.clone();
            app.run_on_main_thread(move || {
                if let Err(error) = tauri_host::island_context_menu(&menu_app, &sender) {
                    tracing::warn!(%error, "Dynamic Island context menu");
                }
            })
            .map_err(|error| error.to_string())?;
            Ok(Value::Null)
        }
        // The state of the overlay windows for the test run (main window only).
        "shell:overlays-report" => {
            if !from_main {
                return Err("The overlay report is only for the main window.".into());
            }
            overlays
                .ask(|controllers, host| {
                    let mut report = host.report();
                    report["island"] = json!({
                        "visible": controllers.island.visible(),
                        "presentation": controllers.island.presentation(),
                        "preference": controllers.island.preference().to_json(),
                    });
                    report["dock"] = json!({ "presentation": controllers.dock.presentation() });
                    report
                })
                .await
        }
        // The browser dock (`browser_dock.rs`): the main renderer publishes, the overlay view acts (the Tauri shell
        // attaches no view: its browser is a pane of the main renderer, so the inline dock shows).
        "browser-dock:publish-presentation" => {
            if !from_main {
                return Err(browser_dock::rejected(browser_dock::MAIN_RENDERER));
            }
            let presentation = browser_dock::parse_presentation(&input)?;
            overlays.ask(move |controllers, host| controllers.browser_dock.publish(host, presentation)).await.map(null)
        }
        "browser-dock:get-presentation" => {
            overlays
                .ask(move |controllers, _| {
                    if controllers.browser_dock.is_overlay(&sender) {
                        Ok(controllers.browser_dock.presentation())
                    } else {
                        Err(browser_dock::rejected(browser_dock::OVERLAY_RENDERER))
                    }
                })
                .await?
        }
        "browser-dock:perform-action" | "browser-dock:set-frame" => {
            let check = sender.clone();
            if !overlays.ask(move |controllers, _| controllers.browser_dock.is_overlay(&check)).await? {
                return Err(browser_dock::rejected(browser_dock::OVERLAY_RENDERER));
            }
            if channel == "browser-dock:perform-action" {
                let action = browser_dock::parse_action(&input)?;
                return overlays
                    .ask(move |controllers, host| controllers.browser_dock.perform_action(host, action))
                    .await
                    .map(null);
            }
            let frame = browser_dock::parse_frame(&input)?;
            overlays.ask(move |controllers, host| controllers.browser_dock.set_frame(host, frame)).await.map(null)
        }
        // The answer of a dock page to `RECLAIM_QUERY`: whether it holds nothing to keep.
        "shell:overlays-reclaim" => {
            let clean = input.get("clean").and_then(Value::as_bool).unwrap_or(false);
            overlays
                .ask(move |controllers, host| controllers.dock.reclaim_answer(host, &sender, clean))
                .await
                .map(null)
        }
        test if crate::shell::TEST_BUILD && test == TEST_CHANNEL => {
            if !crate::shell::test_mode() || !from_main {
                return Err("The overlay test hook runs only in the shell's test mode.".into());
            }
            let label = input.get("label").and_then(Value::as_str).unwrap_or_default().to_owned();
            let script = input.get("script").and_then(Value::as_str).unwrap_or_default().to_owned();
            let prefixes = [island::LABEL_PREFIX, dock::LABEL_PREFIX, pip::LABEL_PREFIX, crate::shell::REMOTE_WINDOW_PREFIX];
            let overlay = prefixes.iter().any(|prefix| label.starts_with(prefix));
            if !overlay {
                return Err("The overlay test hook runs only in overlay windows.".into());
            }
            let script = crate::test_compat::page_script(true, &script).into_owned();
            overlays.ask(move |_, host| host.eval(&label, &script)).await.map(null)
        }
        _ => Err(format!("channel not implemented in the Rust shell: {channel}")),
    }
}

/// A call of the dock window on its own window: the sender is checked first, then the input (`authorizedHandler`).
async fn dock_call<T>(
    overlays: &Arc<Overlays>,
    sender: String,
    input: Value,
    parse: impl FnOnce(&Value) -> Result<T, String> + Send + 'static,
    job: impl FnOnce(&mut Controllers, &TauriHost<'_>, &str, T) + Send + 'static,
) -> Result<Value, String> {
    overlays
        .ask(move |controllers, host| {
            if !controllers.dock.is_dock(&sender) {
                return Err(rejected_dock("agent dock window"));
            }
            let value = parse(&input)?;
            job(controllers, host, &sender, value);
            Ok(Value::Null)
        })
        .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overlays_are_on_unless_the_switch_turns_them_off() {
        for value in [None, Some(""), Some("1"), Some("true"), Some("on"), Some("yes")] {
            assert!(enabled_from(value), "{value:?}");
        }
        for value in ["0", "false", "off", "no", " OFF ", "No"] {
            assert!(!enabled_from(Some(value)), "{value}");
        }
        if std::env::var_os(FLAG_ENV).is_none() {
            assert!(enabled());
            assert!(handles("dynamic-island:get-preference"));
            assert!(handles("agent-dock:publish-presentation"));
        }
    }

    #[test]
    fn every_electron_channel_of_the_three_features_is_taken() {
        for channel in [
            "dynamic-island:get-preference",
            "dynamic-island:set-preference",
            "dynamic-island:publish-presentation",
            "dynamic-island:get-presentation",
            "dynamic-island:get-built-in-display-geometry",
            "dynamic-island:perform-action",
            "dynamic-island:perform-haptic",
            "dynamic-island:open-browser-takeover",
            "dynamic-island:set-interactive",
            "dynamic-island:set-input-region",
            "dynamic-island:set-xwayland",
            "agent-dock:publish-presentation",
            "agent-dock:get-presentation",
            "agent-dock:perform-action",
            "agent-dock:set-interactive",
            "agent-dock:set-input-region",
            "agent-dock:set-extent",
            "agent-dock:set-xwayland",
            "agent-dock:list-displays",
            "agent-dock:drag",
            "browser:picture-in-picture-open",
            "browser:picture-in-picture-close",
            "browser:picture-in-picture-dock",
            "browser:picture-in-picture-hide",
        ] {
            assert!(CHANNELS.contains(&channel), "{channel}");
        }
    }

    /// `aboveAppsScreenSupport` (src/main/linux-wayland-output.ts), case by case.
    #[test]
    fn the_above_apps_support_follows_the_electron_rules() {
        let x11 = AboveAppsFacts { x11: true, wayland_session: false, packaged: true, x_display: true, backend_chosen_by_gtk: true };
        assert_eq!(above_apps_support_from(x11, || true), None, "X11 with a compositor");
        assert_eq!(above_apps_support_from(x11, || false), Some("no-compositor"), "X11 without a compositor");
        let xwayland = AboveAppsFacts { wayland_session: true, ..x11 };
        assert_eq!(
            above_apps_support_from(xwayland, || panic!("XWayland always composites: not asked")),
            None,
            "XWayland"
        );
        let wayland = AboveAppsFacts { x11: false, wayland_session: true, ..x11 };
        assert_eq!(above_apps_support_from(wayland, || panic!("not asked")), Some("restart"));
        assert_eq!(above_apps_support_from(AboveAppsFacts { packaged: false, ..wayland }, || true), Some("unsupported"));
        assert_eq!(above_apps_support_from(AboveAppsFacts { x_display: false, ..wayland }, || true), Some("unsupported"));
        assert_eq!(
            above_apps_support_from(AboveAppsFacts { backend_chosen_by_gtk: false, ..wayland }, || true),
            Some("unsupported"),
            "the user forced Wayland (Electron: an --ozone-platform argument)"
        );
        if !cfg!(target_os = "linux") {
            assert_eq!(above_apps_support(), None);
        }
        // The values are those of the contract (`AboveAppsSupport`).
        let contract = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/ipc-agent-dock.ts")).unwrap();
        assert!(contract.contains(r#"export type AboveAppsSupport = "restart" | "unsupported" | "no-compositor";"#));
        let electron = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/linux-wayland-output.ts")).unwrap();
        assert!(electron.contains(r#"if (usesX11Windows()) return onXWayland() || x11CompositorRunning() ? undefined : "no-compositor";"#));
        assert!(electron.contains(r#"return app.isPackaged && process.env.DISPLAY && chromiumChoosesWayland() ? "restart" : "unsupported";"#));
    }

    #[test]
    fn the_app_variant_follows_the_build() {
        if std::env::var_os("CODEBOT_APP_VARIANT").is_none() {
            assert_eq!(app_variant(), if cfg!(debug_assertions) { "dev" } else { "production" });
        }
    }

    /// The texts are the English catalog's (packages/i18n/src/messages/en), the only catalog there is.
    #[test]
    fn the_texts_are_the_catalog_texts() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en");
        let catalog = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
        let entry = |key: &str, text: &str| format!("\"{key}\": \"{text}\"");
        assert!(catalog("error/app.ts").contains(&entry("error.app.notReady", TEXT_NOT_READY)));
        let backend = catalog("error/backend.ts");
        assert!(backend.contains(&entry("error.backend.windowTemporarilyUnavailable", island::TEXT_WINDOW_TEMPORARILY_UNAVAILABLE)));
        assert!(backend.contains(&entry("error.backend.windowUnavailable", tauri_host::TEXT_WINDOW_UNAVAILABLE)));
        let dock = catalog("error/app.ts");
        assert!(dock.contains(&entry("error.app.dockFull", dock_seats::TEXT_FULL)));
        assert!(dock.contains(&entry("error.app.dockSeatGone", dock_seats::TEXT_SEAT_GONE)));
        assert!(dock.contains(&entry("error.app.dockServerChanged", dock_seats::TEXT_SERVER_CHANGED)));
        assert!(catalog("menu.ts").contains(&entry("menu.hideDynamicIsland", tauri_host::TEXT_HIDE_ISLAND)));
    }

    #[test]
    fn only_app_pages_are_trusted() {
        let url = |text: &str| tauri::Url::parse(text).unwrap();
        assert!(tauri_host::trusted_url(&url("tauri://localhost/index.html?mode=mock")));
        assert!(tauri_host::trusted_url(&url("http://tauri.localhost/index.html")));
        assert!(!tauri_host::trusted_url(&url("https://example.com/")));
        assert!(!tauri_host::trusted_url(&url("file:///etc/passwd")));
    }
}
