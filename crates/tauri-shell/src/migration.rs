//! The app data folder and the first-run migration from the Electron app (decision D6,
//! `69bec9a41:docs/rust-migration/status/migration.md`; crate `codebot-migrate`).
//!
//! The data folder is chosen once, first in `main` ([`choose_user_data`]):
//! 1. `CODEBOT_USER_DATA` (a copy or a test profile);
//! 2. `--user-data-dir=<dir>` or `--user-data-dir <dir>`, as in Electron (the last one counts; a relative path starts
//!    in the current folder);
//! 3. with `CODEBOT_TAURI_MIGRATE=1`: the folder of the Electron app (`<appData>/CodeBot`, D6 "same data folder, in
//!    place");
//! 4. else the shell's own app data folder (`user_data_dir` in `main.rs`).
//!
//! A folder from 2 or 3 goes into `CODEBOT_USER_DATA`, so the shell, the in-process core and every service read the
//! same folder.
//!
//! `CODEBOT_TAURI_MIGRATE=1` (off by default: D6 is not confirmed, and the Electron folder holds the user's real data)
//! also turns on:
//! - the migration ([`before_start`]): `codebot_migrate::run` in place on the data folder, on its own thread, before the
//!   core opens anything. When it takes more than 1 s, a small "Updating your data" window shows. `Blocked` (the
//!   Electron app runs on the folder, or the rollback snapshot is not settled and the run cannot go on: a full disk, a
//!   read-only folder, an internal error): a message with the reason, then the app quits and does not open the folder.
//!   When the Electron lock names another computer (a synced or network home folder), the message offers "Open
//!   anyway", as Chromium asks in this case; the migration then runs again without the lock check. `Interrupted` (after
//!   the snapshot): a warning, and the app starts (the next start resumes the migration). In the test mode
//!   (`CODEBOT_SHELL_TEST`) the migration does not open the system key store (no prompt): it counts the sealed values
//!   and does not open them, and no message shows.
//! - the app lock (`codebot_migrate::engine::hold_app_lock`): taken after the migration, before the core opens the
//!   folder, and held until the process ends, so that `codebot-migrate restore-snapshot` never runs under the app. A
//!   second app on the same folder is refused.
//! - the renderer seed ([`renderer_seed`]): the main window gets the script that puts the Electron renderer's
//!   localStorage and backdrops into the new webview once, and answers its two commands
//!   ([`migration_renderer_backdrop`], [`migration_renderer_seeded`]).
//!
//! D6 is decided (the user, 2026-12-10): the identifier `app.codebot.desktop` and the same data folder, in place. The
//! release build has the identifier (`tauri.release.conf.json`); development runs keep `dev.codebot.tauri-spike`, so they
//! never open the user's real folder or Keychain items unless `CODEBOT_TAURI_MIGRATE=1` says so. The switch stays off by
//! default until the Tauri app ships (the rule of this work: new behaviour behind a switch, off by default). The window
//! state (`features/window_state.rs`) and the login item (`features/login_item.rs`, SHELL-FEAT) read the Electron files
//! and names; see `migration.md`, "Decision D6", for what is still open.
//!
//! The Tauri app makes no Chromium `SingletonLock` in the data folder or in `local-servers/<id>/` (the migration takes
//! a live one as "the Electron app runs"): the web views keep their data outside the data folder (WKWebView, WebView2
//! and WebKitGTK defaults; the shell sets no web view data folder), and the shell starts no local server process. A
//! future local server host must not run a Chromium process with one of these folders as its profile. A browser
//! profile below the data folder (`codebot-rust-browser/`) is fine.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use codebot_migrate::electron_lock::{self, ElectronLock};
use codebot_migrate::inventory::MIGRATION_DIR;
use codebot_migrate::paths::{Env, Os};
use codebot_migrate::renderer::{self, SeedReport};
use codebot_migrate::{KeySource, Options, Outcome};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::shell;

/// The switch of the migration and of the Electron data folder (off by default).
pub const MIGRATE_ENV: &str = "CODEBOT_TAURI_MIGRATE";
/// The app data folder of the shell, the core and the services.
pub const USER_DATA_ENV: &str = "CODEBOT_USER_DATA";
/// The Electron switch for the data folder.
pub const USER_DATA_SWITCH: &str = "--user-data-dir";
/// The label of the "Updating your data" window.
pub const PROGRESS_LABEL: &str = "migration";
/// How long the start waits for the migration before the progress window shows.
const PROGRESS_AFTER: Duration = Duration::from_secs(1);
/// The app's own origins in the webview (macOS and Linux; Windows with http or https). On any other page the seed
/// script does nothing.
pub const RENDERER_ORIGINS: &[&str] = &["tauri://localhost", "http://tauri.localhost", "https://tauri.localhost"];

