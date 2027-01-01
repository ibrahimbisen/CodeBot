//! SHELL-FEAT: the operating system features of the Electron main process (`src/main`) in the Tauri shell. The table of
//! every feature, its TypeScript source, its Rust place and how it was checked is
//! `69bec9a41:docs/rust-migration/status/shell-features.md`.
//!
//! Two states: [`Early`] exists from the first moment (`setup` in `main.rs`): the link slot of the main window and the
//! quit flags, so links and second launches during the first-run migration are kept. [`Started`] exists after the
//! start (`start` in `main.rs`, behind the migration): the preference files, the window place and the tray.
//!
//! App channels of this module ([`handles`]): the four `take-pending` link channels and the app behaviour settings.
pub mod app_behavior;
pub mod background;
pub mod app_icon;
pub mod app_input;
pub mod app_menu;
pub mod chat_invitation_notices;
pub mod clipboard;
pub mod computer_activity;
pub mod crash_note;
pub mod deep_links;
pub mod keys;
pub mod lifecycle;
pub mod linux_desktop;
pub mod logs;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod mouse_buttons;
pub mod navigation;
pub mod lid;
#[cfg(target_os = "macos")]
pub mod lid_helper;
pub mod login_item;
mod login_window;
pub mod agent_replies;
pub mod notifications;
pub mod core_watch;
pub mod health;
pub mod low_memory;
pub mod page_watch;
pub mod permissions;
pub mod power;
pub mod protocols;
pub mod remote_control;
pub mod remote_fullscreen;
pub mod remote_fullscreen_bar;
pub mod remote_window;
pub mod renderer_recovery;
pub mod required_update;
pub mod restart_guard;
pub mod run_marker;
pub mod single_instance;
pub mod start_attempts;
pub mod start_recovery;
pub mod text;
pub mod tray;
pub mod update_feed;
pub mod voice_in_use;
pub mod workflow_notices;
pub mod window_rebuild;
pub mod window_state;
pub mod working;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tauri::webview::{PageLoadEvent, PageLoadPayload};
use tauri::{AppHandle, Manager, WebviewWindow, WebviewWindowBuilder};

use crate::shell;

/// `app.isPackaged`: a bundle of the Tauri CLI (its custom protocol), not `cargo run` or a test.
#[inline(always)]
pub fn packaged() -> bool {
    !tauri::is_dev()
}

/// `readAppVariant(process.env.CODEBOT_APP_VARIANT, app.isPackaged)`.
pub fn app_variant() -> String {
    read_app_variant(std::env::var("CODEBOT_APP_VARIANT").ok().as_deref(), packaged())
}

pub fn read_app_variant(value: Option<&str>, packaged: bool) -> String {
    match value {
        Some(variant @ ("production" | "dev" | "preview")) => variant.to_owned(),
        _ if packaged => "production".to_owned(),
        _ => "dev".to_owned(),
    }
}

/// The state from the first moment.
pub struct Early {
    links: Mutex<deep_links::Router>,
    user_data: PathBuf,
    pub life: lifecycle::Life,
    /// The main page loads (`webContents.isLoadingMainFrame()`): links wait.
    main_loading: AtomicBool,
}

