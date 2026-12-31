//! Tauri 2 shell. Hosts the existing SolidJS renderer; `ipc_invoke` is the single command the
//! Electron-preload shim forwards every `ipcRenderer.invoke(channel, ...args)` to. It forwards to the in-process codebot-core (explorer,
//! catalog and os services); the rest of the app stays on the preview mock for now.
#![allow(clippy::needless_pass_by_value)]
// Windows: a release build is a window program, so the system opens no terminal window for it. A debug build keeps the
// console for its log. Every console program that the app starts then needs `codebot_bridge::process::hide_console`
// (or `CREATE_NO_WINDOW`), else it opens a terminal window of its own (`crates/bridge/tests/no_console_window.rs`).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

use std::sync::Arc;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager, State};

// `app:get-info`: the app's name, version, platform and variant, and the facts of this computer.
mod app_info;
// Big pasted files: their bytes as a raw body, staged as files for the core's import (not one 16 MiB frame).
mod attachment_import;
// The `browser` and `browserInput` channels: the agents' browser, its live view and the detached browser window.
mod browser;
// macOS: the move of an installed `OpenBot Code.app` to `CodeBot.app` at the start.
mod bundle_name;
#[cfg(windows)]
mod caption_overlay;
// The colour sampler for the page's eyedropper (macOS).
mod color_pick;
mod contacts;
// The renderer's IPC contract (generated table): kinds and server scopes of the channels.
mod contract;
mod core;
mod dialogs;
// The kinds (file or folder) of the paths of a native drop.
mod drops;
// The shell's effects for the core's channel groups: links, clipboard, dialogs (`codebot_app_services::ShellEffects`).
mod effects;
// SHELL-FEAT: the OS features of the Electron main process (menus, tray, links, window place, quit, permissions).
mod features;
mod host_update;
// The test mode's line per renderer IPC call (channel and outcome).
mod ipc_log;
// The app's link opener (`openLink`, the link preference, the browser list).
mod links;
// Live pages: child web views and the codebot-live scheme (off unless CODEBOT_TAURI_LIVE_PAGES=1; the guard is always on).
mod live_pages;
// The app data folder and the first-run migration from the Electron app (off unless CODEBOT_TAURI_MIGRATE=1).
mod migration;
mod native;
mod native_guard;
// Dynamic Island, agent dock and Picture in Picture windows (on; CODEBOT_TAURI_OVERLAYS=0 turns them off).
mod overlays;
mod page_preview;
// The rule that lets a window run only the files of the app, and the log of what it stopped.
mod page_rule;
mod page_save;
mod prefs;
// The quit steps of Tauri's exit requests and of the system's quit on macOS (Dock, log out, shut down).
mod quit;
mod release_defaults;
mod routes;
mod screen_capture;
#[cfg(target_os = "macos")]
mod remote_screen;
#[cfg(target_os = "linux")]
mod remote_screen_linux;
#[cfg(windows)]
mod remote_screen_windows;
// The deep links that go to a service of the core (Slack and Discord installs).
mod service_links;
mod session_environment;
mod shell;
// The hidden page of the team WebRTC transport and its two commands (off unless CODEBOT_RUST_TEAM_WEBRTC=1).
mod team_webrtc;
mod terminal;
// The parts of the test mode (`codebot_os::test_mode`). A release has no command and no switch of them; what is left
// there answers "not in the test mode".
// TAURI-COMPAT's test hooks for the screen walk in the shell: test drags, the appearance and the test colour.
#[cfg_attr(not(any(debug_assertions, feature = "test-mode")), allow(dead_code, unused_imports, unused_macros))]
mod test_compat;
#[cfg_attr(not(any(debug_assertions, feature = "test-mode")), allow(dead_code, unused_imports, unused_macros))]
mod test_input;
#[cfg_attr(not(any(debug_assertions, feature = "test-mode")), allow(dead_code, unused_imports, unused_macros))]
mod test_render;
mod title_bar;
mod update;
mod velm;
mod velm_save;
mod windows;
// WS's shell channels: `hidden-reload:answer` and `shell:process-memory` (the calling window's memory).
mod ws_groups;
// The web data of the windows in the test mode: a store per data folder, removed at the quit when asked.
mod web_data;
use core::Core;

static STARTED: OnceLock<Instant> = OnceLock::new();

/// Renderer to Rust bridge: `channel` is the Electron IPC channel name, `args` the invoke arguments.
/// Order: the spike and window channels (windows, deep links), then the native shell channels (`native.rs`: links,
/// dialogs, updater), then the app channels built on internal core methods (`routes.rs`: notifications, machine
/// load), then the core methods that are app channels themselves (`codebot_core::domain_endpoints::RENDERER_METHODS`,
/// the explorer). Everything else is rejected, never guessed: no internal core name (`db:`, `os:`, `runtime:`, ...)
/// is reachable from the renderer.
#[tauri::command]
async fn ipc_invoke(
    app: AppHandle,
    webview: tauri::Webview,
    core: State<'_, Arc<Core>>,
    native: State<'_, Arc<native::Native>>,
    routes: State<'_, Arc<routes::Routes>>,
    channel: String,
    args: Vec<Value>,
) -> Result<Value, String> {
    if shell::TEST_BUILD && std::env::var_os("SPIKE_TRACE").is_some() {
        eprintln!("[ipc] {channel}");
    }
    if !shell::test_mode() {
        return dispatch(app, webview, core, native, routes, channel, args).await;
    }
    // Test mode: one line per call with its outcome (`ipc_log`).
    let (window, name, started) = (webview.label().to_owned(), channel.clone(), Instant::now());
    let result = dispatch(app, webview, core, native, routes, channel, args).await;
    ipc_log::record(&window, &name, &result, started.elapsed());
    result
}