/// True with `CODEBOT_TAURI_MIGRATE=1` (or `true`, `on`, `yes`).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| shell::test_mode_from(std::env::var(MIGRATE_ENV).ok().as_deref()))
}

/// Where the data folder comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Environment,
    Argument,
    ElectronFolder,
}

/// The value of the last `--user-data-dir` (Chromium keeps the last one), trimmed. None when there is none or when the
/// last one is empty.
pub fn user_data_argument(args: impl IntoIterator<Item = String>) -> Option<String> {
    let mut value = None;
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        if arg == USER_DATA_SWITCH {
            value = Some(args.next_if(|next| !next.starts_with('-')).unwrap_or_default());
        } else if let Some(dir) = arg.strip_prefix(USER_DATA_SWITCH).and_then(|rest| rest.strip_prefix('=')) {
            value = Some(dir.to_owned());
        }
    }
    value.map(|dir| dir.trim().to_owned()).filter(|dir| !dir.is_empty())
}

/// The data folder of this run, or None for the shell's own app data folder. `electron` gives the folder of the
/// Electron app; only the switch (`migrate`) asks for it.
pub fn choose(
    env: Option<OsString>,
    argument: Option<String>,
    migrate: bool,
    electron: impl FnOnce() -> Option<PathBuf>,
) -> Option<(PathBuf, Source)> {
    if let Some(dir) = env.filter(|dir| !dir.is_empty()) {
        return Some((PathBuf::from(dir), Source::Environment));
    }
    if let Some(dir) = argument {
        let dir = PathBuf::from(dir);
        return Some((std::path::absolute(&dir).unwrap_or(dir), Source::Argument));
    }
    if migrate {
        return electron().map(|dir| (dir, Source::ElectronFolder));
    }
    None
}

/// Chooses the data folder (see the module doc). A folder from the argument or the Electron folder goes into
/// `CODEBOT_USER_DATA`. `main` calls this first, before any other thread starts.
#[allow(unsafe_code)]
pub fn choose_user_data() -> Option<(PathBuf, Source)> {
    let argument = user_data_argument(std::env::args_os().skip(1).filter_map(|arg| arg.into_string().ok()));
    let chosen = choose(std::env::var_os(USER_DATA_ENV), argument, enabled(), || {
        codebot_migrate::paths::electron_user_data(Os::current(), &Env::from_process(), None)
    });
    if let Some((dir, source)) = &chosen
        && *source != Source::Environment
    {
        // SAFETY: `main` calls this first, while the process has one thread: no other thread reads the environment.
        unsafe { std::env::set_var(USER_DATA_ENV, dir) };
    }
    chosen
}

/// The options of the start's migration: in place, with a snapshot. The test mode and a development build
/// (`shell::uses_test_keys`) never open the system key store.
fn options(data: PathBuf, test_keys: bool) -> Options {
    let mut options = Options::in_place(data);
    if test_keys {
        options.keys = KeySource::Skip;
    }
    options
}

/// What the start does after the migration.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Start,
    /// Do not open the data folder: show the message, then quit.
    Quit(String),
    /// The Electron lock names another computer: show the message with "Open anyway" and "Quit".
    AskOtherComputer(String),
}

/// The labels of the buttons when the Electron lock names another computer.
const OPEN_ANYWAY: &str = "Open Anyway";
const QUIT: &str = "Quit";

/// The start function that runs after the migration (`main.rs` `start`).
type Start = fn(&AppHandle) -> tauri::Result<()>;

/// Holds the app lock of the data folder (`codebot_migrate::engine::hold_app_lock`) while the app runs.
pub struct AppLock {
    _file: std::fs::File,
}

/// Logs the outcome of the migration and says what the start does next. `lock` reads the Electron lock; it is asked
/// only when the migration is blocked.
pub fn next_step(outcome: &Outcome, lock: impl FnOnce() -> ElectronLock) -> Next {
    match outcome {
        Outcome::Migrated(report) if report.ok() => tracing::info!("migration: {}", report.text()),
        Outcome::Migrated(report) => tracing::warn!("migration: {}", report.text()),
        Outcome::AlreadyDone { id } => tracing::info!(%id, "migration: done before; the Electron data has not changed"),
        Outcome::NothingToMigrate => tracing::info!("migration: no Electron data"),
        Outcome::Interrupted(why) => {
            tracing::warn!(%why, "migration: not finished; the app starts (nothing was changed), the next start resumes");
        }
        Outcome::Blocked(why) => {
            return match lock() {
                ElectronLock::OtherHost(_) => Next::AskOtherComputer(other_computer_message(why)),
                ElectronLock::Free | ElectronLock::Held(_) => Next::Quit(blocked_message(why)),
            };
        }
    }
    Next::Start
}