/// The state of the started app.
pub struct Started {
    pub behavior: Arc<app_behavior::AppBehavior>,
    pub bounds: Arc<window_state::Recorder>,
    pub tray: tray::Tray,
    /// The update server URL (`app-update:*`, the updater's feed).
    pub update_feed: Arc<update_feed::UpdateFeed>,
    /// Another update server: its minimum version is read at once ([`required_update`]).
    feed_changed: Arc<tokio::sync::Notify>,
    /// The bounds the main window was made with (the builder and [`main_window_built`] use the same).
    placement: Mutex<Option<window_state::Rect>>,
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn link_options(user_data: &Path) -> deep_links::InviteOptions {
    deep_links::InviteOptions::of_app(
        packaged(),
        non_empty_env("CODEBOT_DEV_REMOTE_ROLE").as_deref(),
        user_data,
        non_empty_env("CODEBOT_AUTH_API_URL").as_deref(),
    )
}

impl Early {
    pub fn link_options(&self) -> deep_links::InviteOptions {
        link_options(&self.user_data)
    }
}

/// `setup`: the link slot (with the link of the launch arguments) and the quit flags; on macOS the `open-url` links.
pub fn setup(app: &AppHandle) {
    let user_data = crate::user_data_dir(app);
    logs::start(&user_data);
    // As Electron after `startMainLog` (this start holds the data folder, `single_instance`): the crash note, the run
    // marker and the start attempts, each with its warning about the previous run.
    let version = app.package_info().version.to_string();
    crash_note::install(&user_data);
    let unclean = run_marker::start(&user_data, &version);
    restart_guard::read_last_run(&user_data, unclean);
    start_attempts::begin(&user_data, &version);
    notifications::setup(app);
    let options = link_options(&user_data);
    let arguments: Vec<String> = std::env::args().collect();
    app.manage(renderer_recovery::Recovery::default());
    page_watch::start(app);
    app.manage(Early {
        links: Mutex::new(deep_links::Router::with_launch_arguments(&arguments, &options)),
        user_data,
        life: lifecycle::Life::default(),
        main_loading: AtomicBool::new(false),
    });
    // macOS opens links with an Apple event (Electron `open-url`). Windows and Linux start a new process with the link
    // as an argument: the launch arguments above and `on_second_instance` take those (the deep-link plugin's own event
    // for them would bring each link twice).
    #[cfg(target_os = "macos")]
    {
        use tauri_plugin_deep_link::DeepLinkExt;
        let links = app.clone();
        app.deep_link().on_open_url(move |event| {
            for url in event.urls() {
                accept_open_url(&links, url.as_str());
            }
        });
        if let Ok(Some(urls)) = app.deep_link().get_current() {
            for url in urls {
                accept_open_url(app, url.as_str());
            }
        }
    }
}

/// `app.on("open-url")`: a link that is no app link is not taken.
#[cfg(target_os = "macos")]
fn accept_open_url(app: &AppHandle, url: &str) {
    let Some(early) = app.try_state::<Early>() else { return };
    if let Some(link) = deep_links::parse_deep_link(url, &early.link_options()) {
        accept_link(app, link);
    }
}

/// The first link of a second launch's arguments (`findDeepLink(argv)`).
pub fn accept_arguments(app: &AppHandle, arguments: &[String]) {
    let Some(early) = app.try_state::<Early>() else { return };
    if let Some(link) = deep_links::find_deep_link(arguments, &early.link_options()) {
        accept_link(app, link);
    }
}

/// `acceptDeepLink`.
pub fn accept_link(app: &AppHandle, link: deep_links::DeepLink) {
    let Some(early) = app.try_state::<Early>() else { return };
    let window = app.get_webview_window(shell::MAIN_LABEL);
    let ready = window.is_some() && !early.main_loading.load(Ordering::SeqCst);
    let accepted = early.links.lock().unwrap_or_else(|e| e.into_inner()).accept(link, ready);
    match accepted {
        deep_links::Accepted::Kept => {}
        deep_links::Accepted::Send { channel, payload } => {
            let Some(window) = window else { return };
            lifecycle::show_main_window(app, &window);
            if shell::emit_to_main_window(app, channel, payload).is_ok() {
                early.links.lock().unwrap_or_else(|e| e.into_inner()).sent();
            }
        }
        deep_links::Accepted::McpAuth { state, code } => {
            crate::service_links::mcp_authorization_code(app, state, code);
        }
        // `receiveMessagingInstall`: the grant goes to the core (`service_links`).
        deep_links::Accepted::MessagingInstall { platform, nonce, grant } => {
            crate::service_links::messaging_install(app, platform, nonce, grant);
        }
    }
}

pub fn main_page_listens(app: &AppHandle) -> bool {
    app.try_state::<Early>().is_some_and(|early| {
        !early.main_loading.load(Ordering::SeqCst)
            && early.links.lock().unwrap_or_else(|e| e.into_inner()).receiver_ready()
    })
}

/// `Builder::on_page_load`: the main page's load makes the link receiver not ready (`onRendererLoadStarted`).
pub fn on_page_load(webview: &tauri::Webview, payload: &PageLoadPayload<'_>) {
    let started = payload.event() == PageLoadEvent::Started;
    renderer_recovery::page_load(webview.app_handle(), webview.label(), payload.url(), started);
    #[cfg(not(target_os = "macos"))]
    if started {
        app_icon::window_loads(webview);
    }
    if webview.label() != shell::MAIN_LABEL {
        return;
    }
    let Some(early) = webview.app_handle().try_state::<Early>() else { return };
    match payload.event() {
        PageLoadEvent::Started => {
            protocols::forget_preview_pages(webview.app_handle());
            early.main_loading.store(true, Ordering::SeqCst);
            early.links.lock().unwrap_or_else(|e| e.into_inner()).renderer_reset();
        }
        PageLoadEvent::Finished => {
            early.main_loading.store(false, Ordering::SeqCst);
            // The renderer loaded: this start finished (`startAttempts.finished()` after `loadRenderer`).
            start_attempts::finished();
        }
    }
}

/// macOS: the web content process of a window ended (`render-process-gone`; WebKit gives no reason).
#[cfg(target_os = "macos")]
pub fn renderer_gone(webview: &tauri::Webview) {
    renderer_recovery::gone(webview.app_handle(), webview.label(), renderer_recovery::Reason::Crashed);
}

/// `onRendererGone` of the main page: links wait for the next main page.
pub fn main_renderer_reset(app: &AppHandle) {
    protocols::forget_preview_pages(app);
    if let Some(early) = app.try_state::<Early>() {
        early.links.lock().unwrap_or_else(|e| e.into_inner()).renderer_reset();
    }
}

/// The channels of this module.
pub fn handles(channel: &str) -> bool {
    CHANNELS.contains(&channel)
}

/// Every request channel of this module, as text for `tools/ipc-coverage.ts` (a test keeps it equal to the modules'
/// constants).
pub const CHANNELS: &[&str] = &[
    "app:get-behavior-preference",
    "app:set-behavior-preference",
    login_window::GET_CHANNEL,
    login_window::SET_CHANNEL,
    "shell:app-input",
    "app-update:get-feed",
    "app-update:set-feed-url",
    "servers:take-pending-invite",
    "plugins:take-pending-listing",
    "marketplace:take-pending-listing",
    "agent-templates:take-pending-link",
];

/// The app channels of this module. Only the main and chat windows call them (the overlay windows have no such API).
pub async fn call(app: &AppHandle, label: &str, channel: &str, args: &[Value]) -> Result<Value, String> {
    if !shell::is_app_window(label) {
        return Err(format!("{channel} is not available in this window."));
    }
    if channel == app_input::CHANNEL {
        return app_input::handle(app, label, args.first().unwrap_or(&Value::Null));
    }
    if deep_links::CHANNELS.contains(&channel) {
        let early = app.try_state::<Early>().ok_or("The app is not ready.")?;
        return Ok(early.links.lock().unwrap_or_else(|e| e.into_inner()).take(channel));
    }
    let started = app.try_state::<Started>().ok_or("The app is not ready.")?;
    let behavior = Arc::clone(&started.behavior);
    match channel {
        login_window::GET_CHANNEL => login_window::get(app).await,
        login_window::SET_CHANNEL => {
            let action = login_window::parse_set_input(args.first().unwrap_or(&Value::Null))?;
            login_window::set(app, action).await
        }
        app_behavior::GET_CHANNEL => run_blocking(move || Ok(behavior.get())).await,
        app_behavior::SET_CHANNEL => {
            let change = app_behavior::parse_change(args.first().unwrap_or(&Value::Null))?;
            run_blocking(move || behavior.set(&change)).await
        }
        update_feed::GET_CHANNEL => Ok(started.update_feed.current().to_json()),
        update_feed::SET_CHANNEL => {
            let url = update_feed::parse_set_input(args.first().unwrap_or(&Value::Null))?;
            let feed = Arc::clone(&started.update_feed);
            let before = feed.current().url;
            let saved = run_blocking(move || feed.set_saved(url.as_deref()).map(|feed| feed.to_json())).await?;
            // `updateFeed.connect`: a new server restarts the updater's checks (`updater.setFeed`).
            let after = started.update_feed.current().url;
            if after != before
                && let Some(native) = app.try_state::<Arc<crate::native::Native>>()
            {
                native.updates().set_feed(after.is_some());
                started.feed_changed.notify_one();
            }
            Ok(saved)
        }
        _ => Err(format!("channel not implemented in the Rust shell: {channel}")),
    }
}

/// File and login item work off the async workers.
async fn run_blocking(work: impl FnOnce() -> Result<Value, String> + Send + 'static) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string())?
}

/// `start`: the app behaviour settings (and the login item), the window place, the tray and the app menu. Runs before
/// the main window opens.
pub fn start(app: &AppHandle, user_data: &Path) {
    let login_item = login_item::create(packaged(), &app_variant());
    let behavior = app_behavior::AppBehavior::load(
        user_data.join(app_behavior::APP_BEHAVIOR_PREFERENCE_FILE),
        login_item,
        app_behavior::Offers::desktop(std::env::consts::OS),
    );
    #[cfg(target_os = "macos")]
    let behavior = behavior.with_lid(lid::create());
    let behavior = behavior.with_background(background::service(user_data).map(|service| background::Background::new(user_data, service)));
    let behavior = Arc::new(behavior);
    let bounds = window_state::Recorder::new(user_data.join(window_state::MAIN_WINDOW_STATE_FILE));
    bounds.restore();
    app.manage(Started {
        behavior: Arc::clone(&behavior),
        bounds,
        tray: tray::Tray::default(),
        update_feed: Arc::new(update_feed::for_app(user_data, packaged())),
        feed_changed: Arc::default(),
        placement: Mutex::new(None),
    });
    // `refreshLoginItem` once at the start, off the main thread.
    let refresh = Arc::clone(&behavior);
    std::thread::spawn(move || refresh.refresh_login_item());
    let engine = Arc::clone(&behavior);
    std::thread::spawn(move || engine.start_background_engine());
    // `tray.sync(appBehavior.keepRunningInBackground)` now and after each change.
    sync_tray(app);
    let handle = app.clone();
    let menu_engine = AtomicBool::new(behavior.background_engine());
    behavior.subscribe(move || {
        sync_tray(&handle);
        let on = background_engine_on(&handle);
        if menu_engine.swap(on, Ordering::SeqCst) != on {
            let app = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                if let Err(error) = app_menu::install_menu(&app) {
                    tracing::warn!(%error, "the app menu could not be made");
                }
                power::sync(&app);
            });
        }
    });
    if let Err(error) = app_menu::install(app) {
        tracing::warn!(%error, "the app menu could not be made");
    }
    crate::title_bar::start(app);
    app.on_menu_event(|app, event| app_input::on_menu_event(app, event.id().as_ref()));
    // `updater.start()`: the first check 12 s after the start when an update server is set.
    if let (Some(native), Some(started)) = (app.try_state::<Arc<crate::native::Native>>(), app.try_state::<Started>()) {
        native.updates().start(started.update_feed.current().url.is_some());
        if packaged() {
            let (feed, changed) = (Arc::clone(&started.update_feed), Arc::clone(&started.feed_changed));
            required_update::start(feed, native.updates().clone(), changed);
        }
    }
    // `workflows.on("notice", forwardWorkflowNotice)`.
    workflow_notices::start(app);
    chat_invitation_notices::start(app);
    // `forwardAgentEvent` -> `notifyAgentEvent`: a reply notifies when the app is not focused.
    agent_replies::start(app);
    computer_activity::start(app);
    working::start(app);
    core_watch::start(app);
    restart_guard::start(app);
    tray::watch_remote_control(app);
    #[cfg(target_os = "macos")]
    keys::install(app);
    #[cfg(target_os = "macos")]
    mouse_buttons::install(app);
    power::start(app);
    #[cfg(target_os = "macos")]
    lid::start(app);
}

