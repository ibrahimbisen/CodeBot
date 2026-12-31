//! The browser of the Tauri app: the renderer side of the TS `BrowserHost` (`src/backend/browser-host.ts`) and the
//! handlers of `src/main/ipc/browser-handlers.ts` for the local server, with every tab in the Rust host of this crate,
//! in the same process. The host starts the browser with the first tab and closes it when it has none (lazy launch,
//! idle close), over the DevTools pipe.
//!
//! Every tab is a page of the host (`hosted: true`): the panel shows it in the live pane ([`pane`]). A tab restored
//! from the state file gets its page when it is used (`#wake`). The TS app keeps a hosted tab's loading state and
//! history in a blank Electron view; here they come from the page itself (`Page.frameStartedLoading`,
//! `Page.frameStoppedLoading`, `Page.getNavigationHistory`), as the Electron view reports them for its own pages.
pub mod agent;
mod agent_snapshot;
mod agent_tabs;
mod chats;
mod downloads;
mod environment;
pub mod forms;
mod page_dialogs;
mod page_log;
mod protection;
pub mod secret;
pub mod inputs;
pub mod pane;
pub mod remote;
pub mod script;
mod sent_files;
pub mod sessions;
mod site_icon;
pub mod state;
pub mod text;

use crate::host::Host;
use crate::profiles::TabSession;
use sessions::{Hosts, TabSessionOptions};
use crate::screencast::Frame;
use inputs::{Bounds, HttpSignInInput, LiveViewDrop, NavigateInput, OpenInput, PermissionAnswer, ViewInput, ViewTarget, VisibilityInput};
use pane::{Geometry, Pane, PaneHooks, clamp_geometry};
use serde_json::{Value, json};
use state::{BROWSER_STATE_FILE, StoredState, StoredTab, default_environment};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
pub use chats::ThreadChat;
pub use pane::FilePick;
use text::{AppError, AppResult, BROWSER_TABS_LIMIT, hostname, is_persistable_browser_url, js_slice, normalize_browser_url, persistent_browser_url, random_uuid, source_text, step_place, step_text};
use tokio::sync::mpsc;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The zoom factor of a window's page and the scale factor of its display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowMetrics {
    pub zoom: f64,
    pub scale: f64,
}

/// What the app shell does for the browser.
pub trait AppShell: Send + Sync + 'static {
    /// `browser:display-state-event` to every window.
    fn display_state(&self, state: Value);
    /// The agents' browser sessions changed (`browser-control-changed`): the local windows show the "agent uses this
    /// tab" mark from it. The default does nothing (tests).
    fn control_state(&self, _state: Value) {}
    /// `browser:live-view-event` (not a frame) to the window `owner`.
    fn live_view(&self, owner: &str, event: Value);
    /// A frame of `browser:live-view-event` to the window `owner`.
    fn live_frame(&self, owner: &str, tab_id: &str, sequence: u64, frame: Arc<Frame>);
    /// The app's file picker over the window `owner`: files, or the one folder a page asked for.
    fn pick_files(&self, owner: &str, pick: FilePick) -> BoxFuture<Option<Vec<String>>>;
    /// The question before the download of Chrome Headless Shell: true = download.
    fn ask_browser_download(&self) -> BoxFuture<bool>;
    /// The window that shows the panel of `target`, if there is one.
    fn view_window(&self, target: ViewTarget) -> Option<WindowMetrics>;
    /// `userBrowsing.enabled()`: the server setting "browsing memory" is on.
    fn user_browsing_enabled(&self) -> bool {
        false
    }
    /// `userBrowsing.record(agentId, step)`: a step of the person on a tab of this agent.
    fn record_user_step(&self, _agent_id: &str, _step: Value) {}
    fn agent_chat(&self, _thread_id: &str) -> Option<ThreadChat> {
        None
    }
    /// The threads that have a running turn: the idle close keeps the tabs of these threads.
    fn running_agent_threads(&self) -> BoxFuture<Vec<String>> {
        Box::pin(async { Vec::new() })
    }
    /// `redactText` of the runtime.
    fn redact(&self, text: &str) -> String;
    fn log(&self, what: &str, error: &str);
}

/// Where the browser keeps its files, and the environment of the launch.
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// The app data folder (`app.getPath("userData")`).
    pub user_data: PathBuf,
    /// `<CodeBot>/Downloads` of the agents' downloads.
    pub downloads_root: Option<PathBuf>,
    /// The folder of the downloaded browser, when it is not in `user_data` (`CODEBOT_CHROME_ROOT` comes first).
    pub chrome_root: Option<PathBuf>,
    pub languages: Vec<String>,
    pub system_version: Option<String>,
    /// The `CODEBOT_*` variables that the launch reads (`std::env` by default).
    pub env: HashMap<String, String>,
}

impl AppConfig {
    pub fn new(user_data: PathBuf) -> AppConfig {
        let env = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .filter(|(name, _)| name.starts_with("CODEBOT_"))
            .collect();
        AppConfig { user_data, downloads_root: None, chrome_root: None, languages: vec![], system_version: None, env }
    }

    fn var(&self, name: &str) -> Option<&str> {
        self.env.get(name).map(|v| v.trim()).filter(|v| !v.is_empty())
    }
}

fn off(value: Option<&str>) -> bool {
    matches!(value.map(str::to_ascii_lowercase).as_deref(), Some("0" | "false" | "off"))
}

/// `DEFAULT_BROWSER_ORDER`.
pub const DEFAULT_BROWSER_ORDER: &str = "brave,chrome,edge,chromium";
const DEFAULT_BROWSER_IDLE_MINUTES: f64 = 5.0;
const DECLINE_KEPT_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const NAVIGATION_MS: u64 = 30_000;
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(10);
const TEACH_MAX_STEPS: usize = 200;
const TEACH_MAX_DURATION_MS: u64 = 10 * 60 * 1000;
const BROWSER_PAGE_CRASH_RELOADED: &str = "The page crashed and CodeBot loaded it again. Refs from before the crash are stale.";
const BROWSER_PAGE_CRASH_KEPT: &str = "The page crashed. CodeBot did not reload it.";
const CRASH_WINDOW_MS: u64 = 60_000;
const CRASH_RELOADS: usize = 3;
const HISTORY_CLEAR_LIMIT: Duration = Duration::from_secs(2);
const PAGE_POLL: Duration = Duration::from_millis(50);
const QUEUE_WAITS: &str = "An earlier action on this tab did not finish, so this call did not run. Open the page in a new tab, or try again later.";
/// `TOOL_QUEUE_WAIT_MS`: how long an agent tool waits for the actions before it on the same tab.
const TOOL_QUEUE_WAIT: Duration = Duration::from_secs(120);
const LOAD_TIMEOUT_TEXT: &str = "Navigation timed out waiting for the page to load.";

/// `systemBrowsersAllowed`.
pub fn system_browsers_allowed(config: &AppConfig) -> bool {
    match config.var("CODEBOT_BROWSER_SYSTEM").map(str::to_ascii_lowercase).as_deref() {
        Some("0" | "false" | "off") => false,
        Some("1" | "true" | "on") => true,
        _ => config.var("CODEBOT_CHROME_ROOT").is_none(),
    }
}

/// `browserIdleCloseMs`: `None` = the browser never closes for being idle.
pub fn browser_idle_close_ms(config: &AppConfig) -> Option<u64> {
    let minutes = match config.var("CODEBOT_BROWSER_IDLE_MINUTES") {
        None => DEFAULT_BROWSER_IDLE_MINUTES,
        Some(raw) => js_number(raw),
    };
    if !minutes.is_finite() || minutes < 0.0 {
        return Some((DEFAULT_BROWSER_IDLE_MINUTES * 60_000.0) as u64);
    }
    (minutes != 0.0).then(|| (minutes * 60_000.0).round() as u64)
}