/// The message when the app cannot open the data folder now. The reason says what to do.
pub fn blocked_message(why: &str) -> String {
    format!("CodeBot cannot open your data now: {}.", why.trim_end_matches('.'))
}

/// The message when the Electron lock names another computer.
fn other_computer_message(why: &str) -> String {
    format!("{}\n\nChoose {OPEN_ANYWAY} only when no other computer uses this data folder now.", blocked_message(why))
}

/// What the start does after the migration of `data`. For `Next::Start` the app lock is taken first; when another app
/// holds it, the start quits. `lock_ignored`: the user chose "Open anyway" (the lock is not asked again).
fn decide(outcome: &Outcome, data: &Path, lock_ignored: bool) -> (Next, Option<AppLock>) {
    let lock = || if lock_ignored { ElectronLock::Free } else { electron_lock::check(data) };
    match next_step(outcome, lock) {
        // The single-instance check of the start took this same lock (`features::single_instance`).
        Next::Start if crate::features::single_instance::holds(data) => (Next::Start, None),
        Next::Start => match codebot_migrate::engine::hold_app_lock(data) {
            Ok(file) => (Next::Start, Some(AppLock { _file: file })),
            Err(why) => {
                tracing::error!(%why, "migration: the app lock of the data folder is not free");
                (Next::Quit(blocked_message(&why)), None)
            }
        },
        other => (other, None),
    }
}

/// Runs the migration (only with the switch on), then `start`. When the migration ends within 1 s, `start` runs at
/// once. Else a small "Updating your data" window shows, and `start` runs on the main thread when the migration has
/// finished.
pub fn before_start(app: &AppHandle, data: PathBuf, start: Start) -> tauri::Result<()> {
    if !enabled() {
        return start(app);
    }
    migrate_then_start(app, data, false, start)
}

/// Runs the migration on its own thread, then [`finish`]: at once when it ends within 1 s, else on the main thread
/// after it ended, with the progress window shown meanwhile. `lock_ignored`: the run does not check the Electron lock.
fn migrate_then_start(app: &AppHandle, data: PathBuf, lock_ignored: bool, start: Start) -> tauri::Result<()> {
    let mut options = options(data.clone(), shell::uses_test_keys());
    options.ignore_electron_lock = lock_ignored;
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new().name("codebot-migrate".into()).spawn(move || {
        let _ = sender.send(codebot_migrate::run(&options));
    })?;
    let outcome = match receiver.recv_timeout(PROGRESS_AFTER) {
        Ok(outcome) => outcome,
        Err(RecvTimeoutError::Disconnected) => stopped(),
        Err(RecvTimeoutError::Timeout) => {
            if let Err(error) = open_progress_window(app) {
                tracing::warn!(%error, "migration: the progress window did not open");
            }
            let handle = app.clone();
            std::thread::Builder::new().name("codebot-migrate-wait".into()).spawn(move || {
                let outcome = receiver.recv().unwrap_or_else(|_| stopped());
                let main = handle.clone();
                let posted = handle.run_on_main_thread(move || {
                    if let Err(error) = finish(&main, &data, lock_ignored, &outcome, start) {
                        tracing::error!(%error, "the app did not start");
                        main.exit(1);
                    }
                });
                if let Err(error) = posted {
                    tracing::error!(%error, "migration: the start could not go to the main thread");
                }
            })?;
            return Ok(());
        }
    };
    finish(app, &data, lock_ignored, &outcome, start)
}

/// The migration thread ended without an outcome. `codebot_migrate::run` catches its panics, so this does not happen;
/// if it does, the snapshot may not be settled, and the safe answer keeps the folder closed.
fn stopped() -> Outcome {
    Outcome::Blocked("the migration stopped with an internal error".to_owned())
}

fn finish(app: &AppHandle, data: &Path, lock_ignored: bool, outcome: &Outcome, start: Start) -> tauri::Result<()> {
    let (next, lock) = decide(outcome, data, lock_ignored);
    if let Some(lock) = lock {
        app.manage(lock);
    }
    match next {
        Next::Start => {
            let started = start(app);
            close_progress_window(app);
            started
        }
        Next::Quit(message) => {
            quit_with(app, message);
            Ok(())
        }
        Next::AskOtherComputer(message) => {
            ask_other_computer(app, data.to_path_buf(), message, start);
            Ok(())
        }
    }
}