fn sync_tray(app: &AppHandle) {
    if let Some(started) = app.try_state::<Started>() {
        started.tray.sync(app, started.behavior.keep_running_in_background());
        started.tray.set_background_engine(app, started.behavior.background_engine());
    }
}

pub fn background_engine_on<R: tauri::Runtime>(app: &AppHandle<R>) -> bool {
    app.try_state::<Started>().is_some_and(|started| started.behavior.background_engine())
}

pub fn stay_stopped(app: &AppHandle) {
    if let Some(started) = app.try_state::<Started>() {
        started.behavior.stay_stopped();
    }
}

pub fn background_at_exit(app: &AppHandle) -> Option<i32> {
    app.try_state::<Started>().and_then(|started| started.behavior.background_at_exit())
}

pub fn restart_for_newer(app: &AppHandle, message: &single_instance::Message) {
    if !background_engine_on(app) {
        return;
    }
    let Some(version) = message.version.as_deref() else { return };
    let same_program = std::env::current_exe().ok().zip(message.argv.first()).is_some_and(|(own, other)| own == Path::new(other));
    if !same_program || !start_attempts::is_newer_release(version, &app.package_info().version.to_string()) {
        return;
    }
    let Some(native) = app.try_state::<Arc<crate::native::Native>>() else { return };
    tracing::info!(version, "a newer CodeBot was started; the running one restarts when no agent works");
    if let Err(error) = native.updates().restart_when_idle(crate::update::IdleTarget::Relaunch) {
        tracing::warn!(%error, "the restart into the newer version was not planned");
    }
}