/// The routes of [`ipc_invoke`], in the order given there.
async fn dispatch(
    app: AppHandle,
    webview: tauri::Webview,
    core: State<'_, Arc<Core>>,
    native: State<'_, Arc<native::Native>>,
    routes: State<'_, Arc<routes::Routes>>,
    channel: String,
    mut args: Vec<Value>,
) -> Result<Value, String> {
    // W-17: file ids of this window become paths; a raw path where only an id is taken is refused.
    if let (Some(first), Some(drops)) = (args.first_mut(), tauri::Manager::try_state::<drops::LastDrops>(&app)) {
        drops.vet(webview.label(), &channel, first)?;
    }
    let first = args.first().cloned().unwrap_or(Value::Null);
    match channel.as_str() {
        test if shell::TEST_BUILD && test == "spike:ping" => return Ok(json!({ "pong": first })),
        test if shell::TEST_BUILD && test == "spike:emit" => {
            shell::emit_to_app_windows(&app, "spike:event", json!({ "hello": "from rust" }))
                .map_err(|e| e.to_string())?;
            return Ok(Value::Null);
        }
        "app:open-chat-window" => {
            let text = |key: &str| first.get(key).and_then(Value::as_str).map(str::to_owned);
            let (Some(server), Some(agent)) = (text("serverId"), text("agentId")) else {
                return Err("open-chat-window needs serverId and agentId".into());
            };
            return shell::open_chat_window(&app, &server, &agent).map(|()| Value::Null).map_err(|e| e.to_string());
        }
        "live-pages:open-window" => {
            contract::require_main_window(&channel, webview.label())?;
            return live_pages::page_windows::open(&app, &first);
        }
        "app:get-chat-windows" => return Ok(Value::Array(shell::chat_window_targets(&app))),
        app_info::CHANNEL => return app_info::facts(&app).map(|facts| app_info::info(&facts)),
        _ => {}
    }
    // Links, app behaviour settings (`features`).
    if features::handles(&channel) {
        return features::call(&app, webview.label(), &channel, &args).await;
    }
    // The island, dock and Picture in Picture channels (on; CODEBOT_TAURI_OVERLAYS=0 turns them off).
    if overlays::handles(&channel) {
        return overlays::call(&app, webview.label(), &channel, &args).await;
    }
    if browser::handles(&channel) {
        return browser::call(&app, webview.label(), &channel, &args).await;
    }
    if terminal::handles(&channel) {
        return terminal::call(&app, webview.label(), &channel, &args).await;
    }
    if ws_groups::handles(&channel) {
        return ws_groups::call(&app, webview.label(), &channel, &args).await;
    }
    if native::handles(&channel) {
        return native::call(&app, &native, &channel, &args).await;
    }
    if routes::handles(&channel) {
        return routes.call(&ShellEffects { app: &app, core: &core }, &channel, &args).await;
    }
    if core.has_method(&channel) {
        // Velm, the live pages and their shares answer the main window only (`requireMainRenderer`).
        contract::require_main_window(&channel, webview.label())?;
        // A group's handler that routes other servers itself (`codebot_core::channels::Group::remote`) gets every scope.
        if !codebot_core::channels::routes_remote(&channel) {
            contract::require_local_server(&channel, &first)?;
        }
        // The calling window, for the channels that keep state per window (`windows::stamp`); never the page's value.
        let params = windows::stamp(&channel, webview.label(), first);
        return core.request(&channel, params).await.map_err(contract::rejection);
    }
    Err(format!("{}{channel}", ipc_log::NOT_IMPLEMENTED))
}

/// The effects of `routes.rs` in the running shell: the in-process core (every method, internal ones included) and
/// the system opener.
struct ShellEffects<'a> {
    app: &'a AppHandle,
    core: &'a Arc<Core>,
}

impl routes::Effects for ShellEffects<'_> {
    async fn core(&self, method: &str, params: Value) -> Result<Value, String> {
        self.core.request(method, params).await.map_err(|e| e.message)
    }

    fn open_url(&self, url: &str) -> Result<(), String> {
        use tauri_plugin_opener::OpenerExt;
        self.app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
    }
}

/// The app data folder: `CODEBOT_USER_DATA` (set by the caller, or by `migration::choose_user_data` from
/// `--user-data-dir` or the Electron folder; the core reads the same), else the shell's own app data folder.
pub(crate) fn user_data_dir(app: &AppHandle) -> PathBuf {
    match std::env::var_os("CODEBOT_USER_DATA").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir().join("codebot-tauri-shell")),
    }
}