/// The Electron lock names another computer: "Open anyway" runs the migration again without the lock check, "Quit"
/// quits. The test mode shows nothing and quits, as for `Quit`.
fn ask_other_computer(app: &AppHandle, data: PathBuf, message: String, start: Start) {
    tracing::warn!(%message, "migration: the Electron lock names another computer");
    if shell::test_mode() {
        app.exit(1);
        return;
    }
    // The progress window stays (hidden) until the answer, as in `quit_with`.
    if let Some(window) = app.get_webview_window(PROGRESS_LABEL) {
        let _ = window.hide();
    }
    let handle = app.clone();
    app.dialog()
        .message(message)
        .title("CodeBot")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(OPEN_ANYWAY.to_owned(), QUIT.to_owned()))
        .show(move |open_anyway| {
            if !open_anyway {
                handle.exit(1);
                return;
            }
            tracing::warn!(
                "migration: the user opens the data folder although the Electron lock names another computer"
            );
            let main = handle.clone();
            let posted = handle.run_on_main_thread(move || {
                if let Err(error) = migrate_then_start(&main, data, true, start) {
                    tracing::error!(%error, "the app did not start");
                    main.exit(1);
                }
            });
            if let Err(error) = posted {
                tracing::error!(%error, "migration: the start could not go to the main thread");
                handle.exit(1);
            }
        });
}

/// Shows the message (not in the test mode), then quits. The data folder stays closed.
fn quit_with(app: &AppHandle, message: String) {
    tracing::error!(%message, "migration: the app does not open the data folder");
    if shell::test_mode() {
        app.exit(1);
        return;
    }
    // The progress window stays (hidden) until the answer: with no window left, the app would quit before the message.
    if let Some(window) = app.get_webview_window(PROGRESS_LABEL) {
        let _ = window.hide();
    }
    let handle = app.clone();
    app.dialog()
        .message(message)
        .title("CodeBot")
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::Ok)
        .show(move |_| handle.exit(1));
}

static DATA_OPENS: AtomicBool = AtomicBool::new(false);

fn close_progress_window(app: &AppHandle) {
    if DATA_OPENS.load(Ordering::SeqCst) {
        return;
    }
    let Some(window) = app.get_webview_window(PROGRESS_LABEL) else { return };
    let _ = if crate::features::start_recovery::waiting() { window.hide() } else { window.destroy() };
}

pub fn open_data_then<T: Send + 'static>(
    app: &AppHandle,
    open: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&AppHandle, T) -> tauri::Result<()> + Send + 'static,
) -> tauri::Result<()> {
    let (sender, receiver) = mpsc::channel();
    let work = std::thread::Builder::new().name("codebot-open-data".into()).spawn(move || {
        let _ = sender.send(open());
    })?;
    match receiver.recv_timeout(PROGRESS_AFTER) {
        Ok(opened) => {
            let done = then(app, opened);
            close_progress_window(app);
            return done;
        }
        Err(RecvTimeoutError::Disconnected) => stop_with(work),
        Err(RecvTimeoutError::Timeout) => {}
    }
    DATA_OPENS.store(true, Ordering::SeqCst);
    if let Err(error) = open_progress_window(app) {
        tracing::warn!(%error, "the window for the update of the data did not open");
    }
    let handle = app.clone();
    std::thread::Builder::new().name("codebot-open-data-wait".into()).spawn(move || {
        let opened = receiver.recv();
        let main = handle.clone();
        let posted = handle.run_on_main_thread(move || {
            DATA_OPENS.store(false, Ordering::SeqCst);
            let Ok(opened) = opened else { stop_with(work) };
            if let Err(error) = then(&main, opened) {
                tracing::error!(%error, "the app did not start");
                main.exit(1);
                return;
            }
            close_progress_window(&main);
        });
        if let Err(error) = posted {
            tracing::error!(%error, "the start could not go to the main thread");
        }
    })?;
    Ok(())
}

fn stop_with(work: std::thread::JoinHandle<()>) -> ! {
    match work.join() {
        Err(panic) => std::panic::resume_unwind(panic),
        Ok(()) => unreachable!("the data opened without a result"),
    }
}

/// The page of the progress window. It has no script and needs no app API.
const PROGRESS_PAGE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="color-scheme" content="light dark">
<title>CodeBot</title>
<style>
html, body { height: 100%; margin: 0; }
body { display: flex; align-items: center; justify-content: center; gap: 14px; padding: 0 24px; cursor: default;
  font: 13px -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif; background: #f5f5f7; color: #1d1d1f;
  -webkit-user-select: none; user-select: none; }