/// `appBehavior.keepRunningInBackground` (false before the start).
pub fn keep_running_in_background(app: &AppHandle) -> bool {
    app.try_state::<Started>().is_some_and(|started| started.behavior.keep_running_in_background())
}

/// `onHiddenWhileWorking`: the tray stays while the main window was hidden with agents at work.
pub fn set_hidden_while_working(app: &AppHandle, hidden: bool) {
    if let Some(started) = app.try_state::<Started>() {
        started.tray.set_hidden_while_working(app, hidden);
    }
}

/// `workingAgents()`: the agents at work, as the last read of the agent service left them ([`working::Working`]), and
/// the agents of the other servers of this computer. The close question, the quit guard and the hidden reload read this
/// list; the list follows each agent event.
pub fn working_agents(app: &AppHandle) -> Vec<Value> {
    let mut agents = app.try_state::<Arc<working::Working>>().map(|working| working.agents()).unwrap_or_default();
    agents.extend(agents_of_other_servers(app));
    agents
}

/// `localServers?.workingAgents()`: a quit stops these servers too.
pub fn agents_of_other_servers(app: &AppHandle) -> Vec<Value> {
    app.try_state::<Arc<crate::core::Core>>()
        .and_then(|core| core.context().map(codebot_core::channels::local_servers::working_agents))
        .unwrap_or_default()
}