/// [`user_data_dir`] before the app exists (no `AppHandle` yet): `CODEBOT_USER_DATA`, else Tauri's `app_data_dir`
/// (the system's data folder and the app's identifier). `None` when the system has no data folder.
fn early_user_data(identifier: &str) -> Option<PathBuf> {
    match std::env::var_os("CODEBOT_USER_DATA").filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => dirs::data_dir().map(|dir| dir.join(identifier)),
    }
}

/// `velm:save-file` (`velm_save.rs`): the bytes of a Velm export are the raw body of the request, the file name and the
/// MIME type are headers (the shim in `web/src/electron-shim.ts` sends them so). Only the main window, only while Velm
/// is on; the bytes go only to the path the user picks in the save panel. Answers `{saved}`.
#[tauri::command]
async fn velm_save_file(
    app: AppHandle,
    webview: tauri::Webview,
    core: State<'_, Arc<Core>>,
    request: tauri::ipc::Request<'_>,
) -> Result<Value, String> {
    velm::check_caller(velm_save::CHANNEL, webview.label())?;
    velm_save::require_velm(&core.velm_snapshot())?;
    let file = velm_save::parse(request.headers(), request.body())?;
    let downloads = app.path().download_dir().ok();
    let choose = |panel: dialogs::FileRequest| async move {
        if let Some(answer) = test_input::save_answer(panel.file_name.as_deref()) {
            return Ok(answer);
        }
        Ok(dialogs::save(&app, &panel).await?.map(PathBuf::from))
    };
    let saved = velm_save::save(&file, downloads, choose, velm_save::write_from_command).await?;
    Ok(json!({ "saved": saved }))
}

/// An import of big files (`attachment_import.rs`): the bytes are the raw body of the request, the list of the files and
/// the server a header (the shim sends imports over `attachment_import::THRESHOLD_BYTES` so).
/// The shell stages the files in a private folder of its own and asks the core to import them by path; the answer is
/// the core's, the same `DraftAttachment[]` as the app call. The checks of the app call (server scope) apply.
#[tauri::command]
async fn attachment_import_data(
    app: AppHandle,
    core: State<'_, Arc<Core>>,
    request: tauri::ipc::Request<'_>,
) -> Result<Value, String> {
    let import = attachment_import::parse(request.headers(), request.body())?;
    let scope = json!({ "serverId": import.server_id });
    if !codebot_core::channels::routes_remote(attachment_import::CHANNEL) {
        contract::require_local_server(attachment_import::CHANNEL, &scope)?;
    }
    let root = user_data_dir(&app).join("attachment-imports");
    // The bytes are the request's own (no copy); writing them is short next to the import that copies them again.
    let staged = attachment_import::stage(&root, &import.files).map_err(|error| error.to_string())?;
    let params = attachment_import::import_params(&import.server_id, import.request_id.as_deref(), &staged);
    let answer = core.request(attachment_import::IMPORT_METHOD, params).await.map_err(contract::rejection);
    drop(staged);
    answer
}

/// The file of the report `kind` in `dir`: the page names it, so a plain name only (no folder, no `/` or `\`, no
/// absolute path), as the render test's snapshots (`test_render::check_name`, W-17 item 6).
fn spike_report_file(dir: &std::path::Path, kind: &str) -> Result<PathBuf, String> {
    test_render::check_name(kind)?;
    Ok(dir.join(format!("{kind}.json")))
}

/// Renderer reports probe results / first paint. Writes JSON next to `SPIKE_REPORT_DIR` when set. Test builds only
/// ([`shell::TEST_BUILD`], W-17 item 6); a release does nothing and answers null, because the page awaits its
/// first-paint report and an error there would replace the whole page.
#[tauri::command]
fn spike_report(kind: String, data: String) -> Result<Value, String> {
    if !shell::TEST_BUILD {
        return Ok(Value::Null);
    }
    let since_start_ms = STARTED.get().map_or(0, |t| t.elapsed().as_millis());
    eprintln!("[spike] {kind} at +{since_start_ms} ms: {} bytes", data.len());
    if let Ok(dir) = std::env::var("SPIKE_REPORT_DIR") {
        let path = spike_report_file(std::path::Path::new(&dir), &kind)?;
        let body = format!("{{\"since_process_start_ms\":{since_start_ms},\"data\":{data}}}");
        std::fs::write(path, body).map_err(|e| e.to_string())?;
    }
    if kind == "first-paint" && std::env::var("SPIKE_EXIT_AFTER_REPORT").is_ok() {
        std::process::exit(0);
    }
    Ok(json!({ "since_process_start_ms": since_start_ms }))
}

/// [`start`]; a start that fails is a failed start attempt (Electron `startAttempts.failed("error")`).
fn tracked_start(handle: &AppHandle) -> tauri::Result<()> {
    let version = handle.package_info().version.to_string();
    let folder = user_data_dir(handle);
    let open = move || codebot_db::store::CodeBotDb::open_for_app(&folder, &version).map(drop);
    migration::open_data_then(handle, open, |handle, opened| {
        if let Err(error) = opened {
            return features::start_recovery::data_did_not_open(handle, &error, tracked_start);
        }
        let started = start(handle);
        if started.is_err() {
            features::start_attempts::failed(features::start_attempts::Failure::Error);
        }
        started
    })
}