/// `Number(text)` of JavaScript for a trimmed, non-empty text: decimal, `0x`, `0o` and `0b` forms, `Infinity`.
fn js_number(text: &str) -> f64 {
    let radix = |digits: &str, radix: u32| u64::from_str_radix(digits, radix).map(|v| v as f64).unwrap_or(f64::NAN);
    match text.get(..2).map(str::to_ascii_lowercase).as_deref() {
        Some("0x") => return radix(&text[2..], 16),
        Some("0o") => return radix(&text[2..], 8),
        Some("0b") => return radix(&text[2..], 2),
        _ => {}
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if unsigned == "Infinity" {
        return if text.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    if unsigned.is_empty() || !unsigned.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-')) {
        return f64::NAN;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

fn profile_dir(config: &AppConfig) -> PathBuf {
    config.user_data.join("codebot-rust-browser")
}

fn chrome_root(config: &AppConfig) -> PathBuf {
    let chosen = config.var("CODEBOT_CHROME_ROOT").map(PathBuf::from).or_else(|| config.chrome_root.clone());
    chosen.unwrap_or_else(|| config.user_data.join("chrome-for-testing"))
}

/// `rustBrowserLaunchParams` with the pages in this browser (`siteSignIn`).
pub fn launch_params(config: &AppConfig) -> Value {
    let mut p = json!({
        "profile": profile_dir(config),
        "headless": true,
        "lazy": true,
        "chromeRoot": chrome_root(config),
        "systemChrome": system_browsers_allowed(config),
        "browserOrder": config.var("CODEBOT_BROWSER_ORDER").unwrap_or(DEFAULT_BROWSER_ORDER),
        "download": false,
        "siteSignIn": true,
    });
    if let Some(path) = config.var("CODEBOT_CHROME_PATH") {
        p["chromePath"] = json!(path);
    }
    if let Some(idle) = browser_idle_close_ms(config) {
        p["browserIdleCloseMs"] = json!(idle);
    }
    if !off(config.var("CODEBOT_BROWSER_COOKIE_IMPORT")) {
        p["importElectronCookies"] = json!(config.user_data);
    }
    if !config.languages.is_empty() {
        p["languages"] = json!(config.languages);
    }
    if let Some(v) = &config.system_version {
        p["systemVersion"] = json!(v);
    }
    if let Some(d) = &config.downloads_root {
        p["downloadDir"] = json!(d);
    }
    p
}

fn now_ms() -> u64 {
    crate::host::now_ms()
}

#[derive(Debug, Clone, PartialEq)]
struct HttpPrompt {
    origin: String,
    realm: String,
    refused: bool,
}

/// Who controls a tab (`BrowserUserControlHolder`): the person at this computer, or a member over the Team API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlHolder {
    Local,
    Member { member_id: String, session_id: String },
}

struct Teach {
    started_at: u64,
    steps: Vec<Value>,
}

struct AppTab {
    id: String,
    host_id: Option<String>,
    requested_url: String,
    owner_thread_id: Option<String>,
    owner_agent_id: Option<String>,
    environment: Value,
    agent_session: Option<String>,
    profile: Option<String>,
    shared_thread_ids: Vec<String>,
    last_tool: Option<(String, u64)>,
    user_opened: bool,
    /// A private tab (`openPrivate`): the id of the private tab that its group started with (popups share it).
    private: Option<String>,
    info: Option<(String, String)>,
    loading: bool,
    can_go_back: bool,
    can_go_forward: bool,
    pending_restore: bool,
    last_used_at: u64,
    opener_tab_id: Option<String>,
    popup: bool,
    popup_failure: Option<Value>,
    permission_request: Option<Value>,
    http_sign_in: Option<HttpPrompt>,
    documents: u64,
    /// The origins where agent code (`evaluate`, `run_script`) ran since the document started.
    scripted: HashSet<String>,
    worker_exposed: HashSet<String>,
    load_generation: u64,
    crashes: u64,
    crashed_at: Vec<u64>,
    crash_kept: bool,
    recording: bool,
    log: page_log::PageLog,
    error_count_due: bool,
    dialog: Option<page_dialogs::PageDialog>,
    dialog_watches: Vec<page_dialogs::DialogOwner>,
    person_input_at: u64,
    secret_running: bool,
    secret_document: bool,
    secret_shown: bool,
    secret_blocked: bool,
    filled_card: bool,
    operations: u64,
    image: Option<agent_snapshot::TakenImage>,
    site_icon: Option<site_icon::SiteIcon>,
    site_recall: Option<(String, String)>,
    pending_operations: usize,
    preview: Option<((String, u64), Value)>,
    queue: Arc<tokio::sync::Mutex<()>>,
    watcher: Option<tokio::task::JoinHandle<()>>,
}

impl AppTab {
    fn new(id: String, url: String, owner_thread_id: Option<String>, owner_agent_id: Option<String>) -> AppTab {
        AppTab {
            id,
            host_id: None,
            requested_url: url,
            owner_thread_id,
            owner_agent_id,
            environment: default_environment(),
            agent_session: None,
            profile: None,
            shared_thread_ids: vec![],
            last_tool: None,
            user_opened: false,
            private: None,
            info: None,
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            pending_restore: false,
            last_used_at: now_ms(),
            opener_tab_id: None,
            popup: false,
            popup_failure: None,
            permission_request: None,
            http_sign_in: None,
            documents: 0,
            scripted: HashSet::new(),
            worker_exposed: HashSet::new(),
            load_generation: 0,
            crashes: 0,
            crashed_at: vec![],
            crash_kept: false,
            recording: false,
            log: Default::default(),
            error_count_due: false,
            dialog: None,
            dialog_watches: vec![],
            person_input_at: 0,
            secret_running: false,
            secret_document: false,
            secret_shown: false,
            secret_blocked: false,
            filled_card: false,
            operations: 0,
            image: None,
            site_icon: None,
            site_recall: None,
            pending_operations: 0,
            preview: None,
            queue: Arc::default(),
            watcher: None,
        }
    }

    /// `currentTabUrl`.
    fn current_url(&self) -> String {
        match &self.info {
            Some((url, _)) if is_persistable_browser_url(url) => url.clone(),
            _ => self.requested_url.clone(),
        }
    }

    fn page(&self) -> (String, u64) {
        (self.current_url(), self.documents)
    }

    fn page_crashed(&mut self, now: u64) -> bool {
        self.host_id = None;
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
        self.crashes += 1;
        self.dialog = None;
        self.loading = false;
        self.recording = false;
        self.document_ended();
        self.crashed_at.retain(|at| now.saturating_sub(*at) < CRASH_WINDOW_MS);
        self.crashed_at.push(now);
        self.crashed_at.len() <= CRASH_RELOADS
    }

    fn crash_text(&self) -> &'static str {
        if self.crash_kept { BROWSER_PAGE_CRASH_KEPT } else { BROWSER_PAGE_CRASH_RELOADED }
    }

    fn hides_agent_text(&self) -> bool {
        self.secret_running || self.secret_shown || self.filled_card
    }

    fn document_ended(&mut self) {
        self.secret_document = false;
        self.secret_shown = false;
        self.filled_card = false;
    }
}

struct State {
    tabs: Vec<AppTab>,
    active: Option<String>,
    visible: bool,
    bounds: Option<Bounds>,
    target: ViewTarget,
    shown: Option<String>,
    user_control: HashMap<String, ControlHolder>,
    /// The tabs of an agent takeover: the person signs in or solves a check; the agent's tools wait. The value: a
    /// sign-in came into the tab since then.
    takeover: HashMap<String, bool>,
    teach: HashMap<String, Teach>,
    write_path: PathBuf,
    crashes: Vec<u64>,
    destroying: bool,
}

impl State {
    fn tab(&self, id: &str) -> Option<&AppTab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    fn tab_mut(&mut self, id: &str) -> Option<&mut AppTab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Why no agent tool can use this tab now.
    fn held_from_agents(&self, tab_id: &str) -> Option<String> {
        if self.tab(tab_id)?.secret_running {
            return Some(agent::PROTECTED.to_string());
        }
        if self.takeover.contains_key(tab_id) {
            return Some(format!("Browser tab is under user takeover: {tab_id}"));
        }
        self.user_control
            .contains_key(tab_id)
            .then(|| format!("A person controls the browser tab {tab_id} now. Wait until they give it back, then take a fresh snapshot."))
    }

    fn by_host(&self, host_id: &str) -> Option<&AppTab> {
        self.tabs.iter().find(|t| t.host_id.as_deref() == Some(host_id))
    }

    fn by_host_mut(&mut self, host_id: &str) -> Option<&mut AppTab> {
        self.tabs.iter_mut().find(|t| t.host_id.as_deref() == Some(host_id))
    }

    /// `#ownedTabs`.
    fn owned(&self, thread: &Option<String>, agent: &Option<String>) -> usize {
        self.tabs.iter().filter(|t| t.owner_thread_id == *thread && (t.owner_agent_id.is_none() || t.owner_agent_id == *agent)).count()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct BrowserApp {
    me: Weak<BrowserApp>,
    /// The main Chrome and one per tab session (`sessions.rs`).
    hosts: Arc<Hosts>,
    /// The app's answers for tab sessions; none: every tab in the main Chrome (as before W-10).
    session_options: Option<Arc<dyn TabSessionOptions>>,
    /// `#proxyLock`: one session proxy change at a time.
    proxy_lock: tokio::sync::Mutex<()>,
    /// `#proxyFailures`: proxy id -> (failure, member id of a computer proxy).
    proxy_failures: Mutex<HashMap<String, (String, Option<String>)>>,
    shell: Arc<dyn AppShell>,
    pane: Arc<Pane>,
    /// The live views of Team API peers (`remote`).
    remote: Arc<remote::RemoteViews>,
    sent_files: Arc<sent_files::SentFiles>,
    config: AppConfig,
    state: Mutex<State>,
    persist_lock: tokio::sync::Mutex<()>,
    offer_lock: tokio::sync::Mutex<()>,
    /// The offers that ended and the answer of the last one: a caller that waited for a running offer takes its answer.
    offers: Mutex<(u64, bool)>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Why the app closed an agent tab (idle or limit): the agent gets that reason for the tab id.
    closed_notes: Mutex<agent_tabs::ClosedNotes>,
    /// One agent tab opening at a time between the room check and the new tab in the list.
    room_lock: tokio::sync::Mutex<()>,
    /// The agent tool calls that run now (`getControlState().sessions`).
    calls: Mutex<Vec<agent_tabs::ActiveCall>>,
    /// The turns that used the browser and have not ended: each is one session of `getControlState`.
    held_turns: Mutex<Vec<agent_tabs::HeldTurn>>,
    /// Wakes the agent calls that wait for the person to give a tab back.
    control_released: tokio::sync::Notify,
    dialog_changed: tokio::sync::Notify,
    /// The secure inputs that the agents prepared and have not used yet, by handle.
    secrets: secret::Secrets,
    agent_code_origins: Mutex<HashMap<Option<String>, HashSet<String>>>,
    downloads: Mutex<downloads::Downloads>,
    site_icons: site_icon::SiteIcons,
    /// The runtime of the app: sync methods (`apply_view`, `schedule_persist`, ...) can come from a thread without a Tokio runtime.
    rt: tokio::runtime::Handle,
}

struct Hooks {
    app: Weak<BrowserApp>,
    shell: Arc<dyn AppShell>,
}

impl PaneHooks for Hooks {
    fn emit(&self, owner: &str, event: Value) {
        self.shell.live_view(owner, event);
    }

    fn frame(&self, owner: &str, tab_id: &str, sequence: u64, frame: Arc<Frame>) {
        self.shell.live_frame(owner, tab_id, sequence, frame);
    }

    fn user_input(&self, tab_id: &str) {
        if let Some(app) = self.app.upgrade() {
            app.note_person_input(tab_id);
        }
    }

    fn pressed(&self, tab_id: &str, x: f64, y: f64) -> BoxFuture<()> {
        let (app, tab_id) = (self.app.clone(), tab_id.to_string());
        Box::pin(async move {
            if let Some(app) = app.upgrade() {
                app.record_click(&tab_id, x, y).await;
            }
        })
    }

    fn dialog_text(&self, tab_id: &str, text: &str) -> BoxFuture<String> {
        let (app, tab_id, text) = (self.app.clone(), tab_id.to_string(), text.to_string());
        Box::pin(async move {
            match app.upgrade() {
                Some(app) => app.dialog_text(&tab_id, &text).await,
                None => js_slice(&text, 2_000),
            }
        })
    }

    fn pick_files(&self, owner: &str, pick: FilePick) -> BoxFuture<Option<Vec<String>>> {
        self.shell.pick_files(owner, pick)
    }

    fn error(&self, what: &str, error: &str) {
        self.shell.log(what, error);
    }
}

struct PendingOperation {
    app: Weak<BrowserApp>,
    tab_id: String,
}

impl Drop for PendingOperation {
    fn drop(&mut self) {
        let Some(app) = self.app.upgrade() else { return };
        if let Some(t) = lock(&app.state).tab_mut(&self.tab_id) {
            t.pending_operations = t.pending_operations.saturating_sub(1);
        }
    }
}

fn unknown_tab(id: &str) -> AppError {
    AppError::new(format!("Unknown browser tab: {id}"))
}

impl BrowserApp {
    /// Starts the host (lazy: no browser until the first tab) and restores the saved tabs.
    pub async fn start(config: AppConfig, shell: Arc<dyn AppShell>) -> Arc<BrowserApp> {
        BrowserApp::start_with(config, shell, None).await
    }

    /// [`BrowserApp::start`] with tab sessions: the tabs of an agent with its own profile open in that profile's Chrome.
    pub async fn start_with(config: AppConfig, shell: Arc<dyn AppShell>, session_options: Option<Arc<dyn TabSessionOptions>>) -> Arc<BrowserApp> {
        let (tx, rx) = mpsc::channel(1_024);
        let host = Host::new(tx);
        let frames = host.pane_frames();
        let hosts = Hosts::new(host);
        let write_path = config.user_data.join(BROWSER_STATE_FILE);
        let sent_files = Arc::new(sent_files::SentFiles::new(&config.user_data));
        let left = sent_files.clone();
        let _ = tokio::task::spawn_blocking(move || left.clear()).await;
        let rt = tokio::runtime::Handle::current();
        let app = Arc::new_cyclic(|me: &Weak<BrowserApp>| {
            let remote = Arc::new(remote::RemoteViews::default());
            let pane = Pane::new(hosts.clone(), remote.clone(), Arc::new(Hooks { app: me.clone(), shell: shell.clone() }), rt.clone());
            BrowserApp {
                me: me.clone(),
                hosts: hosts.clone(),
                session_options,
                proxy_lock: tokio::sync::Mutex::new(()),
                proxy_failures: Mutex::default(),
                shell: shell.clone(),
                pane,
                remote,
                sent_files: sent_files.clone(),
                config,
                state: Mutex::new(State {
                    tabs: vec![],
                    active: None,
                    visible: false,
                    bounds: None,
                    target: ViewTarget::Main,
                    shown: None,
                    user_control: HashMap::new(),
                    takeover: HashMap::new(),
                    teach: HashMap::new(),
                    write_path,
                    crashes: vec![],
                    destroying: false,
                }),
                persist_lock: tokio::sync::Mutex::new(()),
                offer_lock: tokio::sync::Mutex::new(()),
                offers: Mutex::new((0, false)),
                tasks: Mutex::default(),
                closed_notes: Mutex::default(),
                room_lock: tokio::sync::Mutex::new(()),
                calls: Mutex::new(Vec::new()),
                held_turns: Mutex::new(Vec::new()),
                control_released: tokio::sync::Notify::new(),
                dialog_changed: tokio::sync::Notify::new(),
                secrets: Default::default(),
                agent_code_origins: Mutex::default(),
                downloads: Mutex::default(),
                site_icons: Default::default(),
                rt,
            }
        });
        app.spawn_loops(rx, frames);
        app.launch().await;
        app.restore().await;
        app
    }

    fn spawn_loops(&self, mut rx: mpsc::Receiver<Value>, mut frames: tokio::sync::broadcast::Receiver<crate::host::PaneFrame>) {
        let me = self.me.clone();
        let events = self.rt.spawn(async move {
            while let Some(event) = rx.recv().await {
                let Some(app) = me.upgrade() else { break };
                app.host_event(&event["payload"]).await;
            }
        });
        let me = self.me.clone();
        let pane_frames = self.rt.spawn(async move {
            loop {
                match frames.recv().await {
                    Ok(f) => match me.upgrade() {
                        Some(app) => {
                            app.pane.frame(&f);
                            app.remote_frame(&f);
                        }
                        None => break,
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
        // The idle close and the lowered limit of the agent tabs, on a timer.
        let me = self.me.clone();
        let sweep = self.rt.spawn(async move {
            let mut every = tokio::time::interval(agent_tabs::SWEEP_EVERY);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            every.tick().await;
            loop {
                every.tick().await;
                let Some(app) = me.upgrade() else { break };
                app.sweep_agent_tabs().await;
            }
        });
        lock(&self.tasks).extend([events, pane_frames, sweep]);
    }

    async fn launch(&self) {
        match self.hosts.main().handle("launch", launch_params(&self.config)).await {
            Ok(v) => {
                if v["lazy"] == json!(true) && v["browser"].is_null() {
                    let me = self.me.clone();
                    self.rt.spawn(async move {
                        if let Some(app) = me.upgrade() {
                            app.offer_download().await;
                        }
                    });
                }
            }
            Err(e) => self.shell.log("launch", &e.to_string()),
        }
    }

    /// `browserDownloadOffer`: asks once whether to download Chrome Headless Shell; a "Not now" is kept 30 days.
    async fn offer_download(&self) -> bool {
        let ended = lock(&self.offers).0;
        let _one = self.offer_lock.lock().await;
        let (now_ended, answer) = *lock(&self.offers);
        if now_ended != ended {
            return answer;
        }
        let answer = self.run_offer().await;
        *lock(&self.offers) = (now_ended + 1, answer);
        answer
    }

    async fn run_offer(&self) -> bool {
        if off(self.config.var("CODEBOT_CHROME_DOWNLOAD")) {
            return false;
        }
        let file = self.config.user_data.join("browser-download-offer.json");
        let declined = std::fs::read_to_string(&file).ok().and_then(|t| {
            let at = t.find("\"declinedAt\":")? + "\"declinedAt\":".len();
            let digits: String = t[at..].trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u64>().ok()
        });
        if declined.is_some_and(|at| now_ms().saturating_sub(at) < DECLINE_KEPT_MS) {
            return false;
        }
        if !self.shell.ask_browser_download().await {
            let written = std::fs::create_dir_all(&self.config.user_data).and_then(|_| std::fs::write(&file, format!("{{\"declinedAt\":{}}}\n", now_ms())));
            if let Err(e) = written {
                self.shell.log("downloadBrowser", &e.to_string());
            }
            return false;
        }
        match self.hosts.main().handle("downloadBrowser", json!({"chromeRoot": chrome_root(&self.config)})).await {
            Ok(_) => true,
            Err(e) => {
                self.shell.log("downloadBrowser", &e.to_string());
                false
            }
        }
    }

    async fn host_call(&self, method: &str, params: Value) -> AppResult<Value> {
        self.hosts.handle(method, params).await.map_err(AppError::from)
    }

    /// The host's `openTab` in the Chrome of the tab's session (the main one without); with no browser the download is
    /// offered, then the call runs once more.
    async fn open_host_tab(&self, session: Option<&TabSession>, params: Value) -> AppResult<String> {
        let host = match session {
            Some(session) => self.session_host(session).await?,
            None => self.hosts.main().clone(),
        };
        let first = host.handle("openTab", params.clone()).await;
        let opened = match first {
            Err(e) if e.to_string().starts_with(crate::download::NO_BROWSER) && self.offer_download().await => host.handle("openTab", params).await,
            other => other,
        }
        .map_err(AppError::from)?;
        let id = opened["tabId"].as_str().map(String::from).ok_or_else(|| AppError::new("The browser did not open a tab."))?;
        if let Some(session) = session {
            self.hosts.note_tab(&id, &crate::profiles::browser_tab_partition(session));
        }
        Ok(id)
    }

    fn host_params(&self, tab: &AppTab) -> Value {
        let mut p = json!({"userOpened": tab.user_opened, "privateSession": tab.private.is_some(), "agentTabLimit": self.agent_tab_limit(), "tabLimit": BROWSER_TABS_LIMIT});
        if let Some(t) = &tab.owner_thread_id {
            p["ownerThreadId"] = json!(t);
        }
        if let Some(a) = &tab.owner_agent_id {
            p["ownerAgentId"] = json!(a);
        }
        p
    }

    fn enabled(&self) -> bool {
        let path = self.config.user_data.join("codebot-browser-switch-v1.json");
        let Ok(text) = std::fs::read_to_string(path) else { return true };
        let parsed: Option<Value> = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok();
        match parsed {
            Some(v) if v["version"] == json!(1) => v["enabled"].as_bool().unwrap_or(true),
            _ => true,
        }
    }

    /// The agents' tab limit of the host settings (`codebot-browser-tab-limit-v1.json`: version 1, a whole number from 1
    /// to 20; else 3).
    fn agent_tab_limit(&self) -> u64 {
        let path = self.config.user_data.join("codebot-browser-tab-limit-v1.json");
        let parsed: Option<Value> = std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str(&text).ok());
        parsed
            .filter(|v| v["version"] == json!(1))
            .and_then(|v| v["limit"].as_f64())
            .filter(|limit| limit.fract() == 0.0 && (1.0..=20.0).contains(limit))
            .map_or(3, |limit| limit as u64)
    }

    fn require_enabled(&self) -> AppResult<()> {
        if self.enabled() { Ok(()) } else { Err(AppError::text("error.advanced.browserOff", &[])) }
    }

    // ---------- the view ----------

    fn public_tab(&self, s: &State, tab: &AppTab, listed: bool) -> Value {
        let restored_title = if tab.pending_restore { hostname(&tab.requested_url) } else { None };
        let (mut url, mut title) = (tab.current_url(), restored_title.unwrap_or_else(|| "New tab".into()));
        if let Some((u, t)) = &tab.info {
            url = u.clone();
            title = if t.is_empty() { "New tab".into() } else { t.clone() };
        }
        let mut environment = tab.environment.clone();
        if environment["viewport"]["mode"] == json!("fill")
            && let Some(b) = s.bounds.map(inputs::validate_bounds)
        {
            environment["viewport"]["width"] = json!(b.width);
            environment["viewport"]["height"] = json!(b.height);
        }
        let mut v = json!({
            "id": tab.id,
            "title": title,
            "url": url,
            "loading": tab.loading,
            "ownerThreadId": tab.owner_thread_id,
            "ownerAgentId": tab.owner_agent_id,
            "environment": environment,
            "diagnosticErrorCount": tab.log.errors(),
            "canGoBack": tab.can_go_back,
            "canGoForward": tab.can_go_forward,
        });
        if let Some(opener) = &tab.opener_tab_id {
            v["openerTabId"] = json!(opener);
        }
        if let Some(f) = &tab.popup_failure {
            v["popupFailure"] = f.clone();
        }
        if let Some(r) = &tab.permission_request {
            v["permissionRequest"] = r.clone();
        }
        if tab.recording {
            v["recording"] = json!(true);
        }
        if let Some(prompt) = &tab.http_sign_in {
            v["httpSignIn"] = if prompt.refused { json!({"origin": prompt.origin, "refused": true}) } else { json!({"origin": prompt.origin}) };
        }
        if listed {
            if let Some(icon) = site_icon::shown_icon(tab, v["url"].as_str().unwrap_or_default()) {
                v["icon"] = json!(icon);
            }
            v["hosted"] = json!(true);
            v["lastUsedAt"] = json!(tab.last_used_at);
            if s.shown.as_deref() == Some(tab.id.as_str()) {
                v["shown"] = json!(true);
            }
            if tab.pending_restore {
                v["sleeping"] = json!(true);
            }
            if tab.user_opened {
                v["userOpened"] = json!(true);
            }
            if s.user_control.contains_key(&tab.id) {
                v["userControl"] = json!(true);
            }
        }
        v
    }

    fn list_with(&self, s: &State) -> Vec<Value> {
        s.tabs.iter().map(|t| self.public_tab(s, t, true)).collect()
    }

    /// `listTabs`.
    pub fn list_tabs(&self) -> Value {
        let s = lock(&self.state);
        Value::Array(self.list_with(&s))
    }

    /// `getDisplayState`.
    pub fn display_state(&self) -> Value {
        let s = lock(&self.state);
        json!({"tabs": self.list_with(&s), "activeTabId": s.active})
    }

    /// `isPrivate(tabId)`.
    pub fn is_private(&self, tab_id: &str) -> bool {
        lock(&self.state).tab(tab_id).is_some_and(|t| t.private.is_some())
    }

    /// The ids of the private tabs.
    pub fn private_tab_ids(&self) -> Vec<String> {
        lock(&self.state).tabs.iter().filter(|t| t.private.is_some()).map(|t| t.id.clone()).collect()
    }

    /// `privateTab(tabId)`: the last open tab of the tab's private group (a sign-in page can move to a popup).
    pub fn private_tab(&self, tab_id: &str) -> Option<String> {
        let s = lock(&self.state);
        let group = s.tab(tab_id)?.private.clone()?;
        s.tabs.iter().rev().find(|t| t.private.as_ref() == Some(&group)).map(|t| t.id.clone())
    }

    /// `getControlState`: the agents' running browser actions.
    pub fn control_state(&self) -> Value {
        json!({"sessions": self.all_sessions()})
    }

    /// `#emitChanged`: `browser:display-state-event` to every window. `privateTabIds` is for the Team API only; the
    /// shell removes it before the windows get the state.
    fn emit_changed(&self) {
        let state = {
            let s = lock(&self.state);
            let private: Vec<&str> = s.tabs.iter().filter(|t| t.private.is_some()).map(|t| t.id.as_str()).collect();
            json!({"tabs": self.list_with(&s), "activeTabId": s.active, "privateTabIds": private})
        };
        self.shell.display_state(state);
        self.shell.control_state(self.control_state());
    }

    /// `#applyAttachedView`: the tab in the panel and its size for the live pane.
    fn apply_view(&self) {
        let target = lock(&self.state).target;
        let window = self.shell.view_window(target);
        let (shown, wake) = {
            let mut s = lock(&self.state);
            let window = if s.target == target { window } else { self.shell.view_window(s.target) };
            let active = s.active.clone().and_then(|id| s.tab(&id).map(|t| (t.id.clone(), t.pending_restore, environment::own_size(&t.environment))));
            match (s.visible, s.bounds, active, window) {
                (true, Some(b), Some((id, sleeping, own_size)), Some(w)) => {
                    s.shown = Some(id.clone());
                    let panel = || clamp_geometry(Geometry { width: b.width * w.zoom, height: b.height * w.zoom, scale: w.scale });
                    (Some((id.clone(), own_size.unwrap_or_else(panel))), sleeping.then_some(id))
                }
                _ => {
                    s.shown = None;
                    (None, None)
                }
            }
        };
        self.pane.show(shown, None);
        if let Some(id) = wake {
            let me = self.me.clone();
            self.rt.spawn(async move {
                if let Some(app) = me.upgrade() {
                    app.wake(&id).await;
                }
            });
        }
    }

    /// The shell: a window of the panel came or went, or its zoom or display changed.
    pub fn view_changed(&self) {
        self.apply_view();
    }

    /// `setPictureInPictureWindow`: the window of the Picture in Picture target came (`true`) or went; without it the
    /// panel is hidden and goes back to the main window.
    pub fn picture_in_picture_window(&self, present: bool) {
        if !present {
            let mut s = lock(&self.state);
            if s.target == ViewTarget::PictureInPicture {
                s.visible = false;
                s.target = ViewTarget::Main;
            }
        }
        self.apply_view();
    }

    // ---------- saved tabs ----------

    fn stored_state(&self) -> (StoredState, PathBuf) {
        let s = lock(&self.state);
        let tabs: Vec<StoredTab> = s
            .tabs
            .iter()
            .filter(|t| t.private.is_none())
            .map(|t| StoredTab {
                id: t.id.clone(),
                url: persistent_browser_url(&t.current_url(), t.popup),
                owner_thread_id: t.owner_thread_id.clone(),
                owner_agent_id: t.owner_agent_id.clone(),
                environment: t.environment.clone(),
                agent_session: t.agent_session.clone(),
                profile: t.profile.clone(),
                shared_thread_ids: t.shared_thread_ids.clone(),
                user_opened: t.user_opened,
            })
            .collect();
        let active = s.active.clone().filter(|a| tabs.iter().any(|t| &t.id == a)).or_else(|| tabs.first().map(|t| t.id.clone()));
        (StoredState { active_tab_id: active, tabs }, s.write_path.clone())
    }

    /// `#persistState`.
    async fn persist(&self) -> AppResult<()> {
        if lock(&self.state).destroying {
            return Ok(());
        }
        let _one = self.persist_lock.lock().await;
        let (state, path) = self.stored_state();
        tokio::task::spawn_blocking(move || state::write_state(&path, &state))
            .await
            .map_err(|e| AppError::new(e.to_string()))?
            .map_err(|e| AppError::new(e.to_string()))
    }

    fn schedule_persist(&self) {
        let me = self.me.clone();
        self.rt.spawn(async move {
            if let Some(app) = me.upgrade()
                && let Err(e) = app.persist().await
            {
                app.shell.log("Unable to persist browser tabs:", &e.message);
            }
        });
    }

    /// `restore`: the saved tabs come back without a page; each gets one when it is used.
    async fn restore(&self) {
        let path = lock(&self.state).write_path.clone();
        let (saved, write_path) = tokio::task::spawn_blocking(move || state::read_state(&path)).await.unwrap_or_default();
        lock(&self.state).write_path = write_path;
        if saved.tabs.is_empty() {
            return;
        }
        if !self.enabled() {
            let _ = self.persist().await;
            return;
        }
        let mut missing = HashSet::new();
        for profile in saved.tabs.iter().filter_map(|t| t.profile.clone()) {
            if !missing.contains(&profile) && !self.profile_exists(&profile).await {
                missing.insert(profile);
            }
        }
        let mut own_sessions = HashMap::new();
        for agent in saved.tabs.iter().filter(|t| t.agent_session.is_none() && t.profile.is_none()).filter_map(|t| t.owner_agent_id.clone()) {
            if !own_sessions.contains_key(&agent) {
                let session = self.agent_tab_session(&agent).await.ok().flatten().filter(|session| matches!(session, TabSession::Agent { .. }));
                own_sessions.insert(agent, session);
            }
        }
        {
            let mut s = lock(&self.state);
            for stored in saved.tabs.into_iter().filter(|t| !t.profile.as_ref().is_some_and(|p| missing.contains(p))) {
                let own_session = stored.owner_agent_id.as_ref().and_then(|agent| own_sessions.get(agent)).cloned().flatten();
                let mut tab = AppTab::new(stored.id, stored.url, stored.owner_thread_id, stored.owner_agent_id);
                tab.environment = stored.environment;
                tab.agent_session = stored.agent_session;
                tab.profile = stored.profile;
                if tab.agent_session.is_none() && tab.profile.is_none() {
                    (tab.agent_session, tab.profile) = sessions::stored_fields(own_session.as_ref());
                }
                tab.shared_thread_ids = stored.shared_thread_ids;
                tab.user_opened = stored.user_opened;
                tab.pending_restore = true;
                s.tabs.push(tab);
            }
            s.active = saved.active_tab_id.filter(|a| s.tab(a).is_some()).or_else(|| s.tabs.first().map(|t| t.id.clone()));
        }
        self.apply_view();
        self.emit_changed();
    }

    /// `#wake`: a restored tab (or one whose browser ended) gets its page and loads its address; later operations of
    /// the tab wait for it.
    async fn wake(&self, tab_id: &str) {
        let queue = {
            let mut s = lock(&self.state);
            let Some(tab) = s.tab_mut(tab_id).filter(|t| t.pending_restore) else { return };
            tab.pending_restore = false;
            tab.queue.clone()
        };
        let guard = queue.lock_owned().await;
        let me = self.me.clone();
        let id = tab_id.to_string();
        self.rt.spawn(async move {
            let _guard = guard;
            let Some(app) = me.upgrade() else { return };
            if let Err(e) = app.load_saved_page(&id).await {
                app.shell.log("reload hosted tab", &e.message);
            }
        });
    }

    /// `loadSavedPage`: a page in the host, the saved address, an empty history.
    async fn load_saved_page(&self, tab_id: &str) -> AppResult<()> {
        let (params, url, had_host, session) = {
            let s = lock(&self.state);
            let tab = s.tab(tab_id).ok_or_else(|| unknown_tab(tab_id))?;
            (self.host_params(tab), tab.requested_url.clone(), tab.host_id.clone(), Self::tab_session(tab))
        };
        let host_id = match had_host {
            Some(h) => h,
            None => {
                let host_id = self.open_host_tab(session.as_ref(), params).await?;
                if !self.attach(tab_id, &host_id) {
                    let _ = self.hosts.handle("closeTab", json!({"tabId": host_id})).await;
                    return Ok(());
                }
                self.apply_view();
                self.emit_changed();
                host_id
            }
        };
        self.apply_environment(tab_id, &host_id).await;
        let loaded = self.hosts.handle("navigate", json!({"tabId": host_id, "url": url, "waitUntil": "load", "timeoutMs": NAVIGATION_MS})).await;
        let _ = self.hosts.handle("historyClear", json!({"tabId": host_id})).await;
        self.load_ended(tab_id, loaded.err().map(|e| e.to_string()).as_deref()).await;
        self.refresh_history(tab_id).await;
        Ok(())
    }

    /// Links an app tab to a host tab and watches its page; false when the app tab is gone.
    fn attach(&self, tab_id: &str, host_id: &str) -> bool {
        let mut s = lock(&self.state);
        let Some(tab) = s.tab_mut(tab_id) else { return false };
        tab.host_id = Some(host_id.to_string());
        if let Some(old) = tab.watcher.take() {
            old.abort();
        }
        let me = self.me.clone();
        let (tab_id, host_id) = (tab_id.to_string(), host_id.to_string());
        tab.watcher = Some(self.rt.spawn(async move {
            let page = match me.upgrade() {
                Some(app) => app.hosts.of_tab(&host_id).tab_raw(&host_id).await.ok(),
                None => None,
            };
            let Some(page) = page else { return };
            let mut events = page.cdp().subscribe();
            let session = page.session().to_string();
            let _ = page.cdp().send("Log.enable", json!({}), Some(&session)).await;
            loop {
                let event = match events.recv().await {
                    Ok(e) => e,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                if event.session_id.as_deref() != Some(session.as_str()) {
                    continue;
                }
                let Some(app) = me.upgrade() else { break };
                let top = |p: &Value| p["frameId"].as_str() == Some(host_id.as_str());
                match event.method.as_str() {
                    "Page.frameStartedLoading" if top(&event.params) => app.set_loading(&tab_id, true),
                    "Page.frameStoppedLoading" if top(&event.params) => {
                        app.set_loading(&tab_id, false);
                        app.refresh_history(&tab_id).await;
                        app.record_page(&tab_id);
                        app.read_site_icon(&tab_id);
                    }
                    "Page.navigatedWithinDocument" if top(&event.params) => {
                        app.refresh_history(&tab_id).await;
                        app.record_page(&tab_id);
                    }
                    "Page.frameNavigated" if event.params["frame"]["parentId"].is_null() => app.refresh_history(&tab_id).await,
                    method => {
                        if let Some(message) = page_log::page_message(method, &event.params) {
                            app.page_said(&tab_id, message);
                        }
                    }
                }
            }
        }));
        true
    }

    fn set_loading(&self, tab_id: &str, loading: bool) {
        let changed = {
            let mut s = lock(&self.state);
            match s.tab_mut(tab_id) {
                Some(t) if t.loading != loading => {
                    t.loading = loading;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.emit_changed();
        }
    }

    /// `canGoBack` / `canGoForward` from the page's history.
    async fn refresh_history(&self, tab_id: &str) {
        let Some(host_id) = lock(&self.state).tab(tab_id).and_then(|t| t.host_id.clone()) else { return };
        let Ok(page) = self.hosts.of_tab(&host_id).tab_raw(&host_id).await else { return };
        let Ok(history) = page.cdp().send("Page.getNavigationHistory", json!({}), Some(page.session())).await else { return };
        let index = history["currentIndex"].as_i64().unwrap_or(0);
        let count = history["entries"].as_array().map(|e| e.len() as i64).unwrap_or(0);
        let (back, forward) = (index > 0, index + 1 < count);
        let changed = {
            let mut s = lock(&self.state);
            match s.tab_mut(tab_id) {
                Some(t) if (t.can_go_back, t.can_go_forward) != (back, forward) => {
                    t.can_go_back = back;
                    t.can_go_forward = forward;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.emit_changed();
        }
    }

    // ---------- tab operations ----------

    /// `#requireTab`: the tab, woken and counted as used.
    async fn require_tab(&self, tab_id: &str) -> AppResult<()> {
        let host_id = {
            let mut s = lock(&self.state);
            let tab = s.tab_mut(tab_id).ok_or_else(|| unknown_tab(tab_id))?;
            tab.last_used_at = now_ms();
            tab.host_id.clone()
        };
        self.wake(tab_id).await;
        if let Some(h) = host_id {
            let _ = self.hosts.handle("tabsTouch", json!({"tabId": h})).await;
        }
        Ok(())
    }

    /// `#enqueue`: one operation at a time per tab, after the ones before it; the host tab of the tab.
    async fn enqueue<T, F, Fut>(&self, tab_id: &str, operation: F) -> AppResult<T>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        self.queued(tab_id, None, operation).await
    }

    /// `#enqueue` of an agent tool: its wait has a limit, and a person who took the tab meanwhile keeps it.
    async fn enqueue_tool<T, F, Fut>(&self, tab_id: &str, operation: F) -> AppResult<T>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        self.queued(tab_id, Some(TOOL_QUEUE_WAIT), operation).await
    }

    async fn queued<T, F, Fut>(&self, tab_id: &str, tool_wait: Option<Duration>, operation: F) -> AppResult<T>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        self.require_tab(tab_id).await?;
        let queue = lock(&self.state).tab(tab_id).map(|t| t.queue.clone()).ok_or_else(|| unknown_tab(tab_id))?;
        let _pending = self.pending_operation(tab_id);
        let _turn = match tool_wait {
            Some(wait) => tokio::time::timeout(wait, queue.lock()).await.map_err(|_| AppError::new(QUEUE_WAITS))?,
            None => queue.lock().await,
        };
        let host_id = {
            let mut s = lock(&self.state);
            if let Some(held) = s.held_from_agents(tab_id).filter(|_| tool_wait.is_some()) {
                return Err(AppError::new(held));
            }
            s.tab_mut(tab_id).and_then(|t| {
                t.operations += 1;
                t.host_id.clone()
            })
        };
        match host_id {
            Some(h) => Box::pin(operation(h)).await,
            None if lock(&self.state).tab(tab_id).is_some_and(|tab| tab.crash_kept) => Err(AppError::new(BROWSER_PAGE_CRASH_KEPT)),
            None => Err(AppError::new(format!("Browser tab was closed: {tab_id}"))),
        }
    }

    fn pending_operation(&self, tab_id: &str) -> PendingOperation {
        if let Some(t) = lock(&self.state).tab_mut(tab_id) {
            t.pending_operations += 1;
        }
        PendingOperation { app: self.me.clone(), tab_id: tab_id.to_string() }
    }

    async fn page_of(&self, tab_id: &str) -> Option<String> {
        let queue = lock(&self.state).tab(tab_id).map(|t| t.queue.clone())?;
        let page = || lock(&self.state).tab(tab_id).and_then(|t| t.host_id.clone());
        let idle = queue.lock();
        tokio::pin!(idle);
        loop {
            if let Some(host_id) = page() {
                return Some(host_id);
            }
            tokio::select! {
                _ = &mut idle => return page(),
                _ = tokio::time::sleep(PAGE_POLL) => {}
            }
        }
    }

    fn note_person_input(&self, tab_id: &str) {
        self.note_use(tab_id);
        if let Some(t) = lock(&self.state).tab_mut(tab_id) {
            t.person_input_at = now_ms();
        }
    }

    fn note_use(&self, tab_id: &str) {
        if let Some(t) = lock(&self.state).tab_mut(tab_id) {
            t.last_used_at = now_ms();
        }
    }

    /// `open`: a new tab of the person (`userOpened`) at this address, shown in the panel.
    pub async fn open(&self, input: OpenInput) -> AppResult<Value> {
        self.open_tab(input, true).await
    }

    /// `#open`: a new tab at this address; an agent's tab (`user_opened` false) is shown in the panel too.
    async fn open_tab(&self, input: OpenInput, user_opened: bool) -> AppResult<Value> {
        self.require_enabled()?;
        let has_capacity = lock(&self.state).owned(&input.owner_thread_id, &input.owner_agent_id) < BROWSER_TABS_LIMIT;
        if !has_capacity {
            return Err(AppError::text("error.backend.browserTabLimit", &[("limit", &BROWSER_TABS_LIMIT.to_string())]));
        }
        let url = normalize_browser_url(&input.url)?;
        self.require_enabled()?;
        // An agent tab: the limit counts every agent tab of the list (asleep ones too), and the least recently used
        // free tab closes first. The lock keeps two openings from passing the check together.
        let agent_tab = !user_opened && (input.owner_thread_id.is_some() || input.owner_agent_id.is_some());
        let _room = if agent_tab {
            let guard = self.room_lock.lock().await;
            self.make_agent_tab_room(input.owner_thread_id.as_deref(), input.owner_agent_id.as_deref()).await?;
            Some(guard)
        } else {
            None
        };
        let session = match &input.owner_agent_id {
            Some(agent) => self.agent_tab_session(agent).await?,
            None => None,
        };
        self.require_enabled()?;
        let mut tab = AppTab::new(random_uuid(), url.clone(), input.owner_thread_id.clone(), input.owner_agent_id.clone());
        tab.user_opened = user_opened;
        (tab.agent_session, tab.profile) = sessions::stored_fields(session.as_ref());
        let host_id = self.open_host_tab(session.as_ref(), self.host_params(&tab)).await?;
        let tab_id = tab.id.clone();
        let generation = tab.load_generation;
        {
            let mut s = lock(&self.state);
            s.tabs.push(tab);
            s.active = Some(tab_id.clone());
        }
        drop(_room);
        self.attach(&tab_id, &host_id);
        self.apply_view();
        self.emit_changed();
        self.persist().await?;
        let queue = lock(&self.state).tab(&tab_id).map(|t| t.queue.clone());
        let navigated = match queue {
            Some(queue) => {
                let _guard = queue.lock().await;
                let navigated = self.hosts.handle("navigate", json!({"tabId": host_id, "url": url, "waitUntil": "load", "timeoutMs": NAVIGATION_MS})).await;
                let _ = self.hosts.handle("historyClear", json!({"tabId": host_id})).await;
                navigated
            }
            None => Ok(Value::Null),
        };
        let failure = self.load_ended(&tab_id, navigated.as_ref().err().map(|e| e.to_string()).as_deref()).await;
        self.refresh_history(&tab_id).await;
        match navigated {
            Ok(_) => {
                if let Some(t) = lock(&self.state).tab_mut(&tab_id) {
                    t.documents += 1;
                }
                self.refresh_info(&tab_id, &host_id).await;
            }
            Err(e) if e.to_string() == LOAD_TIMEOUT_TEXT => {}
            Err(e) => {
                let still = lock(&self.state).tab(&tab_id).map(|t| t.load_generation);
                if still.is_some_and(|g| g != generation) {
                    return Ok(self.opened_tab(&tab_id));
                }
                self.emit_changed();
                self.persist().await?;
                if let Some(failure) = failure {
                    return Err(failure);
                }
                let reason = AppError::new(e.to_string()).as_reason();
                return Err(AppError::text("error.backend.browserOpenFailed", &[("url", &url), ("reason", &reason)]));
            }
        }
        Ok(self.opened_tab(&tab_id))
    }

    /// `openPrivate`: a tab with its own private browser context (a sign-in page of the host). It has no owner, is not
    /// saved, and closes when its page does not load.
    pub async fn open_private(&self, url: &str) -> AppResult<Value> {
        let url = normalize_browser_url(url)?;
        let mut tab = AppTab::new(random_uuid(), url.clone(), None, None);
        tab.private = Some(tab.id.clone());
        let host_id = self.open_host_tab(None, self.host_params(&tab)).await?;
        let tab_id = tab.id.clone();
        {
            let mut s = lock(&self.state);
            s.tabs.push(tab);
            s.active = Some(tab_id.clone());
        }
        self.attach(&tab_id, &host_id);
        self.apply_view();
        self.emit_changed();
        let queue = lock(&self.state).tab(&tab_id).map(|t| t.queue.clone());
        let navigated = match queue {
            Some(queue) => {
                let _guard = queue.lock().await;
                self.hosts.handle("navigate", json!({"tabId": host_id, "url": url, "waitUntil": "load", "timeoutMs": NAVIGATION_MS})).await
            }
            None => Ok(Value::Null),
        };
        self.refresh_history(&tab_id).await;
        match navigated {
            Ok(_) => {
                if let Some(t) = lock(&self.state).tab_mut(&tab_id) {
                    t.documents += 1;
                }
                self.refresh_info(&tab_id, &host_id).await;
            }
            Err(e) if e.to_string() == LOAD_TIMEOUT_TEXT => {}
            Err(e) => {
                let _ = self.close(&tab_id).await;
                let reason = AppError::new(e.to_string()).as_reason();
                return Err(AppError::text("error.backend.browserOpenFailed", &[("url", &url), ("reason", &reason)]));
            }
        }
        Ok(self.opened_tab(&tab_id))
    }

    fn opened_tab(&self, tab_id: &str) -> Value {
        let s = lock(&self.state);
        s.tab(tab_id).map(|t| self.public_tab(&s, t, false)).unwrap_or(Value::Null)
    }

    /// The address and title of the page now (the host's events may come later).
    async fn refresh_info(&self, tab_id: &str, host_id: &str) {
        let Ok(v) = self.hosts.handle("url", json!({"tabId": host_id})).await else { return };
        let (Some(url), Some(title)) = (v["url"].as_str(), v["title"].as_str()) else { return };
        self.set_info(tab_id, url, title);
    }

    fn set_info(&self, tab_id: &str, url: &str, title: &str) {
        let changed = {
            let mut s = lock(&self.state);
            let Some(t) = s.tab_mut(tab_id) else { return };
            if t.info.as_ref().is_some_and(|(u, ti)| u == url && ti == title) {
                false
            } else {
                t.info = Some((url.to_string(), title.to_string()));
                if is_persistable_browser_url(url) {
                    t.requested_url = persistent_browser_url(url, false);
                }
                true
            }
        };
        if changed {
            self.emit_changed();
            self.record_page(tab_id);
        }
    }

    /// `activate`.
    pub async fn activate(&self, tab_id: &str) -> AppResult<()> {
        self.require_tab(tab_id).await?;
        lock(&self.state).active = Some(tab_id.to_string());
        self.apply_view();
        self.emit_changed();
        self.persist().await
    }

    /// `navigate` (back, forward) and `loadUrl` (an address).
    pub async fn navigate(&self, input: NavigateInput) -> AppResult<()> {
        self.navigate_within(input, NAVIGATION_MS, None).await
    }

    /// A navigation with a time limit; `tool_wait` is the queue limit of an agent tool.
    async fn navigate_within(&self, input: NavigateInput, limit_ms: u64, tool_wait: Option<Duration>) -> AppResult<()> {
        match input {
            NavigateInput::Url { tab_id, url } => {
                let url = normalize_browser_url(&url)?;
                self.load(&tab_id, tool_wait, move |t| {
                    t.requested_url = url.clone();
                    ("navigate", json!({"url": url, "waitUntil": "load", "timeoutMs": limit_ms}))
                })
                .await
            }
            NavigateInput::Direction { tab_id, back } => {
                let method = if back { "back" } else { "forward" };
                let id = tab_id.clone();
                let entry = lock(&self.state).tab(&tab_id).is_some_and(|t| if back { t.can_go_back } else { t.can_go_forward });
                if entry {
                    self.leave_silent_page(&tab_id).await;
                }
                self.queued(&tab_id, tool_wait, |host_id| async move {
                    self.host_call(method, json!({"tabId": host_id, "timeoutMs": limit_ms})).await?;
                    if let Some(t) = lock(&self.state).tab_mut(&id) {
                        t.documents += 1;
                    }
                    Ok(())
                })
                .await
            }
        }
    }

    /// `#leaveSilentPage`: a page whose script keeps running takes no navigation, so its process ends first. The page
    /// ends before the load waits in the queue: an action on that page can hold the queue.
    async fn leave_silent_page(&self, tab_id: &str) {
        let host_id = lock(&self.state).tab(tab_id).filter(|t| !t.secret_running && !t.pending_restore).and_then(|t| t.host_id.clone());
        let Some(host_id) = host_id else { return };
        let left = self.host_call("leaveSilentPage", json!({"tabId": host_id})).await;
        if left.is_ok_and(|left| left["left"] == json!(true)) {
            self.shell.log("browser", "The page did not answer, so its process ended before the navigation.");
        }
    }

    /// A load in the tab's queue; a load that the person stopped (`stop`) ends without an error (`untilStopped`).
    async fn load(&self, tab_id: &str, tool_wait: Option<Duration>, prepare: impl FnOnce(&mut AppTab) -> (&'static str, Value)) -> AppResult<()> {
        if let Some(tab) = lock(&self.state).tab_mut(tab_id).filter(|tab| tab.crash_kept) {
            tab.crash_kept = false;
            tab.pending_restore = true;
        }
        self.leave_silent_page(tab_id).await;
        self.require_tab(tab_id).await?;
        let mut prepare = Some(prepare);
        self.queued(tab_id, tool_wait, |host_id| async move {
            let (generation, method, mut params) = {
                let mut s = lock(&self.state);
                let t = s.tab_mut(tab_id).ok_or_else(|| unknown_tab(tab_id))?;
                t.load_generation += 1;
                let (method, params) = (prepare.take().expect("prepared once"))(t);
                (t.load_generation, method, params)
            };
            params["tabId"] = json!(host_id);
            let outcome = self.host_call(method, params).await;
            let failure = self.load_ended(tab_id, outcome.as_ref().err().map(|e| e.message.as_str())).await;
            let stopped = lock(&self.state).tab(tab_id).is_none_or(|t| t.load_generation != generation);
            match outcome {
                Err(_) if stopped => Ok(()),
                Err(e) => Err(failure.unwrap_or(e)),
                Ok(_) => {
                    if let Some(t) = lock(&self.state).tab_mut(tab_id) {
                        t.documents += 1;
                    }
                    Ok(())
                }
            }
        })
        .await
    }

    /// `reload`.
    pub async fn reload(&self, tab_id: &str) -> AppResult<()> {
        self.reload_within(tab_id, NAVIGATION_MS, None).await
    }

    async fn reload_within(&self, tab_id: &str, limit_ms: u64, tool_wait: Option<Duration>) -> AppResult<()> {
        self.load(tab_id, tool_wait, |_| ("reload", json!({"waitUntil": "load", "timeoutMs": limit_ms}))).await
    }

    /// `stop`: ends the load of a loading page.
    pub async fn stop(&self, tab_id: &str) -> AppResult<()> {
        self.require_tab(tab_id).await?;
        let host_id = {
            let mut s = lock(&self.state);
            let Some(t) = s.tab_mut(tab_id) else { return Err(unknown_tab(tab_id)) };
            if !t.loading {
                return Ok(());
            }
            t.load_generation += 1;
            t.host_id.clone()
        };
        let Some(host_id) = host_id else { return Ok(()) };
        let page = self.hosts.of_tab(&host_id).tab_raw(&host_id).await.map_err(AppError::from)?;
        page.cdp().send("Page.stopLoading", json!({}), Some(page.session())).await.map_err(AppError::from)?;
        Ok(())
    }

    /// `close`: the opener, else the next tab, else the one before becomes active; the tab's popups close too.
    pub async fn close(&self, tab_id: &str) -> AppResult<()> {
        self.close_tab(tab_id, true).await
    }

    fn close_tab<'a>(&'a self, tab_id: &'a str, close_host: bool) -> Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'a>> {
        Box::pin(async move {
            let (removed, children, wake) = {
                let mut s = lock(&self.state);
                let Some(index) = s.tabs.iter().position(|t| t.id == tab_id) else { return Ok(()) };
                let ids: Vec<String> = s.tabs.iter().map(|t| t.id.clone()).collect();
                let tab = s.tabs.remove(index);
                let children: Vec<String> = s.tabs.iter().filter(|c| c.opener_tab_id.as_deref() == Some(tab_id)).map(|c| c.id.clone()).collect();
                s.user_control.remove(tab_id);
                s.takeover.remove(tab_id);
                s.teach.remove(tab_id);
                let mut wake = None;
                if s.active.as_deref() == Some(tab_id) {
                    let has = |id: &String| s.tabs.iter().any(|t| &t.id == id);
                    let next = tab
                        .opener_tab_id
                        .clone()
                        .filter(has)
                        .or_else(|| ids[index + 1..].iter().find(|id| has(id)).cloned())
                        .or_else(|| ids[..index].iter().rev().find(|id| has(id)).cloned());
                    s.active = next.clone();
                    wake = next;
                }
                (tab, children, wake)
            };
            if let Some(next) = wake {
                self.wake(&next).await;
            }
            self.control_released.notify_waiters();
            self.apply_view();
            self.emit_changed();
            if let Some(w) = &removed.watcher {
                w.abort();
            }
            for child in children {
                self.close_tab(&child, true).await?;
            }
            if close_host && let Some(host_id) = &removed.host_id {
                let queue = removed.queue.clone();
                let waited = tokio::time::timeout(Duration::from_secs(5), queue.lock()).await;
                drop(waited);
                if let Err(e) = self.hosts.handle("closeTab", json!({"tabId": host_id})).await {
                    self.shell.log("closeTab", &e.to_string());
                }
            }
            self.sent_files.forget(tab_id);
            self.persist().await
        })
    }

    /// Every tab closes, but not a private one (the browser switch was turned off).
    pub async fn close_all(&self) -> AppResult<()> {
        let ids: Vec<String> = {
            let mut s = lock(&self.state);
            s.tabs
                .iter_mut()
                .filter(|t| t.private.is_none())
                .map(|t| {
                    t.pending_restore = false;
                    t.id.clone()
                })
                .collect()
        };
        let mut closed = Ok(());
        for id in ids {
            closed = closed.and(self.close(&id).await);
        }
        closed
    }

    // ---------- the person controls a tab ----------

    /// `takeUserControl`: a tab that someone controls stays with that person.
    pub async fn take_control(&self, tab_id: &str, holder: ControlHolder) -> AppResult<()> {
        let host_id = {
            let mut s = lock(&self.state);
            let Some(tab) = s.tab_mut(tab_id) else {
                return Err(AppError::text("error.backend.browserTabNotFound", &[]));
            };
            if tab.secret_running {
                return Err(AppError::text("error.backend.browserUserControlBusy", &[]));
            }
            let host_id = tab.host_id.clone();
            tab.log.clear();
            if s.user_control.contains_key(tab_id) {
                return Ok(());
            }
            s.user_control.insert(tab_id.to_string(), holder);
            host_id
        };
        self.drop_recording(tab_id);
        self.emit_changed();
        if let Some(h) = host_id {
            let _ = self.hosts.handle("tabsFlags", json!({"tabId": h, "userControl": true})).await;
        }
        Ok(())
    }

    /// `releaseUserControl`.
    pub async fn release_control(&self, tab_id: &str) {
        let host_id = {
            let mut s = lock(&self.state);
            if s.user_control.remove(tab_id).is_none() {
                return;
            }
            s.teach.remove(tab_id);
            s.tab_mut(tab_id).and_then(|tab| {
                tab.log.clear();
                tab.host_id.clone()
            })
        };
        self.control_released.notify_waiters();
        self.emit_changed();
        if let Some(h) = host_id {
            let _ = self.hosts.handle("tabsFlags", json!({"tabId": h, "userControl": false})).await;
        }
    }

    /// `releaseUserControlHeldBy` and `releaseUserControlRefused`: the agents get back each tab whose holder `ended`.
    pub async fn release_control_where(&self, ended: impl Fn(&str, &ControlHolder) -> bool) {
        let tabs: Vec<String> = {
            let s = lock(&self.state);
            s.user_control.iter().filter(|(tab, holder)| ended(tab, holder)).map(|(tab, _)| tab.clone()).collect()
        };
        for tab in tabs {
            self.release_control(&tab).await;
        }
    }

    /// `startTeach`: the person shows the tab's agent a task; the steps are recorded until `stopTeach`.
    pub async fn start_teach(&self, tab_id: &str, holder: ControlHolder) -> AppResult<()> {
        {
            let s = lock(&self.state);
            let tab = s.tab(tab_id).ok_or_else(|| AppError::text("error.backend.browserTabNotFound", &[]))?;
            if tab.owner_agent_id.is_none() || tab.private.is_some() {
                return Err(AppError::text("error.backend.browserTeachUnavailable", &[]));
            }
            if s.user_control.get(tab_id).is_some_and(|current| *current != holder) {
                return Err(AppError::text("error.backend.browserTeachBusy", &[]));
            }
        }
        self.take_control(tab_id, holder.clone()).await?;
        let (url, title, host_id) = {
            let mut s = lock(&self.state);
            if s.tab(tab_id).is_none() || s.user_control.get(tab_id) != Some(&holder) {
                return Err(AppError::text("error.backend.browserTabNotFound", &[]));
            }
            s.teach.insert(tab_id.to_string(), Teach { started_at: now_ms(), steps: vec![] });
            let tab = s.tab(tab_id).ok_or_else(|| AppError::text("error.backend.browserTabNotFound", &[]))?;
            let (url, title) = tab.info.clone().unwrap_or_else(|| (tab.requested_url.clone(), String::new()));
            (url, title, tab.host_id.clone())
        };
        let url = self.scrub(host_id.as_deref(), &url).await;
        let title = self.scrub(host_id.as_deref(), &title).await;
        if let Some((host, path)) = step_place(&url) {
            let title = step_text(&title, None);
            self.push_step(tab_id, page_step(host, path, title));
        }
        Ok(())
    }

    /// `stopTeach`: the steps (when saved) and the end of the person's control. Only the person who teaches ends it.
    pub async fn stop_teach(&self, tab_id: &str, holder: &ControlHolder, save: bool) -> Value {
        let teach = {
            let mut s = lock(&self.state);
            if s.user_control.get(tab_id) != Some(holder) {
                return json!([]);
            }
            s.teach.remove(tab_id)
        };
        let Some(teach) = teach else { return json!([]) };
        self.release_control(tab_id).await;
        if save { Value::Array(teach.steps) } else { json!([]) }
    }

    async fn scrub(&self, host_id: Option<&str>, text: &str) -> String {
        let Some(host_id) = host_id else { return text.to_string() };
        for known in [false, true] {
            if let Ok(v) = self.hosts.handle("scrubText", json!({"tabId": host_id, "text": text, "known": known})).await {
                return v["text"].as_str().unwrap_or_default().to_string();
            }
        }
        text.to_string()
    }

    /// `#recordTeachStep`: a page step on the same place replaces the one before when it has a title.
    fn push_step(&self, tab_id: &str, step: Value) {
        let mut s = lock(&self.state);
        let Some(teach) = s.teach.get_mut(tab_id) else { return };
        if teach.steps.len() >= TEACH_MAX_STEPS || now_ms().saturating_sub(teach.started_at) > TEACH_MAX_DURATION_MS {
            return;
        }
        let same_place = teach.steps.last().is_some_and(|last| {
            step["kind"] == json!("page") && last["kind"] == json!("page") && last["host"] == step["host"] && last["path"] == step["path"]
        });
        if same_place {
            if step.get("title").is_some()
                && let Some(last) = teach.steps.last_mut()
            {
                *last = step;
            }
        } else {
            teach.steps.push(step);
        }
    }

    /// `#userBrowsingAgent`: the agent whose browsing log gets the steps of the person on this tab. None when the switch
    /// is off, the tab has no agent, is private, or the person does not hold it.
    fn user_browsing_agent(&self, s: &State, tab: &AppTab) -> Option<String> {
        let agent = tab.owner_agent_id.clone()?;
        if tab.private.is_some() || !s.user_control.contains_key(&tab.id) {
            return None;
        }
        self.shell.user_browsing_enabled().then_some(agent)
    }

    /// `#recordUserStep`: a teach recording of the tab takes the step; else the agent's browsing log does.
    fn put_step(&self, tab_id: &str, agent: Option<String>, step: Value) {
        match agent {
            Some(agent) => self.shell.record_user_step(&agent, step),
            None => self.push_step(tab_id, step),
        }
    }

    /// A page step of a recording tab (load end, title, in-page navigation).
    fn record_page(&self, tab_id: &str) {
        let (url, title, host_id, agent) = {
            let s = lock(&self.state);
            let Some(tab) = s.tab(tab_id) else { return };
            let agent = if s.teach.contains_key(tab_id) { None } else { self.user_browsing_agent(&s, tab) };
            if agent.is_none() && !s.teach.contains_key(tab_id) {
                return;
            }
            let Some((url, title)) = tab.info.clone() else { return };
            (url, title, tab.host_id.clone(), agent)
        };
        let me = self.me.clone();
        let tab_id = tab_id.to_string();
        self.rt.spawn(async move {
            let Some(app) = me.upgrade() else { return };
            let url = app.scrub(host_id.as_deref(), &url).await;
            let Some((host, path)) = step_place(&url) else { return };
            let title = step_text(&app.scrub(host_id.as_deref(), &title).await, None);
            app.put_step(&tab_id, agent, page_step(host, path, title));
        });
    }

    /// `#recordClick`: the element under a press of a recording tab, read before the page gets the press.
    async fn record_click(&self, tab_id: &str, x: f64, y: f64) {
        let (url, host_id, agent) = {
            let s = lock(&self.state);
            let Some(tab) = s.tab(tab_id) else { return };
            let agent = if s.teach.contains_key(tab_id) { None } else { self.user_browsing_agent(&s, tab) };
            if agent.is_none() && !s.teach.contains_key(tab_id) {
                return;
            }
            (tab.current_url(), tab.host_id.clone(), agent)
        };
        let Some(host_id) = host_id else { return };
        let url = self.scrub(Some(&host_id), &url).await;
        let Some((host, path)) = step_place(&url) else { return };
        let Ok(found) = self.hosts.handle("clickTargetAt", json!({"tabId": host_id, "x": x, "y": y, "inPage": true})).await else { return };
        let target = &found["target"];
        let Some(role) = target["role"].as_str() else { return };
        let mut step = json!({"kind": "click", "host": host, "path": path, "role": role});
        if let Some(name) = target["name"].as_str() {
            step["name"] = json!(self.scrub(Some(&host_id), name).await);
        }
        self.put_step(tab_id, agent, step);
    }

    // ---------- questions of the page ----------

    /// `answerPermission`: the person's answer to a page's question for the position.
    pub async fn answer_permission(&self, answer: PermissionAnswer) -> AppResult<()> {
        self.require_tab(&answer.tab_id).await?;
        let Some(host_id) = lock(&self.state).tab(&answer.tab_id).and_then(|t| t.host_id.clone()) else { return Ok(()) };
        let mut p = json!({"tabId": host_id, "requestId": answer.request_id, "allow": answer.allow, "always": answer.always});
        if let Some(l) = answer.location {
            p["location"] = l;
        }
        self.host_call("locationAnswer", p).await.map(|_| ())
    }

    /// `importSignIn(tabId, cookies, storage)`: the cookies that fit the page's host and the local storage of its
    /// origin go into the tab; the page reloads when something was set. `(cookies, storage)` set.
    pub async fn import_sign_in(&self, tab_id: &str, cookies: &[Value], storage: Option<&Value>) -> AppResult<(u64, u64)> {
        self.require_tab(tab_id).await?;
        let Some(host_id) = lock(&self.state).tab(tab_id).and_then(|t| t.host_id.clone()) else { return Ok((0, 0)) };
        let address = self.host_call("url", json!({"tabId": host_id})).await.ok().and_then(|v| v["url"].as_str().map(str::to_string));
        let Some(page) = address.and_then(|a| url::Url::parse(&a).ok()).filter(|u| matches!(u.scheme(), "http" | "https")) else {
            return Ok((0, 0));
        };
        let host = page.host_str().unwrap_or_default().to_string();
        let fitting: Vec<Value> =
            cookies.iter().filter(|c| sign_in_cookie_fits_host(c["domain"].as_str().unwrap_or_default(), &host)).cloned().collect();
        let set = if fitting.is_empty() {
            0
        } else {
            self.host_call("signInCookies", json!({"tabId": host_id, "cookies": fitting}))
                .await
                .ok()
                .and_then(|v| v["set"].as_u64())
                .unwrap_or(0)
        };
        let origin = page.origin().ascii_serialization();
        let stored = match storage {
            Some(storage)
                if storage["origin"].as_str() == Some(origin.as_str())
                    && storage["entries"].as_array().is_some_and(|entries| !entries.is_empty()) =>
            {
                let entries: Vec<Value> = storage["entries"]
                    .as_array()
                    .map(|entries| entries.iter().map(|e| json!([e["name"], e["value"]])).collect())
                    .unwrap_or_default();
                let script = format!(
                    "((origin, entries) => {{ if (location.origin !== origin) return 0; let set = 0; for (const [name, value] of entries) {{ try {{ localStorage.setItem(name, value); set += 1; }} catch {{}} }} return set; }})({}, {})",
                    json!(origin),
                    Value::Array(entries)
                );
                self.host_call("evaluate", json!({"tabId": host_id, "expression": script, "timeoutMs": 5_000}))
                    .await
                    .ok()
                    .and_then(|v| v["value"].as_u64())
                    .unwrap_or(0)
            }
            _ => 0,
        };
        if set > 0 || stored > 0 {
            self.note_sign_in(tab_id);
            let _ = self.reload(tab_id).await;
        }
        Ok((set, stored))
    }

    /// `answerHttpSignIn`.
    pub async fn answer_http_sign_in(&self, input: HttpSignInInput) -> AppResult<()> {
        let tab_id = match &input {
            HttpSignInInput::Cancel { tab_id } | HttpSignInInput::Answer { tab_id, .. } => tab_id.clone(),
        };
        self.require_tab(&tab_id).await?;
        let (prompt, host_id) = {
            let s = lock(&self.state);
            let t = s.tab(&tab_id).ok_or_else(|| unknown_tab(&tab_id))?;
            (t.http_sign_in.clone(), t.host_id.clone())
        };
        let Some(prompt) = prompt else { return Err(AppError::text("error.backend.browserHttpSignInInactive", &[])) };
        let HttpSignInInput::Answer { username, password, .. } = input else {
            if let Some(t) = lock(&self.state).tab_mut(&tab_id) {
                t.http_sign_in = None;
            }
            self.emit_changed();
            return Ok(());
        };
        if let Some(h) = host_id {
            self.host_call("httpSignInAnswer", json!({"tabId": h, "origin": prompt.origin, "realm": prompt.realm, "username": username, "password": password})).await?;
        }
        if let Some(t) = lock(&self.state).tab_mut(&tab_id) {
            t.http_sign_in = None;
        }
        self.emit_changed();
        self.note_sign_in(&tab_id);
        let _ = self.reload(&tab_id).await;
        Ok(())
    }

    /// `#takeoverSignInTabIds.add(tabId)`: only while the person has the tab in a takeover.
    fn note_sign_in(&self, tab_id: &str) {
        if let Some(arrived) = lock(&self.state).takeover.get_mut(tab_id) {
            *arrived = true;
        }
    }

    async fn dialog_text(&self, tab_id: &str, text: &str) -> String {
        let host_id = lock(&self.state).tab(tab_id).and_then(|t| t.host_id.clone());
        let scrubbed = self.scrub(host_id.as_deref(), text).await;
        js_slice(&self.shell.redact(&scrubbed), 2_000)
    }

    // ---------- the panel ----------

    /// `get visible`: the panel shows the browser now.
    pub fn visible(&self) -> bool {
        lock(&self.state).visible
    }

    /// `setVisible`.
    pub async fn set_visible(&self, input: VisibilityInput) {
        let active = {
            let s = lock(&self.state);
            s.active.clone()
        };
        if input.visible
            && let Some(id) = &active
        {
            self.wake(id).await;
        }
        {
            let mut s = lock(&self.state);
            if !input.visible && input.target.is_some_and(|t| t != s.target) {
                return;
            }
            s.visible = input.visible;
            if let Some(b) = input.bounds {
                s.bounds = Some(inputs::validate_bounds(b));
            }
            if let Some(t) = input.target {
                s.target = t;
            }
        }
        self.apply_view();
    }

    /// `capturePreview`: a 960x600 JPEG of the top of the page (16:10, centred), quality 72.
    pub async fn capture_preview(&self, tab_id: &str) -> AppResult<Value> {
        {
            let s = lock(&self.state);
            let tab = s.tab(tab_id).ok_or_else(|| unknown_tab(tab_id))?;
            if tab.hides_agent_text() {
                return Err(AppError::text("error.backend.browserViewProtected", &[]));
            }
            let busy = tab.pending_operations > 0;
            if let Some((page, frame)) = &tab.preview
                && busy
                && *page == tab.page()
            {
                return Ok(frame.clone());
            }
        }
        self.wake(tab_id).await;
        let first = self.preview_capture(tab_id).await?;
        if first.0 == self.current_page(tab_id) {
            return Ok(first.1);
        }
        let retry = self.preview_capture(tab_id).await?;
        if retry.0 != self.current_page(tab_id) {
            return Err(AppError::text("error.backend.browserPreviewPageChanged", &[]));
        }
        Ok(retry.1)
    }

    fn current_page(&self, tab_id: &str) -> Option<(String, u64)> {
        lock(&self.state).tab(tab_id).map(AppTab::page)
    }

    async fn preview_capture(&self, tab_id: &str) -> AppResult<(Option<(String, u64)>, Value)> {
        let page = self.current_page(tab_id);
        let frame = self
            .enqueue(tab_id, |host_id| async move {
                match tokio::time::timeout(PREVIEW_TIMEOUT, self.screenshot_preview(&host_id)).await {
                    Ok(r) => r,
                    Err(_) => Err(AppError::new("Browser preview timed out.")),
                }
            })
            .await?;
        if let Some(t) = lock(&self.state).tab_mut(tab_id)
            && Some(t.page()) == page
        {
            t.preview = Some((t.page(), frame.clone()));
        }
        Ok((page, frame))
    }

    async fn screenshot_preview(&self, host_id: &str) -> AppResult<Value> {
        use base64::Engine;
        let page = self.hosts.of_tab(host_id).tab_raw(host_id).await.map_err(AppError::from)?;
        let (cdp, session) = (page.cdp(), Some(page.session()));
        let metrics = cdp.send("Page.getLayoutMetrics", json!({}), session).await.map_err(AppError::from)?;
        let viewport = &metrics["cssVisualViewport"];
        let width = viewport["clientWidth"].as_f64().unwrap_or(0.0);
        let height = viewport["clientHeight"].as_f64().unwrap_or(0.0);
        if width <= 0.0 || height <= 0.0 {
            return Err(AppError::new("Browser preview is empty."));
        }
        let mut crop_width = width;
        let mut crop_height = (crop_width / 1.6).round();
        if crop_height > height {
            crop_height = height;
            crop_width = (crop_height * 1.6).round();
        }
        let x = ((width - crop_width) / 2.0).floor().max(0.0) + viewport["pageX"].as_f64().unwrap_or(0.0);
        let y = viewport["pageY"].as_f64().unwrap_or(0.0);
        let clip = json!({"x": x, "y": y, "width": crop_width, "height": crop_height, "scale": 960.0 / crop_width});
        let shot = cdp
            .send("Page.captureScreenshot", json!({"format": "jpeg", "quality": 72, "clip": clip, "fromSurface": true}), session)
            .await
            .map_err(AppError::from)?;
        let data = shot["data"].as_str().unwrap_or("");
        if base64::engine::general_purpose::STANDARD.decode(data).map(|b| b.is_empty()).unwrap_or(true) {
            return Err(AppError::new("Browser preview is empty."));
        }
        Ok(json!({"dataUrl": format!("data:image/jpeg;base64,{data}"), "width": 960, "height": 600}))
    }

    /// `startLiveView` for the window `owner`.
    pub async fn start_live_view(&self, tab_id: &str, owner: &str) -> AppResult<()> {
        if lock(&self.state).tab(tab_id).is_none() {
            self.pane.stop(Some(owner)).await;
            self.emit_changed();
            return Err(AppError::text("error.backend.browserTabNotFound", &[]));
        }
        self.wake(tab_id).await;
        let Some(host_id) = self.page_of(tab_id).await else { return Err(AppError::text("error.backend.browserViewFailed", &[])) };
        self.pane.start(tab_id, &host_id, owner, self.open_dialog_text(tab_id)).await
    }

    /// `stopLiveView` of the window `owner` (also when the window closes).
    pub async fn stop_live_view(&self, owner: &str) {
        self.pane.stop(Some(owner)).await;
    }

    /// `sendLiveViewInput`.
    pub fn send_live_view_input(&self, input: ViewInput) {
        if self.pane.active() {
            self.pane.send_input(input);
        }
    }

    /// `dropLiveViewFiles`.
    pub async fn drop_live_view_files(&self, drop: LiveViewDrop) -> AppResult<()> {
        if self.pane.active() {
            self.pane.drop_files(drop).await?;
        }
        Ok(())
    }

    // ---------- host events ----------

    /// [`Self::host_event`] as a boxed future, for the sessions' event loops (a named type: no cycle through the
    /// session start that spawns them).
    fn host_event_boxed<'a>(&'a self, payload: &'a Value) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(self.host_event(payload))
    }

    async fn host_event(&self, payload: &Value) {
        let kind = payload["kind"].as_str().unwrap_or("");
        let host_id = payload["tabId"].as_str().unwrap_or("").to_string();
        match kind {
            "exited" => {
                let reason = payload["reason"].as_str().unwrap_or("");
                if reason == "crashed" || reason == "host" {
                    self.browser_lost(payload["session"].as_str()).await;
                }
            }
            "tab.created" if !payload["openerId"].is_null() && lock(&self.state).by_host(&host_id).is_none() => {
                self.adopt_popup(&host_id, payload["openerId"].as_str().unwrap_or(""), payload["url"].as_str().unwrap_or(""), payload["title"].as_str().unwrap_or(""))
                    .await;
            }
            "tab.created" | "tab.updated" => {
                let found = lock(&self.state).by_host(&host_id).map(|t| t.id.clone());
                if let Some(id) = found {
                    self.set_info(&id, payload["url"].as_str().unwrap_or(""), payload["title"].as_str().unwrap_or(""));
                }
            }
            "tab.httpSignIn" => {
                let scheme = payload["scheme"].as_str().unwrap_or("").to_ascii_lowercase();
                let https = url::Url::parse(payload["url"].as_str().unwrap_or("")).is_ok_and(|u| u.scheme() == "https");
                if (scheme != "basic" && scheme != "digest") || !https {
                    return;
                }
                let prompt = HttpPrompt {
                    origin: payload["origin"].as_str().unwrap_or("").to_string(),
                    realm: payload["realm"].as_str().unwrap_or("").to_string(),
                    refused: payload["refused"] == json!(true),
                };
                let set = match lock(&self.state).by_host_mut(&host_id) {
                    Some(t) => {
                        t.http_sign_in = Some(prompt);
                        true
                    }
                    None => false,
                };
                if set {
                    self.emit_changed();
                }
            }
            "tab.navigated" => {
                let held_secret = lock(&self.state).by_host(&host_id).filter(|tab| tab.filled_card || tab.secret_document).map(|tab| tab.id.clone());
                if let Some(id) = held_secret {
                    let clear = self.hosts.handle("historyClear", json!({"tabId": host_id}));
                    let _ = tokio::time::timeout(HISTORY_CLEAR_LIMIT, clear).await;
                    let _ = tokio::time::timeout(HISTORY_CLEAR_LIMIT, self.refresh_history(&id)).await;
                }
                let logged = lock(&self.state).by_host(&host_id).map(|tab| tab.id.clone());
                if let Some(id) = logged {
                    self.mask_log(&id, &host_id).await;
                }
                let found = {
                    let mut s = lock(&self.state);
                    let id = s.by_host_mut(&host_id).map(|t| {
                        t.documents += 1;
                        t.http_sign_in = None;
                        t.document_ended();
                        t.id.clone()
                    });
                    if let Some(id) = &id {
                        s.end_agent_code(id);
                    }
                    id
                };
                if found.is_some() {
                    let _ = self.hosts.handle("endDocument", json!({"tabId": host_id})).await;
                    self.apply_view();
                    self.emit_changed();
                }
            }
            "permission.request" => {
                let request = payload.get("request").cloned().filter(|r| !r.is_null());
                let changed = match lock(&self.state).by_host_mut(&host_id) {
                    Some(t) if t.permission_request != request => {
                        t.permission_request = request;
                        true
                    }
                    _ => false,
                };
                if changed {
                    self.emit_changed();
                }
            }
            "dialog.opened" => {
                let (kind, message) = (payload["type"].as_str().unwrap_or(""), payload["message"].as_str().unwrap_or(""));
                self.page_dialog_opened(&host_id, kind, message).await;
            }
            "file.chooser" => match payload["view"].as_u64() {
                Some(view) => self.remote_file_chooser(&host_id, view, payload),
                None => self.pane.file_chooser(&host_id, payload.clone()),
            },
            "cursor" => {
                self.remote.cursor(&host_id, payload["cursor"].as_str().unwrap_or("default"));
            }
            "dialog.closed" => self.page_dialog_closed(&host_id),
            "download" => self.download_event(payload).await,
            "secret.blocked" => {
                if let Some(tab) = lock(&self.state).by_host_mut(&host_id) {
                    tab.secret_blocked = true;
                }
            }
            "recording.state" => {
                let recording = payload["recording"] == json!(true);
                if let Some(tab) = lock(&self.state).by_host_mut(&host_id) {
                    tab.recording = recording;
                }
                self.emit_changed();
            }
            "tab.crashed" => {
                self.pane.tab_gone(&host_id, true);
                self.remote.tab_gone(&host_id, true);
                self.page_crashed(&host_id);
            }
            "tab.closed" => {
                self.pane.tab_gone(&host_id, false);
                self.remote.tab_gone(&host_id, false);
                let found = lock(&self.state).by_host(&host_id).map(|t| t.id.clone());
                if let Some(id) = found {
                    if let Some(t) = lock(&self.state).tab_mut(&id) {
                        t.host_id = None;
                    }
                    if let Err(e) = self.close_tab(&id, false).await {
                        self.shell.log("close popup", &e.message);
                    }
                }
            }
            _ => {}
        }
    }

    /// A page of one tab crashed: as `reloadCrashedPage`, the tab gets its address again.
    fn page_crashed(&self, host_id: &str) {
        let found = {
            let mut s = lock(&self.state);
            let s = &mut *s;
            let (user_control, takeover) = (&s.user_control, &s.takeover);
            s.tabs.iter_mut().find(|t| t.host_id.as_deref() == Some(host_id)).map(|t| {
                let held = user_control.contains_key(&t.id) || takeover.contains_key(&t.id) || t.secret_running || t.filled_card;
                let reload = t.page_crashed(now_ms()) && !held;
                t.pending_restore = reload;
                t.crash_kept = !reload;
                (t.id.clone(), t.crash_text())
            })
        };
        let Some((tab_id, text)) = found else { return };
        let (me, dead) = (self.me.clone(), host_id.to_string());
        self.rt.spawn(async move {
            if let Some(app) = me.upgrade() {
                let _ = app.hosts.handle("closeTab", json!({"tabId": dead})).await;
            }
        });
        self.note_page(&tab_id, crash_message(text));
        self.apply_view();
        self.emit_changed();
    }

    /// `#hostedBrowserLost`: the browser ended on its own; each tab gets a new page when it is used (at most 3 times in
    /// a minute), except a tab that the person controls.
    /// A Chrome ended on its own: the main one (`partition` none) or a session's; its tabs lose their page.
    async fn browser_lost(&self, partition: Option<&str>) {
        let now = now_ms();
        let reopen = {
            let mut s = lock(&self.state);
            s.crashes.retain(|at| now.saturating_sub(*at) < 60_000);
            s.crashes.push(now);
            let reopen = s.crashes.len() <= 3;
            let controlled: HashSet<String> = s.user_control.keys().cloned().collect();
            let in_lost = |t: &AppTab| Self::tab_session(t).map(|x| crate::profiles::browser_tab_partition(&x)).as_deref() == partition;
            let mut lost = Vec::new();
            let mut notes = Vec::new();
            for t in s.tabs.iter_mut().filter(|t| t.host_id.is_some() && in_lost(t)) {
                lost.extend(t.host_id.clone());
                t.page_crashed(now);
                let reload = reopen && !controlled.contains(&t.id);
                if reload {
                    t.pending_restore = true;
                }
                t.crash_kept = !reload;
                notes.push((t.id.clone(), t.crash_text()));
            }
            (reopen, lost, notes)
        };
        let (reopen, lost, notes) = reopen;
        for (tab_id, note) in notes {
            self.note_page(&tab_id, crash_message(note));
        }
        for host_id in lost {
            self.remote.tab_gone(&host_id, true);
        }
        if !reopen {
            self.shell.log("browser", BROWSER_PAGE_CRASH_KEPT);
        } else {
            self.shell.log("browser", BROWSER_PAGE_CRASH_RELOADED);
        }
        self.apply_view();
        self.emit_changed();
    }

    /// `#adoptHostPopup`: a page opened a tab (`window.open`, `target=_blank`); it becomes an app tab of the same owner.
    async fn adopt_popup(&self, host_id: &str, opener_host_id: &str, url: &str, title: &str) {
        let blank = url.is_empty() || url == "about:blank";
        let opener = {
            let s = lock(&self.state);
            if s.destroying {
                return;
            }
            s.by_host(opener_host_id).map(|o| {
                let session = (o.agent_session.clone(), o.profile.clone(), o.private.clone());
                (o.id.clone(), o.owner_thread_id.clone(), o.owner_agent_id.clone(), o.environment.clone(), o.shared_thread_ids.clone(), o.user_opened, s.owned(&o.owner_thread_id, &o.owner_agent_id) < BROWSER_TABS_LIMIT, o.secret_running, session)
            })
        };
        let Some((opener_id, thread, agent, environment, shared, user_opened, has_capacity, opener_secret, (agent_session, profile, private))) = opener else { return };
        let allowed = url::Url::parse(url).is_ok_and(|u| u.scheme() == "http" || u.scheme() == "https");
        let refusal = if opener_secret {
            Some("error.backend.popupSecureInput")
        } else if !blank && !allowed {
            Some("error.backend.popupUnsupportedAddress")
        } else if !self.enabled() {
            Some("error.advanced.browserOff")
        } else if !has_capacity {
            Some("error.backend.popupTabLimit")
        } else {
            None
        };
        if let Some(key) = refusal {
            if let Some(o) = lock(&self.state).tab_mut(&opener_id) {
                o.popup_failure = Some(json!({"id": random_uuid(), "message": source_text(key, &[])}));
            }
            let _ = self.hosts.handle("closeTab", json!({"tabId": host_id})).await;
            self.emit_changed();
            return;
        }
        let mut popup = AppTab::new(random_uuid(), if blank { "about:blank".into() } else { url.to_string() }, thread, agent);
        popup.environment = environment;
        popup.popup = true;
        popup.shared_thread_ids = shared;
        popup.user_opened = user_opened;
        popup.opener_tab_id = Some(opener_id.clone());
        (popup.agent_session, popup.profile, popup.private) = (agent_session, profile, private);
        popup.info = Some((url.to_string(), title.to_string()));
        let popup_id = popup.id.clone();
        {
            let mut s = lock(&self.state);
            s.tabs.push(popup);
            if let Some(o) = s.tab_mut(&opener_id) {
                o.popup_failure = None;
            }
            s.active = Some(popup_id.clone());
        }
        self.attach(&popup_id, host_id);
        self.apply_environment(&popup_id, host_id).await;
        self.apply_view();
        self.emit_changed();
        self.schedule_persist();
    }

    /// The app quits: the pane stops, the tabs are saved as they are and the browser ends.
    pub async fn shutdown(&self) {
        self.pane.stop(None).await;
        self.remote.end_all("The host stopped.");
        let _ = self.persist().await;
        lock(&self.state).destroying = true;
        for t in lock(&self.state).tabs.iter_mut() {
            if let Some(w) = t.watcher.take() {
                w.abort();
            }
        }
        for session in self.hosts.session_hosts() {
            session.host.shutdown().await;
        }
        self.hosts.main().shutdown().await;
        self.sent_files.clear();
        for task in lock(&self.tasks).drain(..) {
            task.abort();
        }
    }
}

fn crash_message(text: &str) -> page_log::PageMessage {
    page_log::PageMessage { kind: "load", level: "error", text: text.to_string(), url: None }
}

fn page_step(host: String, path: String, title: String) -> Value {
    if title.is_empty() { json!({"kind": "page", "host": host, "path": path}) } else { json!({"kind": "page", "host": host, "path": path, "title": title}) }
}

/// `browserSignInCookieFitsHost(cookieDomain, host)`.
pub fn sign_in_cookie_fits_host(cookie_domain: &str, host: &str) -> bool {
    let domain = cookie_domain.strip_prefix('.').unwrap_or(cookie_domain).to_ascii_lowercase();
    let page = host.to_ascii_lowercase();
    let label = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if !domain.split('.').all(label) || page.is_empty() {
        return false;
    }
    domain == page || (domain.contains('.') && page.ends_with(&format!(".{domain}"))) || domain.ends_with(&format!(".{page}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(env: &[(&str, &str)]) -> AppConfig {
        AppConfig { user_data: PathBuf::from("/data"), downloads_root: None, chrome_root: None, languages: vec![], system_version: None, env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn launch_parameters_follow_rust_browser_launch_params() {
        let p = launch_params(&config(&[]));
        assert_eq!(p["profile"], json!("/data/codebot-rust-browser"));
        assert_eq!(p["chromeRoot"], json!("/data/chrome-for-testing"));
        assert_eq!(p["systemChrome"], json!(true));
        assert_eq!(p["browserOrder"], json!(DEFAULT_BROWSER_ORDER));
        assert_eq!(p["browserIdleCloseMs"], json!(300_000));
        assert_eq!(p["importElectronCookies"], json!("/data"));
        assert_eq!((p["lazy"].clone(), p["download"].clone(), p["siteSignIn"].clone()), (json!(true), json!(false), json!(true)));
        let test = launch_params(&config(&[("CODEBOT_CHROME_ROOT", "/root"), ("CODEBOT_BROWSER_IDLE_MINUTES", "0"), ("CODEBOT_BROWSER_COOKIE_IMPORT", "off")]));
        assert_eq!(test["systemChrome"], json!(false));
        assert_eq!(test["chromeRoot"], json!("/root"));
        assert!(test.get("browserIdleCloseMs").is_none());
        assert!(test.get("importElectronCookies").is_none());
        assert_eq!(browser_idle_close_ms(&config(&[("CODEBOT_BROWSER_IDLE_MINUTES", "x")])), Some(300_000));
        assert_eq!(browser_idle_close_ms(&config(&[("CODEBOT_BROWSER_IDLE_MINUTES", "0.5")])), Some(30_000));
        assert_eq!(browser_idle_close_ms(&config(&[("CODEBOT_BROWSER_IDLE_MINUTES", "0x2")])), Some(120_000));
        assert_eq!(browser_idle_close_ms(&config(&[("CODEBOT_BROWSER_IDLE_MINUTES", "inf")])), Some(300_000));
        assert_eq!(browser_idle_close_ms(&config(&[("CODEBOT_BROWSER_IDLE_MINUTES", ".5e1")])), Some(300_000));
        assert_eq!(browser_idle_close_ms(&config(&[("CODEBOT_BROWSER_IDLE_MINUTES", "-1")])), Some(300_000));
        assert!(system_browsers_allowed(&config(&[("CODEBOT_CHROME_ROOT", "/r"), ("CODEBOT_BROWSER_SYSTEM", "on")])));
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn a_second_server_shares_the_program_and_not_the_profile() {
        let server = |env: &[(&str, &str)]| launch_params(&AppConfig { chrome_root: Some("/app/chrome-for-testing".into()), ..config(env) });
        let p = server(&[]);
        assert_eq!((&p["profile"], &p["chromeRoot"]), (&json!("/data/codebot-rust-browser"), &json!("/app/chrome-for-testing")));
        assert_eq!(p["systemChrome"], json!(true));
        assert_eq!(server(&[("CODEBOT_CHROME_ROOT", "/root")])["chromeRoot"], json!("/root"));
    }

    #[test]
    fn teach_page_steps_have_a_title_only_when_known() {
        assert_eq!(page_step("a".into(), "/".into(), String::new()), json!({"kind": "page", "host": "a", "path": "/"}));
        assert_eq!(page_step("a".into(), "/".into(), "T".into())["title"], json!("T"));
    }
}