.spinner { flex: none; width: 18px; height: 18px; border-radius: 50%; border: 2px solid rgba(0, 0, 0, 0.15);
  border-top-color: currentColor; animation: turn 0.9s linear infinite; }
p { margin: 0; line-height: 1.4; }
.note { opacity: 0.7; }
@keyframes turn { to { transform: rotate(360deg); } }
@media (prefers-color-scheme: dark) {
  body { background: #1c1c1e; color: #f2f2f7; }
  .spinner { border-color: rgba(255, 255, 255, 0.2); border-top-color: currentColor; }
}
@media (prefers-reduced-motion: reduce) { .spinner { animation-duration: 3s; } }
</style>
</head>
<body>
<div class="spinner" role="progressbar" aria-label="Updating your data"></div>
<div><p><strong>Updating your data</strong></p><p class="note">CodeBot opens when this is done.</p></div>
</body>
</html>
"#;

/// The progress page as a `data:` URL (it does not need the app's web files).
fn progress_url() -> Result<url::Url, url::ParseError> {
    format!("data:text/html;charset=utf-8,{}", utf8_percent_encode(PROGRESS_PAGE, NON_ALPHANUMERIC)).parse()
}

fn open_progress_window(app: &AppHandle) -> Result<(), String> {
    let shown = !shell::test_mode();
    // A second run ("Open anyway") finds the window of the first run, hidden.
    if let Some(window) = app.get_webview_window(PROGRESS_LABEL) {
        if shown {
            let _ = window.show();
        }
        return Ok(());
    }
    let url = progress_url().map_err(|error| error.to_string())?;
    let blank = url::Url::parse(shell::BLANK_PAGE).map_err(|error| error.to_string())?;
    let builder = WebviewWindowBuilder::new(app, PROGRESS_LABEL, WebviewUrl::External(blank)).on_page_load(move |window, payload| {
        if shown && payload.event() == PageLoadEvent::Finished && payload.url().scheme() == "data" {
            let _ = window.show();
            let _ = window.set_focus();
        }
    });
    // Test mode: the web data store of the data folder (`web_data`), like every other window.
    crate::web_data::apply(app, builder)
        .title("CodeBot")
        .inner_size(360.0, 120.0)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .closable(false)
        .center()
        .visible(false)
        .focused(shown)
        .build()
        .and_then(|window| window.navigate(url))
        .map_err(|error| error.to_string())
}

/// Shows the progress window again (a second launch while the migration runs).
pub fn present_progress(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(PROGRESS_LABEL)
        && !shell::test_mode()
    {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// The renderer seed script for the main window, or None: the switch is off, no migration has finished, or nothing is
/// left to seed.
pub fn renderer_seed(data: &Path) -> Option<String> {
    seed_script_in(enabled(), data)
}

fn seed_script_in(enabled: bool, data: &Path) -> Option<String> {
    if !enabled {
        return None;
    }
    let id = codebot_migrate::engine::finished_run(data)?;
    renderer::seed_script(&data.join(MIGRATION_DIR), &id, RENDERER_ORIGINS)
}

/// The migration folder for a seed command: only with the switch on, and only for the main window (the only window
/// with the seed script).
fn seed_folder(enabled: bool, label: &str, data: &Path) -> Result<PathBuf, String> {
    if !enabled {
        return Err("The migration from the Electron app is off.".to_owned());
    }
    if label != shell::MAIN_LABEL {
        return Err("Only the main window takes the renderer data of the Electron app.".to_owned());
    }
    Ok(data.join(MIGRATION_DIR))
}

/// `migration_renderer_backdrop {id}` (`renderer::BACKDROP_COMMAND`): the bytes of one backdrop of the Electron app,
/// checked against the migration's manifest.
#[tauri::command]
pub async fn migration_renderer_backdrop(
    app: AppHandle,
    webview: tauri::Webview,
    id: String,
) -> Result<tauri::ipc::Response, String> {
    let dir = seed_folder(enabled(), webview.label(), &crate::user_data_dir(&app))?;
    let bytes = tauri::async_runtime::spawn_blocking(move || renderer::backdrop_bytes(&dir, &id))
        .await
        .map_err(|error| error.to_string())??;
    Ok(tauri::ipc::Response::new(bytes))
}

/// `migration_renderer_seeded {report}` (`renderer::SEEDED_COMMAND`): records what the seed script did, so the next
/// window does not seed again.
#[tauri::command]
pub async fn migration_renderer_seeded(
    app: AppHandle,
    webview: tauri::Webview,
    report: SeedReport,
) -> Result<(), String> {
    let dir = seed_folder(enabled(), webview.label(), &crate::user_data_dir(&app))?;
    tracing::info!(?report, "migration: the renderer data is in the webview");
    tauri::async_runtime::spawn_blocking(move || renderer::confirm_seed(&dir, &report))
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_owned()).collect()
    }

    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    #[test]
    fn the_release_has_the_identifier_of_the_electron_app_and_development_runs_do_not() {
        let config = |name: &str| -> serde_json::Value {
            let path = format!("{}/{name}", env!("CARGO_MANIFEST_DIR"));
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
        };
        // D6: the same identifier as the Electron app (`appId`, the macOS bundle id, the Windows AppUserModelId).
        let release = config("tauri.release.conf.json");
        assert_eq!(release["identifier"], "app.codebot.desktop");
        assert_eq!(release["identifier"], crate::features::login_item::WINDOWS_APP_USER_MODEL_ID);
        let electron =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../electron-builder.yml")).unwrap();
        assert!(electron.lines().any(|line| line.trim() == "appId: app.codebot.desktop"), "the Electron appId changed");
        // Development runs keep their own identifier, so they never use the user's real folder or Keychain items.
        assert_ne!(config("tauri.conf.json")["identifier"], release["identifier"]);
    }

    #[test]
    fn the_release_bundles_the_voice_runtime_where_electron_has_it() {
        let read = |path: &str| std::fs::read_to_string(format!("{}/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let json = |path: &str| -> serde_json::Value { serde_json::from_str(&read(path)).unwrap() };
        // The staged folder (`tools/stage-voice-runtime.ts`) becomes `<resources>/voice`; the voice host reads
        // `<resources>/voice/runtime`, as Electron's `join(process.resourcesPath, "voice")`.
        // The live editor (`vendor/live-editor`) and its licenses go where electron-builder puts them. The macOS icon
        // catalog (`icons/Assets.car`) goes to the top of the resources.
        let resources = &json("tauri.release.conf.json")["bundle"]["resources"];
        assert_eq!(
            resources,
            &serde_json::json!({
                "../../.codebot-build/tauri-resources/voice/": "voice/",
                "icons/Assets.car": "Assets.car",
                "../../vendor/live-editor/live-editor.html": "live-editor/live-editor.html",
                "../../vendor/live-editor/live-editor.js": "live-editor/live-editor.js",
                "../../vendor/live-editor/live-editor.css": "live-editor/live-editor.css",
                "../../build/licenses/": "licenses/",
                "../../vendor/live-editor/LICENSES.txt": "licenses/live-editor-LICENSES.txt",
                "../../resources/cli/codebot-cli.mjs": "cli/codebot-cli.mjs",
                "../../resources/plugin-catalog/": "plugin-catalog/",
                "../../resources/agent-import/": "agent-import/",
                "../../provider-runtime-blocklist.json": "provider-runtime-blocklist.json",
            })
        );
        for source in resources.as_object().unwrap().keys().filter(|source| !source.contains("build/") && !source.starts_with("icons/")) {
            assert!(Path::new(env!("CARGO_MANIFEST_DIR")).join(source).exists(), "{source}");
        }
        // Development builds bundle nothing: they read `<repository>/.codebot-build/voice` (`with_resources`), and
        // tauri-build would fail without the staged folder.
        assert!(json("tauri.conf.json")["bundle"].get("resources").is_none());
        let electron = read("../../electron-builder.yml");
        assert!(electron.contains("  - from: vendor/live-editor\n    to: live-editor\n"));
        assert!(
            electron.contains("  - from: vendor/live-editor/LICENSES.txt\n    to: licenses/live-editor-LICENSES.txt\n")
        );
        let from_to = "    - from: .codebot-build/voice/runtime\n      to: voice/runtime\n";
        assert_eq!(electron.matches(from_to).count(), 3, "macOS, Windows and Linux bundle the runtime");
        let stage = read("tools/stage-voice-runtime.ts");
        assert!(stage.contains("const SOURCE = resolve(\".codebot-build/voice/runtime\");"));
        assert!(stage.contains("const TARGET = resolve(\".codebot-build/tauri-resources/voice/runtime\");"));
        assert!(stage.contains("entry.name === VOICE_RUNTIME_ADDON) continue;"), "the Node addon stays out");
        assert!(read("../../.gitignore").lines().any(|line| line == ".codebot-build/"));
    }

    #[test]
    fn the_data_folder_argument_takes_both_forms_and_the_last_one_counts() {
        assert_eq!(user_data_argument(args(&["--user-data-dir=/a"])).as_deref(), Some("/a"));
        assert_eq!(user_data_argument(args(&["--user-data-dir", "/b"])).as_deref(), Some("/b"));
        assert_eq!(user_data_argument(args(&["--user-data-dir=/a", "--user-data-dir", " /c "])).as_deref(), Some("/c"));
        // As in Electron: the last value counts, also when it is empty.
        assert_eq!(user_data_argument(args(&["--user-data-dir=/a", "--user-data-dir="])), None);
        assert_eq!(user_data_argument(args(&["--user-data-dir"])), None);
        // A switch is not a value.
        assert_eq!(user_data_argument(args(&["--user-data-dir", "--user-data-dir=/d"])).as_deref(), Some("/d"));
        assert_eq!(user_data_argument(args(&["codebot://open", "--user-data-directory=/x", "--user-data-dirx"])), None);
    }

    #[test]
    fn the_data_folder_comes_from_the_environment_the_argument_or_the_electron_folder() {
        let never = || -> Option<PathBuf> { panic!("only the switch asks for the Electron folder") };
        let absolute = |dir: &str| std::path::absolute(dir).unwrap();
        assert_eq!(
            choose(Some("/env".into()), Some("/arg".into()), true, never),
            Some(("/env".into(), Source::Environment))
        );
        assert_eq!(
            choose(Some("".into()), Some("/arg".into()), true, never),
            Some((absolute("/arg"), Source::Argument))
        );
        assert_eq!(
            choose(None, Some("profile".into()), false, never),
            Some((std::env::current_dir().unwrap().join("profile"), Source::Argument))
        );
        assert_eq!(
            choose(None, None, true, || Some("/home/u/.config/CodeBot".into())),
            Some(("/home/u/.config/CodeBot".into(), Source::ElectronFolder))
        );
        assert_eq!(choose(None, None, false, never), None);
        assert_eq!(choose(None, None, true, || None), None);
    }

    fn never() -> ElectronLock {
        panic!("only a blocked migration reads the Electron lock")
    }

    #[test]
    fn a_blocked_migration_quits_and_every_other_outcome_starts() {
        let why = "the Electron app is running (process 42 holds /d/SingletonLock); quit it, then open this app again";
        let next = next_step(&Outcome::Blocked(why.into()), || ElectronLock::Held("process 42".into()));
        assert_eq!(next, Next::Quit(format!("CodeBot cannot open your data now: {why}.")));
        // A neutral text: the reason says what to do (a full disk, a read-only folder, ...); no second period.
        let next = next_step(&Outcome::Blocked("the disk is full.".into()), || ElectronLock::Free);
        assert_eq!(next, Next::Quit("CodeBot cannot open your data now: the disk is full.".into()));
        assert_eq!(next_step(&Outcome::Interrupted("cannot take the migration lock".into()), never), Next::Start);
        assert_eq!(next_step(&Outcome::NothingToMigrate, never), Next::Start);
        assert_eq!(next_step(&Outcome::AlreadyDone { id: "m1".into() }, never), Next::Start);
    }

    #[test]
    fn a_lock_of_another_computer_asks_and_a_stopped_migration_keeps_the_folder_closed() {
        let why =
            "the data folder is in use on another computer (SingletonLock names the computer \"mini\" (process 7))";
        let next = next_step(&Outcome::Blocked(why.into()), || ElectronLock::OtherHost("mini".into()));
        let Next::AskOtherComputer(message) = next else { panic!("{next:?}") };
        assert!(message.starts_with(&format!("CodeBot cannot open your data now: {why}.")), "{message}");
        assert!(message.contains(OPEN_ANYWAY), "{message}");
        // The migration thread ended without an outcome: the snapshot may not be settled.
        assert!(matches!(next_step(&stopped(), || ElectronLock::Free), Next::Quit(_)));
    }

    #[test]
    fn the_app_lock_is_held_while_the_app_runs_and_a_second_app_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let (next, lock) = decide(&Outcome::NothingToMigrate, temp.path(), false);
        assert_eq!(next, Next::Start);
        let lock = lock.expect("the app lock");
        assert!(temp.path().join(MIGRATION_DIR).join("app.lock").is_file());
        let (next, second) = decide(&Outcome::NothingToMigrate, temp.path(), false);
        assert!(second.is_none());
        let Next::Quit(message) = next else { panic!("{next:?}") };
        assert!(message.contains("the app already runs on this data folder"), "{message}");
        drop(lock);
        let (next, lock) = decide(&Outcome::AlreadyDone { id: "m1".into() }, temp.path(), false);
        assert_eq!(next, Next::Start);
        assert!(lock.is_some());
        // A blocked migration takes no lock.
        let (next, lock) = decide(&Outcome::Blocked("the disk is full".into()), temp.path(), false);
        assert!(matches!(next, Next::Quit(_)) && lock.is_none(), "{next:?}");
    }

    /// A real `SingletonLock` that names another computer (as Chromium makes it: a link to `<host>-<pid>`).
    #[cfg(unix)]
    #[test]
    fn open_anyway_is_offered_for_a_lock_of_another_computer_and_asked_once() {
        let temp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("another-computer.invalid-4242", temp.path().join("SingletonLock")).unwrap();
        let blocked = Outcome::Blocked("the data folder is in use on another computer".into());
        let (next, lock) = decide(&blocked, temp.path(), false);
        assert!(matches!(next, Next::AskOtherComputer(_)) && lock.is_none(), "{next:?}");
        // After "Open anyway" the run does not check the lock; a block then has another reason and quits.
        let (next, _) = decide(&blocked, temp.path(), true);
        assert!(matches!(next, Next::Quit(_)), "{next:?}");
        let (next, lock) = decide(&Outcome::NothingToMigrate, temp.path(), true);
        assert_eq!(next, Next::Start);
        assert!(lock.is_some());
    }

    #[test]
    fn the_test_mode_never_opens_the_system_key_store() {
        assert!(matches!(options("/d".into(), true).keys, KeySource::Skip));
        assert!(matches!(options("/d".into(), false).keys, KeySource::System { .. }));
        assert!(matches!(options("/d".into(), false).mode, codebot_migrate::Mode::InPlace { snapshot: true }));
    }

    #[test]
    fn the_seed_commands_have_the_names_that_the_seed_script_calls() {
        // `#[tauri::command]` names a command after its function.
        assert_eq!(renderer::BACKDROP_COMMAND, "migration_renderer_backdrop");
        assert_eq!(renderer::SEEDED_COMMAND, "migration_renderer_seeded");
    }

    #[test]
    fn only_the_main_window_takes_the_seed_and_only_with_the_switch_on() {
        let data = Path::new("/data");
        assert_eq!(seed_folder(true, shell::MAIN_LABEL, data), Ok(data.join("migration")));
        assert!(seed_folder(false, shell::MAIN_LABEL, data).is_err());
        assert!(seed_folder(true, "chat-local-agent_1", data).is_err());
        assert!(seed_folder(true, "island-1-0", data).is_err());
        assert_eq!(seed_script_in(false, data), None);
    }

    #[test]
    fn the_progress_page_is_a_data_url_without_script() {
        let url = progress_url().unwrap();
        assert_eq!(url.scheme(), "data");
        assert!(url.as_str().len() < 4096, "{}", url.as_str().len());
        assert!(PROGRESS_PAGE.contains("Updating your data"));
        assert!(!PROGRESS_PAGE.contains("<script"));
    }

    /// The Electron profile fixture of `codebot-migrate`, migrated as the start does it in the test mode (in place, no
    /// key store), then seeded as the main window does it.
    #[test]
    fn a_migrated_profile_gives_the_main_window_its_renderer_data_once() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("CodeBot");
        copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../migrate/tests/fixtures/electron-profile"), &data);
        std::fs::remove_file(data.join("expected.json")).unwrap();
        let mut options = options(data.clone(), true);
        options.free_space_margin = 0;
        let outcome = codebot_migrate::run(&options);
        assert!(matches!(&outcome, Outcome::Migrated(report) if report.ok()), "{outcome:?}");
        assert_eq!(next_step(&outcome, never), Next::Start);

        let script = seed_script_in(true, &data).expect("a seed script");
        for origin in RENDERER_ORIGINS {
            assert!(script.contains(origin), "{origin}");
        }
        assert!(script.contains("migration_renderer_backdrop") && script.contains("migration_renderer_seeded"));
        let dir = seed_folder(true, shell::MAIN_LABEL, &data).unwrap();
        let backdrops = renderer::read_backdrop_manifest(&dir);
        assert!(!backdrops.is_empty());
        for backdrop in &backdrops {
            assert!(!renderer::backdrop_bytes(&dir, &backdrop.id).unwrap().is_empty(), "{}", backdrop.id);
        }
        assert!(renderer::backdrop_bytes(&dir, "not-a-backdrop").is_err());

        // The report of the script: nothing is left to seed, so the next main window gets no script.
        let id = codebot_migrate::engine::finished_run(&data).unwrap();
        let added = u32::try_from(backdrops.len()).unwrap();
        renderer::confirm_seed(&dir, &SeedReport { id, added: 1, backdrops_added: added, ..SeedReport::default() })
            .unwrap();
        assert_eq!(seed_script_in(true, &data), None);
        // The next start only checks.
        assert!(matches!(codebot_migrate::run(&options), Outcome::AlreadyDone { .. }));
    }
}