/// `workflowRuntime.working()`: a restart would stop a step of a workflow.
pub fn workflow_working(app: &AppHandle) -> bool {
    app.try_state::<Arc<crate::core::Core>>()
        .and_then(|core| core.context().map(codebot_core::channels::workflows::working))
        .unwrap_or_default()
}

/// Stop all agents (`service.interruptAll()`): every running turn of this computer stops.
pub fn interrupt_all_agents(app: &AppHandle) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>().map(|core| Arc::clone(core.inner())) else {
        tracing::warn!("Stop all agents: the core has not started");
        return;
    };
    let agents = core.app_services().agents();
    core.runtime_handle().spawn(async move { agents.interrupt_all().await });
}

/// The tray's "Stop all remote control" (`host.stopRemoteControl()`): every remote desktop session of this computer
/// closes.
pub fn stop_remote_control(app: &AppHandle) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>().map(|core| Arc::clone(core.inner())) else {
        tracing::warn!("Stop all remote control: the core has not started");
        return;
    };
    tauri::async_runtime::spawn(async move {
        if let Err(error) = crate::core::Core::request(&core, "host:stop-remote-control", Value::Null).await {
            tracing::warn!(?error, "Stop all remote control failed");
        }
    });
}

/// `updater.checkForUpdates()` of the menu.
pub fn check_for_updates(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(native) = app.try_state::<Arc<crate::native::Native>>().map(|state| Arc::clone(state.inner())) else {
            return;
        };
        if let Err(error) = crate::native::call(&app, &native, "update:check", &[]).await {
            tracing::warn!(%error, "the update check of the menu failed");
        }
    });
}