/// The start of the app after the first-run migration (`migration::before_start`): the core, the app state, deep
/// links, the tray, the main window and the overlay windows.
fn start(handle: &AppHandle) -> tauri::Result<()> {
    let events = handle.clone();
    // Only app events of the core reach the renderer (`core::renderer_events`); internal ones stay here. They
    // go to the main and chat windows (`velm:` events to the main window only), the preference events of
    // `shell::ALL_WINDOW_EVENTS` to every window, as in Electron.
    // The core also keeps the app's preference files of the data folder (`codebot_core::app_prefs`).
    // `main` chose the key source of the process (the system key store only in a packaged app outside the test mode,
    // `shell::uses_test_keys`); the config says the same (`with_system_key_store`).
    let main_window_events = handle.clone();
    let core = Core::start(
        core::services_config()
            .with_user_data(user_data_dir(handle))
            .with_app_version(handle.package_info().version.to_string())
            // `app.isPackaged` and the resource folder (packaged: the bundle's resources; a development run: the
            // repository's `.codebot-build`, as Electron's `resolve(".codebot-build/...")`).
            .with_packaged(features::packaged())
            .with_system_key_store(!shell::uses_test_keys())
            .with_resources(if features::packaged() {
                handle.path().resource_dir().ok()
            } else {
                Some(std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.codebot-build")))
            })
            // The groups' events for the main window only (`mainWindow.webContents.send` in Electron).
            .with_main_window_events(core::renderer_events(move |channel, value| {
                let _ = if channel == shell::REMOTE_DESKTOP_EVENT {
                    shell::emit_to_remote_desktop_windows(&main_window_events, &channel, value)
                } else {
                    shell::emit_to_main_window(&main_window_events, &channel, value)
                };
            })),
        core::renderer_events(move |channel, value| {
            // A new interface size zooms the app windows (`applyInterfaceSize`) and a new appearance sets the system
            // look (`setWindowAppearance`) before the renderers hear of it.
            if channel == codebot_core::app_prefs::INTERFACE_SIZE_EVENT {
                shell::apply_interface_size(&events, &value);
            }
            if channel == codebot_core::appearance::APPEARANCE_EVENT {
                shell::apply_appearance(&events, &value);
            }
            if channel == codebot_core::app_prefs::LOGO_COLOR_EVENT {
                features::app_icon::apply(&events, &value);
            }
            overlays::app_event(&events, &channel, &value);
            // An event for one window (`explorer:changed` to the watching window), without the field that names it.
            let mut value = value;
            let _ = if let Some(label) = windows::addressed(&channel, &mut value) {
                shell::emit_to_window(&events, &label, &channel, value)
            } else if velm::main_window_only(&channel) {
                shell::emit_to_main_window(&events, &channel, value)
            } else if shell::ALL_WINDOW_EVENTS.contains(&channel.as_str()) {
                shell::emit_to_all_windows(&events, &channel, value)
            } else {
                shell::emit_to_app_windows(&events, &channel, value)
            };
        }),
    );
    // Velm (off unless CODEBOT_VELM=1): the app's folders before the renderer can call `velm:*`.
    let resources = handle.path().resource_dir().ok();
    if let Err(error) = core.configure_velm(velm::configure(user_data_dir(handle), resources, cfg!(debug_assertions))) {
        tracing::warn!(%error, "velm: the app's folders were refused; the host keeps its defaults");
    }
    // The system look of the saved appearance (`setWindowAppearance` at the start of the Electron app) and the app icon
    // in the saved logo color.
    if let Some(preferences) = core.app_preferences() {
        let handle = handle.clone();
        tauri::async_runtime::spawn(async move {
            let preference = preferences.appearance.preference().await;
            shell::apply_appearance(&handle, &preference);
            if let Ok(color) = preferences.logo_color.get() {
                features::app_icon::apply(&handle, &color);
            }
        });
    }
    // The link opener and the shell's effects, before the renderer or a group can ask for them.
    let links = links::Links::new(handle);
    handle.manage(Arc::clone(&links));
    effects::install(&core, effects::Effects::new(handle, links));
    handle.manage(core);
    handle.manage(velm::ExitGate::default());
    handle.manage(native::Native::new(handle));
    handle.manage(Arc::new(routes::Routes::new(user_data_dir(handle), std::env::consts::OS)));
    // macOS gets the scheme from the bundle (tauri.conf.json plugins.deep-link); Windows and Linux register it
    // at run time. As Electron's `setAsDefaultProtocolClient`: Linux always (debug runs too, so `codebot://` links
    // reach `cargo run`), Windows only when packaged (a debug run must not take the installed app's links). Never in
    // the test mode.
    #[cfg(any(target_os = "linux", windows))]
    if (cfg!(target_os = "linux") || features::packaged()) && !shell::test_mode() {
        use tauri_plugin_deep_link::DeepLinkExt;
        // A Linux AppImage registers the scheme with its own launcher entry `codebot.desktop` (`features::linux_desktop`).
        #[cfg(target_os = "linux")]
        let registered = features::linux_desktop::start();
        #[cfg(windows)]
        let registered = false;
        if !registered && handle.deep_link().register_all().is_err() {
            tracing::warn!("Unable to register the codebot:// scheme. Invitation links will not open CodeBot.");
        }
    }
    // The app behaviour settings, the window place, the tray (never in the test mode) and the app menu; the links
    // were taken in `setup` (`features::setup`).
    features::start(handle, &user_data_dir(handle));
    // The agents' browser and the saved tabs (the browser program starts with the first tab).
    browser::start(handle, user_data_dir(handle));
    // The remote screen of the Team API peers (macOS: the screen and the input of this Mac).
    #[cfg(target_os = "macos")]
    remote_screen::start(handle);
    #[cfg(windows)]
    remote_screen_windows::start(handle);
    #[cfg(target_os = "linux")]
    remote_screen_linux::start(handle);
    // The updater for the Team API peers: an owner or admin updates or restarts this app from another computer.
    host_update::start(handle);
    // The hidden reload watch of the main window (WS; only when its policy is on).
    ws_groups::start(handle);
    shell::open_main_window(handle)?;
    // The account's profile refresh hears of the main window's focus (`windows`): now, when it has the focus.
    windows::main_window_opened(handle);
    // The overlay windows (on; CODEBOT_TAURI_OVERLAYS=0 turns them off).
    overlays::setup(handle, user_data_dir(handle));
    shell::start_test_script(handle);
    Ok(())
}

/// The log of the shell and its in-process core on stderr. Filter: `CODEBOT_SHELL_LOG` (`RUST_LOG` syntax), default
/// `info`. The same events also go to the main log file once `features::setup` starts it (`features::logs`).
fn init_logging() {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    let filter = tracing_subscriber::EnvFilter::try_from_env("CODEBOT_SHELL_LOG").unwrap_or_else(|_| "info,webrtc=error,webrtc_ice=error,webrtc_sctp=error,webrtc_mdns=error,webrtc_util=error,webrtc_data=error,dtls=error,turn=error".into());
    let stderr = tracing_subscriber::fmt::layer().with_writer(std::io::stderr).with_filter(filter);
    let _ = tracing_subscriber::registry().with(stderr).with(features::logs::layer()).try_init();
}

/// The local server child (`startLocalServerChild` of `src/main/local-server-child.ts`): one per data folder, the
/// in-process core with the child's settings, the lines with the desktop app on the control input. Its connections run
/// in a page that the desktop app lends (`codebot_team_webrtc::relay`). Gives the exit code.
fn run_local_server_child(child: codebot_local_server::Child, package: &tauri::PackageInfo) -> i32 {
    init_logging();
    // Another app or child has the folder: Electron's child ends with exit 0 too.
    let Some(_lock) = child.hold_folder() else { return 0 };
    let user_data = child.user_data().to_path_buf();
    features::logs::start(&user_data);
    // Electron's child runs `crashReporter.start` too.
    features::crash_note::install(&user_data);
    let resources = if features::packaged() {
        tauri::utils::platform::resource_dir(package, &tauri::Env::default()).ok()
    } else {
        Some(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.codebot-build")))
    };
    if codebot_team_webrtc::enabled() {
        codebot_team_webrtc::relay::install_server_bridge();
    }
    let core = Core::start(
        codebot_core::ServicesConfig::from_env()
            .with_user_data(user_data)
            .with_app_version(package.version.to_string())
            .with_packaged(features::packaged())
            .with_system_key_store(!shell::uses_test_keys())
            .with_resources(resources)
            .with_local_server_child(Some(child.local_server())),
        Arc::new(|_, _| {}),
    );
    features::core_watch::start_in_server(&core, child.user_data());
    let browser = browser::server::start(&core, child.user_data().to_path_buf(), &child.local_server());
    let code = child.serve(&core.runtime_handle(), core.app_services());
    // At the same time: the app waits only some seconds for the end of this process.
    let stopping = browser.map(|browser| std::thread::spawn(move || browser.stop()));
    core.shutdown();
    if let Some(stopping) = stopping {
        let _ = stopping.join();
    }
    code
}

fn main() {
    session_environment::remove();
    if let Some(refusal) = codebot_os::test_mode::refusal() {
        eprintln!("{refusal}");
        std::process::exit(2);
    }
    #[cfg(all(target_os = "macos", any(debug_assertions, feature = "test-mode")))]
    if shell::test_mode() {
        test_input::use_private_pasteboard();
    }
    // The packaged release turns its switches on (nothing in development, tests or e2e), before anything reads one.
    release_defaults::apply();
    features::health::raise_file_limit();
    let _ = codebot_os::heap::share_heaps_between_threads();
    // A voice host started from this executable (`<exe> --codebot-voice-host <kind>`, `codebot_voice::host`; Electron
    // starts its own executable as the host process) runs that host only: no data folder, log file or Tauri.
    if codebot_voice::host::run_if_requested() {
        return;
    }
    if features::restart_guard::run_watcher_if_requested() {
        return;
    }
    // The key source of the process, before anything can read a key (review W-11). Only the packaged app itself uses
    // the system key store (the Keychain item "OpenBot Code Safe Storage"); the test mode and a development build
    // (`shell::uses_test_keys`) use the test keys of `CODEBOT_SAFE_STORAGE_TEST_PASSWORD` and never open a key store.
    if shell::uses_test_keys() {
        let password = if shell::TEST_BUILD { std::env::var("CODEBOT_SAFE_STORAGE_TEST_PASSWORD").ok() } else { None };
        codebot_core::channels::use_test_keys(password);
    } else {
        codebot_core::channels::use_system_keys();
    }
    // The app's context (its version, its resources); made once, because it holds the web assets.
    let context = tauri::generate_context!();
    // The sign-in page file of the e2e runs (`CODEBOT_E2E_SIGN_IN_PAGE_FILE`, Electron's `signInPageOpener`): read
    // once and taken out of the environment, so child processes do not get it. While the process has one thread.
    codebot_core::channels::auth::take_sign_in_page_file();
    // A local server child (Electron's `localServerChild`: the desktop app started this executable with the
    // `CODEBOT_LOCAL_SERVER_*` variables; `codebot_local_server`, owner HEADLESS) runs the headless server only: no
    // windows, no Tauri. `take_child` sets variables, so it runs while the process has one thread.
    if let Some(child) = codebot_local_server::take_child() {
        std::process::exit(run_local_server_child(child, context.package_info()));
    }
    #[cfg(unix)]
    if features::background::requested() {
        features::background::show_full_program_path();
    }
    // macOS: an installed `OpenBot Code.app` (the name before 2026-12-15) becomes `CodeBot.app`, and the app starts
    // again from there. While the process has one thread, before the lock and the data folder.
    let bundle_note = bundle_name::move_to_new_name();
    // First, while the process has one thread: the data folder (it can go into the environment).
    let chosen = migration::choose_user_data();
    init_logging();
    let background = features::background::requested();
    if background && let Some(data) = early_user_data(&context.config().identifier) {
        match features::background::standby(&data) {
            features::background::Standby::Run(lock) => features::single_instance::adopt(&data, lock),
            features::background::Standby::End(code) => std::process::exit(code),
        }
    }
    if let Some(note) = bundle_note {
        tracing::info!("{note}");
    }
    let _ = STARTED.set(Instant::now());
    // The service that starts the app without a screen gives it a virtual desktop, before GTK looks for one.
    #[cfg(target_os = "linux")]
    if let Err(code) = remote_screen_linux::enter_virtual_desktop(early_user_data(&context.config().identifier)) {
        std::process::exit(code);
    }
    // Linux only, before GTK starts: XWayland for the windows above other apps (overlays).
    overlays::before_start(early_user_data(&context.config().identifier));
    // Linux, before GTK starts: the windows' WM class `codebot`, as Electron's (`features::linux_desktop`).
    #[cfg(target_os = "linux")]
    features::linux_desktop::set_program_name();
    let mut builder = tauri::Builder::default();
    // Test mode (`CODEBOT_SHELL_TEST`, see `shell::test_mode`): the start does not take the focus from the app the user
    // works in (tao `launched()` calls `activateIgnoringOtherApps` with this value).
    #[cfg(target_os = "macos")]
    if shell::test_mode() || background {
        builder = builder.activate_ignoring_other_apps(false);
    }
    // Single instance must be the first plugin. One app per data folder (Electron's `requestSingleInstanceLock`): a
    // second launch (or a codebot:// click on Windows/Linux, which starts a new process) hands its arguments to the
    // running one: its link, then the main window (Electron `second-instance`, `features::single_instance`).
    builder = builder.plugin(features::single_instance::plugin());
    builder = builder.plugin(tauri_plugin_deep_link::init());
    builder = builder.plugin(tauri_plugin_dialog::init());
    builder = builder.plugin(tauri_plugin_opener::Builder::new().open_js_links_on_click(false).build());
    // The app's `codebot-*://` schemes for files, pictures and logos (SHELL-FEAT; on with CODEBOT_TAURI_PROTOCOLS=1).
    builder = features::protocols::register(builder);
    // The `codebot-live` scheme of the live pages (off unless CODEBOT_TAURI_LIVE_PAGES=1).
    builder = live_pages::register(builder);
    // A dock window whose web content process ended reopens (Electron `render-process-gone`).
    #[cfg(target_os = "macos")]
    {
        builder = builder.on_web_content_process_terminate(|webview| {
            features::renderer_gone(webview);
            overlays::renderer_gone(webview);
            browser::renderer_gone(webview);
            // Its watches and live voice sessions end (`render-process-gone`).
            windows::renderer_gone(webview);
        });
    }
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut app = builder
        // The last drops of each window; the core's state of a window that closes, and the main window's focus
        // (`windows`).
        .on_window_event(|window, event| {
            drops::on_window_event(window, event);
            terminal::on_window_event(window, event);
            windows::on_window_event(window, event);
            features::remote_fullscreen::on_window_event(window, event);
        })
        .on_webview_event(drops::on_webview_event)
        // The link receiver of the main page (`features`) and the web permissions of the pages (Electron's session
        // permission handler).
        .on_page_load(|webview, payload| {
            features::on_page_load(webview, payload);
            // A new document of the main page closes the detached browser window.
            browser::on_page_load(webview, payload);
            // A new document of any window ends the watches and live voice sessions of the old one.
            windows::on_page_load(webview, payload);
            if payload.event() == tauri::webview::PageLoadEvent::Started {
                features::remote_fullscreen::reset(webview.app_handle(), webview.label());
            }
        })
        .on_permission_request(features::permissions::on_permission_request)
        .setup(move |app| {
            let handle = app.handle().clone();
            // The link slot and the quit flags: links that come while the first-run migration runs wait there.
            features::setup(&handle);
            team_webrtc::install(&handle);
            live_pages::start(&handle);
            app.manage(drops::LastDrops::default());
            app.manage(shell::EventChannels::default());
            if let Some((dir, source)) = &chosen {
                tracing::info!(?dir, ?source, "app data folder");
            }
            // The first-run migration from the Electron app (off unless CODEBOT_TAURI_MIGRATE=1) runs before the core
            // opens the data folder; `start` runs after it.
            // A start loop shows the recovery window first; its Try again goes on with the start (`features::
            // start_recovery`).
            features::start_recovery::gate(&handle, |handle| migration::before_start(handle, user_data_dir(handle), tracked_start))?;
            Ok(())
        })
        .invoke_handler(live_pages::guard(team_webrtc::guard(tauri::generate_handler![
            ipc_invoke,
            team_webrtc::team_webrtc_port,
            team_webrtc::team_webrtc_post,
            team_webrtc::team_webrtc_read,
            velm_save_file,
            page_save::page_save_file,
            page_rule::page_rule_blocked,
            attachment_import_data,
            spike_report,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_render::shell_test_snapshot,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_render::shell_test_collect,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_render::shell_test_window_behavior,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_input::shell_test_input,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_input::shell_test_processes,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_input::shell_test_menu,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_input::shell_test_window,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_input::shell_test_clipboard,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_compat::shell_test_drag,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_compat::shell_test_appearance,
            #[cfg(any(debug_assertions, feature = "test-mode"))]
            test_compat::shell_test_eval,
            drops::shell_drop_entries,
            drops::shell_drop_read,
            drops::shell_drop_mint,
            color_pick::shell_pick_color,
            contacts::shell_contacts_status,
            contacts::shell_contacts_ask,
            contacts::shell_contacts_find,
            contacts::shell_share_link,
            migration::migration_renderer_backdrop,
            migration::migration_renderer_seeded,
            browser::browser_frames,
            shell::app_events,
            shell::app_events_read,
            title_bar::shell_title_double_click,
            title_bar::shell_window_frame,
            title_bar::shell_window_control,
            title_bar::shell_window_menu,
            title_bar::shell_window_maximize_place,
            features::remote_fullscreen::shell_remote_fullscreen_session,
            features::remote_fullscreen::shell_remote_fullscreen_set,
            features::remote_fullscreen::shell_remote_fullscreen_bar,
            features::remote_window::shell_remote_window_open,
            features::remote_window::shell_remote_window_start,
            features::remote_window::shell_remote_window_focus,
            features::remote_window::shell_remote_window_ready,
            features::remote_window::shell_remote_window_fit,
            features::remote_window::shell_remote_window_return,
            features::remote_window::shell_remote_window_close
        ])))
        .build(context)
        .expect("error while building the Tauri shell");
    // Test mode: no Dock icon from the first moment. Set before `run`, so the event loop has it when macOS finishes
    // launching the app; `setup` runs later (at `RunEvent::Ready`), after the default Regular policy is applied.
    #[cfg(target_os = "macos")]
    if shell::test_mode() || background {
        app.set_activation_policy(tauri::ActivationPolicy::Accessory);
        app.set_dock_visibility(false);
    }
    // The system's quit on macOS (the Dock's Quit, log out, restart, shut down) and the stop signals (SIGTERM, SIGINT,
    // SIGHUP) run the same quit steps.
    #[cfg(target_os = "macos")]
    quit::install_system_quit(app.handle());
    quit::quit_on_signals(app.handle());
    app.run(|handle, event| match event {
        // The quit steps (`quit::requested`): macOS keeps running without windows; any other exit is the quit (window
        // place saved, windows hidden). While velmd runs, the first exit waits for its ordered stop (the Velm page
        // pushes its edits first, then velmd stops); then the app exits for real.
        tauri::RunEvent::ExitRequested { code, api, .. } => {
            if quit::requested(handle, code, move |handle| handle.exit(code.unwrap_or(0))) != quit::Answer::Now {
                api.prevent_exit();
            }
        }
        tauri::RunEvent::Exit => {
            use features::lifecycle::{quit_step, run_quit_step};
            // Each step records its name: the 30 s quit deadline writes the step that did not end to the log.
            // Close the overlay windows first, so none reopens while the app quits (native windows: main thread).
            quit_step("overlays");
            overlays::shutdown(handle);
            // The live view stops, the tabs are saved and the agents' browser ends. The browser, the team WebRTC
            // bridge and the core stop on their own threads, and the main thread waits for each at most
            // `QUIT_STEP_LIMIT`: a stop that hangs does not hold the quit (each has its own shorter async limit, but
            // that limit needs a free tokio worker for its timer, and a blocked one does not end).
            let browser_app = handle.clone();
            run_quit_step("browser", QUIT_STEP_LIMIT, move || browser::shutdown(&browser_app));
            // The team WebRTC bridge stops (its hidden page closes).
            let webrtc_app = handle.clone();
            run_quit_step("team-webrtc", QUIT_STEP_LIMIT, move || team_webrtc::shutdown(&webrtc_app));
            // The core stops on its own runtime (4 s for its cleanup, then its own watchdog ends the process at 8 s).
            if let Some(core) = handle.try_state::<Arc<Core>>() {
                let core = Arc::clone(core.inner());
                run_quit_step("core", QUIT_STEP_LIMIT, move || core.shutdown());
            }
            // The window place, and the relaunch that a second launch during the quit asked for.
            quit_step("exit");
            features::lifecycle::on_exit(handle);
        }
        // The Dock icon (Electron `activate`): the main window comes back.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => features::lifecycle::on_reopen(handle),
        _ => {}
    });
}

/// The hard limit of a quit step on its own thread (`features::lifecycle::run_quit_step`): its async work has 4 to 5 s.
const QUIT_STEP_LIMIT: std::time::Duration = std::time::Duration::from_secs(6);

#[cfg(test)]
mod tests {
    use super::*;

    /// W-17 item 6: the page names the report file, so only a plain name is written, inside `SPIKE_REPORT_DIR`.
    #[test]
    fn a_spike_report_is_written_only_under_a_plain_name() {
        let dir = std::path::Path::new("/reports");
        assert_eq!(spike_report_file(dir, "first-paint"), Ok(dir.join("first-paint.json")));
        assert_eq!(spike_report_file(dir, "e2e-hello"), Ok(dir.join("e2e-hello.json")));
        for kind in ["", "../escape", "a/b", "a\\b", "/etc/passwd", "C:\\x", "..\\up", "name with space", "x".repeat(200).as_str()] {
            assert!(spike_report_file(dir, kind).is_err(), "{kind:?} must be refused");
        }
    }

    /// The commands of the tests stand in the list of the commands only for a test build.
    #[test]
    fn a_release_has_no_command_of_the_tests() {
        let list = include_str!("main.rs").split("generate_handler![").nth(1).expect("the commands");
        let lines: Vec<&str> = list.split("])").next().expect("the end").lines().map(str::trim).collect();
        let commands: Vec<usize> = (0..lines.len()).filter(|line| lines[*line].contains("::shell_test_")).collect();
        let sources = [include_str!("test_compat.rs"), include_str!("test_input.rs"), include_str!("test_render.rs")];
        let made: usize = sources.iter().map(|source| source.matches("fn shell_test_").count()).sum();
        assert_eq!(commands.len(), made);
        for line in commands {
            assert_eq!(lines[line - 1], "#[cfg(any(debug_assertions, feature = \"test-mode\"))]", "{}", lines[line]);
        }
    }

    /// `scripts/release/check-no-test-mode.sh` looks for the switches of the tests in the program of a release: it knows
    /// every one of the source.
    #[test]
    fn the_check_of_a_release_knows_every_switch_of_the_tests() {
        fn read(folder: &std::path::Path, text: &mut String) {
            for entry in std::fs::read_dir(folder).expect("a folder").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    read(&path, text);
                } else if path.extension().is_some_and(|end| end == "rs") {
                    text.push_str(&std::fs::read_to_string(&path).expect("a source"));
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let script = std::fs::read_to_string(root.join("scripts/release/check-no-test-mode.sh")).expect("the check");
        let known = script.lines().find_map(|line| line.strip_prefix("names='")?.strip_suffix('\'')).expect("the names");
        let mut source = String::new();
        for entry in std::fs::read_dir(root.join("crates")).expect("the crates").flatten() {
            let folder = entry.path().join("src");
            if folder.is_dir() {
                read(&folder, &mut source);
            }
        }
        let elsewhere = [
            shell::TEST_MODE_ENV,
            "SPIKE_MODE",
            "CODEBOT_DB_TEST_OUT",
            "CODEBOT_LOCK_SCREEN_TEST_KEY",
            "CODEBOT_OS_KEYRING_TESTS",
            "CODEBOT_TEST_NOT_TEXT",
            "CODEBOT_TEST_TEXT",
            "CODEBOT_VELM_TEST_REQUIRE",
            "CODEBOT_VELM_TEST_VELMD",
            "CODEBOT_WORKSPACE_TEST_CHILD",
        ];
        let named = |text: &str| text.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
        let switches: std::collections::BTreeSet<&str> = source
            .split('"')
            .filter(|text| text.starts_with("SPIKE_") || (text.starts_with("CODEBOT_") && text.contains("TEST")))
            .filter(|text| named(text) && !text.ends_with('_') && !elsewhere.contains(text))
            .collect();
        assert!(switches.len() > 15, "{switches:?}");
        for switch in switches {
            assert!(known.split('|').any(|name| switch.starts_with(name)), "add {switch} to the check");
        }
    }
}