/// The manifest URL of the Tauri updater in the current update feed (`updateFeed.fileUrl`), if a feed is set.
#[cfg_attr(not(feature = "updater"), allow(dead_code))]
pub fn update_endpoint(app: &AppHandle) -> Option<url::Url> {
    let started = app.try_state::<Started>()?;
    update_feed::file_url(&started.update_feed.current().url?, update_feed::TAURI_MANIFEST)
}

/// `isQuitGuarded(quitGuard())` for ⌘Q.
pub fn quit_guarded(app: &AppHandle) -> bool {
    let Some(started) = app.try_state::<Started>() else { return false };
    started.behavior.quit_guard().guards()
}

/// `APP_INTERFACE_SIZES` and `DEFAULT_APP_INTERFACE_SIZE` (`packages/contracts/src/app-interface-size.ts`).
pub const INTERFACE_SIZES: [u64; 10] = [67, 75, 80, 90, 100, 110, 125, 150, 175, 200];
pub const DEFAULT_INTERFACE_SIZE: u64 = 100;

/// `InterfaceSizeService.step`: the next size of the list (it stays at its ends), or the default. As in TypeScript an
/// unknown size counts as index -1 (`indexOf`).
pub fn next_interface_size(current: u64, step: app_menu::SizeStep) -> u64 {
    let index = INTERFACE_SIZES.iter().position(|size| *size == current).map_or(-1, |index| index as i64);
    let last = INTERFACE_SIZES.len() as i64 - 1;
    match step {
        app_menu::SizeStep::Default => DEFAULT_INTERFACE_SIZE,
        app_menu::SizeStep::Larger => INTERFACE_SIZES[(index + 1).clamp(0, last) as usize],
        app_menu::SizeStep::Smaller => INTERFACE_SIZES[(index - 1).clamp(0, last) as usize],
    }
}

/// The View menu's size items (`interfaceSize.step`) through the app's interface size channels, once the shell
/// serves them (`app:get-interface-size-preference`, `app:set-interface-size-preference`).
pub fn interface_size_step(app: &AppHandle, step: app_menu::SizeStep) {
    const GET: &str = "app:get-interface-size-preference";
    const SET: &str = "app:set-interface-size-preference";
    let Some(core) = app.try_state::<Arc<crate::core::Core>>().map(|state| Arc::clone(state.inner())) else { return };
    if !core.has_method(GET) || !core.has_method(SET) {
        tracing::warn!(step = step.name(), "the interface size: the Tauri shell does not serve its channels yet");
        return;
    }
    tauri::async_runtime::spawn(async move {
        let current = core.request(GET, Value::Null).await.ok().and_then(|answer| answer.get("percent").and_then(Value::as_u64));
        let next = next_interface_size(current.unwrap_or(DEFAULT_INTERFACE_SIZE), step);
        if Some(next) != current
            && let Err(error) = core.request(SET, json!({ "percent": next })).await
        {
            tracing::warn!(error = %error.message, "The interface size could not be saved.");
        }
    });
}

/// The builder of the main window: its place and size (`createWindow` with `resolveMainWindowBounds`).
pub fn main_window_builder<'a>(app: &AppHandle, builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    let started = app.try_state::<Started>();
    let stored = started.as_ref().and_then(|started| started.bounds.current());
    let bounds = window_state::initial_bounds(app, stored);
    if let Some(started) = started {
        *started.placement.lock().unwrap_or_else(|e| e.into_inner()) = Some(bounds);
    }
    builder
        .position(f64::from(bounds.x), f64::from(bounds.y))
        .inner_size(f64::from(bounds.width), f64::from(bounds.height))
        .min_inner_size(f64::from(window_state::MINIMUM_SIZE.width), f64::from(window_state::MINIMUM_SIZE.height))
}

/// The built main window: its exact place (Windows, Linux), its events and its menu (Windows, Linux).
pub fn main_window_built(window: &WebviewWindow) {
    let app = window.app_handle();
    let placement = app.try_state::<Started>().and_then(|started| started.placement.lock().unwrap_or_else(|e| e.into_inner()).take());
    if let Some(bounds) = placement {
        window_state::place(window, bounds);
    }
    let events = window.clone();
    window.on_window_event(move |event| lifecycle::on_main_window_event(&events, event));
    app_menu::attach(window);
    crate::title_bar::watch(window);
    renderer_recovery::window_made(window);
    navigation::guard(window);
}

/// A built chat window: its menu (Windows, Linux).
pub fn chat_window_built(window: &WebviewWindow) {
    app_menu::attach(window);
    crate::title_bar::watch(window);
    renderer_recovery::window_made(window);
    navigation::guard(window);
    #[cfg(target_os = "macos")]
    {
        let (app, label) = (window.app_handle().clone(), window.label().to_owned());
        window.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::Focused(false)) {
                keys::blur(&app, &label);
            }
        });
    }
}

/// The builder of each main and chat window: the key input and context menu script (`app_input`), and no new windows
/// from the page (`setWindowOpenHandler(() => ({ action: "deny" }))`; WebView2 would open its own popup window). On
/// Windows the main-frame navigation guard is the builder's (`navigation`).
pub fn app_window_builder<'a>(builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    let builder = builder.initialization_script(app_input::script()).on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny);
    #[cfg(windows)]
    let builder = builder.on_navigation(navigation::allowed);
    builder
}

/// `rememberMainWindowBounds(window.getNormalBounds())`.
pub fn remember_window_state(window: &WebviewWindow) {
    let app = window.app_handle();
    let (Some(started), Some(bounds)) = (app.try_state::<Started>(), window_state::window_bounds(window)) else { return };
    started.bounds.remember(bounds);
}

/// `flushMainWindowBounds`.
pub fn flush_window_state(app: &AppHandle) {
    let Some(started) = app.try_state::<Started>() else { return };
    let bounds = app.get_webview_window(shell::MAIN_LABEL).and_then(|window| window_state::window_bounds(&window));
    started.bounds.flush(bounds);
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_channel_list_is_the_modules_constants() {
        let mut modules = vec![
            super::app_behavior::GET_CHANNEL,
            super::app_behavior::SET_CHANNEL,
            super::app_input::CHANNEL,
            super::login_window::GET_CHANNEL,
            super::login_window::SET_CHANNEL,
            super::update_feed::GET_CHANNEL,
            super::update_feed::SET_CHANNEL,
        ];
        modules.extend(super::deep_links::CHANNELS);
        let mut listed = super::CHANNELS.to_vec();
        modules.sort_unstable();
        listed.sort_unstable();
        assert_eq!(listed, modules);
    }

    use super::*;

    #[test]
    fn the_app_variant_follows_electron() {
        assert_eq!(read_app_variant(Some("preview"), true), "preview");
        assert_eq!(read_app_variant(Some("other"), true), "production");
        assert_eq!(read_app_variant(None, false), "dev");
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/app-icon.ts")).unwrap();
        assert!(source.contains("const APP_VARIANTS = [\"production\", \"dev\", \"preview\"] as const"));
        assert!(source.contains("return isPackaged ? \"production\" : \"dev\";"));
    }

    #[test]
    fn the_interface_size_steps() {
        use app_menu::SizeStep::{Default, Larger, Smaller};
        assert_eq!(next_interface_size(100, Larger), 110);
        assert_eq!(next_interface_size(100, Smaller), 90);
        assert_eq!(next_interface_size(200, Larger), 200);
        assert_eq!(next_interface_size(67, Smaller), 67);
        assert_eq!(next_interface_size(150, Default), 100);
        assert_eq!(next_interface_size(101, Larger), 67, "an unknown size is index -1, as `indexOf` gives");
        assert_eq!(next_interface_size(101, Smaller), 67);
        let contract = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/app-interface-size.ts")).unwrap();
        assert!(contract.contains("export const APP_INTERFACE_SIZES = [67, 75, 80, 90, 100, 110, 125, 150, 175, 200] as const;"));
        assert!(contract.contains("export const DEFAULT_APP_INTERFACE_SIZE: AppInterfaceSize = 100;"));
    }

    #[test]
    fn the_channels_of_this_module() {
        for channel in deep_links::CHANNELS.iter().chain(&[app_behavior::GET_CHANNEL, app_behavior::SET_CHANNEL]) {
            assert!(handles(channel), "{channel}");
        }
        for other in ["app:open-url", "shell:take-pending-deep-links", "servers:invite", "app:get-info"] {
            assert!(!handles(other), "{other}");
        }
    }
}
