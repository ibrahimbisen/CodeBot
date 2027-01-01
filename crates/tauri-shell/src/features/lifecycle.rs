//! The life of the app and its main window: port of the app and window events of `src/main/index.ts`
//! (`second-instance`, `activate`, `window-all-closed`, `before-quit`, `quitFor`, `reopenMainWindow`, the relaunch of a
//! second launch during the quit) and `src/main/main-window.ts` (the `close` and `closed` handlers of the main window,
//! `confirmCloseWhileWorking`, `showMainWindow`, `hideWindowsForQuit`) with `src/main/main-window-state.ts`
//! (`presentMainWindow`, `secondLaunchResponse`).
//!
//! As in Electron:
//! - closing the main window hides it on macOS, and everywhere while "keep running in the background" is on; on Windows
//!   and Linux the app quits when the main window has closed, and first asks while agents work;
//! - the Dock icon (macOS `activate`, Tauri `RunEvent::Reopen`) shows the main window, or opens it again;
//! - macOS keeps the app running without windows;
//! - a second launch shows the main window; during the quit it starts the app again after the exit, with its link;
//! - the quit saves the main window's place and hides every window first; then no window shows again.
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use super::{deep_links, text};
use crate::shell;

/// `secondLaunchResponse`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecondLaunch {
    Present,
    Reopen,
    Relaunch,
    Ignore,
}

/// `secondLaunchResponse`: nothing while the session ends; a relaunch during the quit; else show or reopen the window.
pub fn second_launch_response(session_ending: bool, quitting: bool, has_main_window: bool, started: bool) -> SecondLaunch {
    if session_ending {
        SecondLaunch::Ignore
    } else if quitting {
        SecondLaunch::Relaunch
    } else if has_main_window {
        SecondLaunch::Present
    } else if started {
        SecondLaunch::Reopen
    } else {
        SecondLaunch::Ignore
    }
}

/// What a close of the main window does (`window.on("close")`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseAction {
    /// Windows and Linux, agents work, no background run: ask first (`confirmCloseWhileWorking`).
    AskWhileWorking,
    /// macOS, or the background run: hide the window.
    Hide,
    /// The window closes.
    Close,
}

pub fn close_action(macos: bool, keep_running_in_background: bool, quitting: bool, close_confirmed: bool, working_agents: usize) -> CloseAction {
    if !macos && !keep_running_in_background && !quitting && !close_confirmed && working_agents > 0 {
        CloseAction::AskWhileWorking
    } else if (macos || keep_running_in_background) && !quitting {
        CloseAction::Hide
    } else {
        CloseAction::Close
    }
}

/// The arguments of the relaunch (`relaunchApp`): the own arguments without links, then the link of the second launch.
pub fn relaunch_arguments(own: &[String], second: &[String], options: &deep_links::InviteOptions) -> Vec<String> {
    let link = |value: &String| deep_links::parse_deep_link(value, options).is_some();
    let mut arguments: Vec<String> = own.iter().filter(|value| !link(value)).cloned().collect();
    if let Some(found) = second.iter().find(|value| link(value)) {
        arguments.push(found.clone());
    }
    arguments
}

pub type Installer = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// The quit and window flags of the main process (`isQuitting`, `windowsKeptHidden`, `closeConfirmed`, the open
/// confirmations, `hiddenWhileWorking`, `relaunchRequested`).
#[derive(Default)]
pub struct Life {
    quitting: AtomicBool,
    kept_hidden: AtomicBool,
    close_confirmed: AtomicBool,
    close_confirmation_open: AtomicBool,
    quit_confirmation_open: AtomicBool,
    relaunch: Mutex<Option<Vec<String>>>,
    installer: Mutex<Option<Installer>>,
}

impl Life {
    pub fn quitting(&self) -> bool {
        self.quitting.load(Ordering::SeqCst)
    }

    pub fn kept_hidden(&self) -> bool {
        self.kept_hidden.load(Ordering::SeqCst)
    }

    /// `relaunchRequested`: only the first request counts.
    pub fn request_relaunch(&self, mut arguments: Vec<String>) -> bool {
        arguments.retain(|argument| argument != codebot_restart_guard::BACKGROUND_ARGUMENT);
        let mut relaunch = self.relaunch.lock().unwrap_or_else(|e| e.into_inner());
        if relaunch.is_some() {
            return false;
        }
        *relaunch = Some(arguments);
        true
    }

    fn relaunches(&self) -> bool {
        self.relaunch.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    fn take_relaunch(&self) -> Option<Vec<String>> {
        self.relaunch.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn keep_installer(&self, installer: Installer) {
        *self.installer.lock().unwrap_or_else(|e| e.into_inner()) = Some(installer);
    }

    fn installs(&self) -> bool {
        self.installer.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    fn run_installer(&self) -> Option<Result<(), String>> {
        let installer = self.installer.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        Some(installer())
    }
}

fn life(app: &AppHandle) -> Option<tauri::State<'_, super::Early>> {
    app.try_state::<super::Early>()
}

/// True when the app quits (`isQuitting`).
pub fn quitting(app: &AppHandle) -> bool {
    life(app).is_some_and(|early| early.life.quitting())
}

/// True while the close question of the main window is open (`closeConfirmationOpen`).
pub fn close_confirmation_open(app: &AppHandle) -> bool {
    life(app).is_some_and(|early| early.life.close_confirmation_open.load(Ordering::SeqCst))
}

/// `showMainWindow`: not after the quit started; macOS shows the app first; a minimized window comes back. The test
/// mode (`shell::test_mode`) never shows or focuses a window.
pub fn show_main_window(app: &AppHandle, window: &WebviewWindow) {
    if life(app).is_some_and(|early| early.life.kept_hidden()) {
        return;
    }
    super::background::shown(app);
    if shell::test_mode() {
        return;
    }
    #[cfg(target_os = "macos")]
    let _ = app.show();
    if window.is_minimized().unwrap_or(false) {
        let _ = window.unminimize();
        if wayland_windows() {
            let _ = window.hide();
        }
    }
    let _ = window.show();
    let _ = window.set_focus();
    super::set_hidden_while_working(app, false);
    super::renderer_recovery::shown(app);
}

/// `process.platform === "linux" && !usesX11Windows()`.
fn wayland_windows() -> bool {
    cfg!(target_os = "linux")
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
        && std::env::var("GDK_BACKEND").map_or(true, |backend| !backend.split(',').next().unwrap_or("").eq_ignore_ascii_case("x11"))
}

/// `reopenMainWindow`: the main window (made again when it was closed), shown.
pub fn reopen_main_window(app: &AppHandle) {
    match shell::open_main_window(app) {
        Ok(window) => show_main_window(app, &window),
        Err(error) => tracing::error!(%error, "Unable to open the main window"),
    }
}

/// `app.on("activate")` (`RunEvent::Reopen`, the Dock icon): after the start, show the main window or open it again.
#[cfg(target_os = "macos")]
pub fn on_reopen(app: &AppHandle) {
    if !shell::started(app) {
        return;
    }
    match app.get_webview_window(shell::MAIN_LABEL) {
        Some(window) => show_main_window(app, &window),
        None => match app.get_window(shell::MAIN_LABEL) {
            Some(window) => {
                let _ = app.show();
                let _ = window.show();
                let _ = window.set_focus();
            }
            None => reopen_main_window(app),
        },
    }
}

/// `app.on("second-instance")`: its link first, then the window (or the relaunch during the quit).
pub fn on_second_instance(app: &AppHandle, argv: &[String]) {
    super::accept_arguments(app, argv);
    if !shell::started(app) {
        // The start waits: the recovery window (`openStartRecovery.present()`) or the first-run migration.
        if super::start_recovery::waiting() {
            super::start_recovery::present(app);
        } else {
            crate::migration::present_progress(app);
        }
        return;
    }
    let Some(early) = life(app) else { return };
    let window = app.get_webview_window(shell::MAIN_LABEL);
    match second_launch_response(false, early.life.quitting(), window.is_some(), true) {
        SecondLaunch::Present => {
            if let Some(window) = window {
                show_main_window(app, &window);
            }
        }
        SecondLaunch::Reopen => reopen_main_window(app),
        SecondLaunch::Relaunch => {
            let own: Vec<String> = std::env::args().skip(1).collect();
            let second: Vec<String> = argv.iter().skip(1).cloned().collect();
            if early.life.request_relaunch(relaunch_arguments(&own, &second, &early.link_options())) {
                tracing::info!("a second launch came during the quit: the app starts again after the exit");
            }
        }
        SecondLaunch::Ignore => {}
    }
}

/// `quitFor(reason)` and `prepareForShutdown`: the quit flag, the window place saved, every window hidden, then the
/// exit (the Velm exit gate of `main.rs` can hold it).
pub fn quit(app: &AppHandle, reason: &str) {
    tracing::info!(reason, "quit");
    super::page_watch::note_at_quit(app);
    record_exit(reason);
    begin_quit(app);
    app.exit(0);
}

pub fn quit_completely(app: &AppHandle) {
    super::stay_stopped(app);
    quit(app, "quit_completely");
}

/// The restart when idle with the target `relaunch` (`update-handlers.ts`: `relaunchApp()` when packaged, then
/// `app.quit()`): the quit, and a packaged app starts again after the exit with its own arguments.
pub fn relaunch(app: &AppHandle) {
    if super::packaged() {
        request_own_relaunch(app);
    }
    quit(app, "quit");
}

#[cfg_attr(not(feature = "updater"), allow(dead_code))]
pub fn relaunch_after_update(app: &AppHandle, installer: Option<Installer>) {
    if let (Some(early), Some(installer)) = (life(app), installer) {
        early.life.keep_installer(installer);
    }
    request_own_relaunch(app);
    quit(app, "update");
}

fn request_own_relaunch(app: &AppHandle) {
    let own: Vec<String> = std::env::args().skip(1).collect();
    if let Some(early) = life(app) {
        early.life.request_relaunch(own);
    }
}

static EXIT_RECORDED: Mutex<bool> = Mutex::new(false);

/// `recordExit(reason)`: the first reason of the quit goes to the start attempts and the run marker.
pub fn record_exit(reason: &str) {
    let mut recorded = EXIT_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    if std::mem::replace(&mut *recorded, true) {
        return;
    }
    super::start_attempts::quitting();
    super::restart_guard::quitting();
    if windows_shuts_down() {
        super::run_marker::os_shutdown();
    }
    super::run_marker::quitting(reason);
}

pub fn continue_after_failed_install(app: &AppHandle) {
    let mut recorded = EXIT_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    if quitting(app) || !super::run_marker::keeps_running_after("update") {
        return;
    }
    super::restart_guard::keeps_running(app);
    *recorded = false;
}

#[allow(unsafe_code)]
fn windows_shuts_down() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
        unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
    }
    #[cfg(not(windows))]
    false
}

/// `SHUTDOWN_DEADLINE_MS`.
const SHUTDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// The quit step that runs now and when it started: the quit deadline writes it to the log, so a quit that hangs
/// shows where.
static QUIT_STEP: Mutex<Option<(&'static str, std::time::Instant)>> = Mutex::new(None);

/// Records the quit step that starts now.
pub fn quit_step(step: &'static str) {
    *QUIT_STEP.lock().unwrap_or_else(|e| e.into_inner()) = Some((step, std::time::Instant::now()));
}

/// The quit step that runs now and how long it has run.
fn current_quit_step() -> Option<(&'static str, std::time::Duration)> {
    QUIT_STEP.lock().unwrap_or_else(|e| e.into_inner()).map(|(step, since)| (step, since.elapsed()))
}

/// Runs one quit step on its own thread and waits for it at most `limit`, so that a step that hangs cannot hold the
/// main thread (the 30 s quit deadline would end the app then). After `limit` the quit goes on without it.
pub fn run_quit_step(step: &'static str, limit: std::time::Duration, work: impl FnOnce() + Send + 'static) -> bool {
    quit_step(step);
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let started = std::thread::Builder::new().name(format!("codebot-quit-{step}")).spawn(move || {
        work();
        let _ = done.send(());
    });
    if let Err(error) = started {
        tracing::warn!(%error, step, "the quit step did not start");
        return false;
    }
    let ended = finished.recv_timeout(limit).is_ok();
    if !ended {
        tracing::warn!(step, "The quit step did not end within {} ms. The quit goes on without it.", limit.as_millis());
    }
    ended
}

/// `forceExitAfterShutdownDeadline`: a quit that does not end in 30 s ends the process. The log gets the quit step
/// that did not end, and an update or a restart still starts the app again.
fn force_exit_after_shutdown_deadline(app: &AppHandle) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    let started = std::thread::Builder::new().name("codebot-quit-deadline".into()).spawn(move || {
        std::thread::sleep(SHUTDOWN_DEADLINE);
        tracing::error!("CodeBot did not quit within {} ms and will exit now.", SHUTDOWN_DEADLINE.as_millis());
        match current_quit_step() {
            Some((step, running)) => {
                tracing::error!(step, running_ms = running.as_millis() as u64, "The quit step that did not end.")
            }
            None => tracing::error!("No quit step started: the exit event of the app did not come."),
        }
        super::run_marker::quit_timed_out();
        let service_starts_again = start_relaunch(&app);
        if INSTALLER_RUNS.load(Ordering::SeqCst) {
            std::thread::sleep(INSTALLER_DEADLINE);
        }
        std::process::exit(exit_code(service_starts_again, super::background_at_exit(&app)).unwrap_or(0));
    });
    if let Err(error) = started {
        tracing::warn!(%error, "the quit deadline did not start");
    }
}

fn begin_quit(app: &AppHandle) {
    record_exit("quit");
    force_exit_after_shutdown_deadline(app);
    quit_step("exit requested");
    if let Some(early) = life(app) {
        early.life.quitting.store(true, Ordering::SeqCst);
    }
    super::flush_window_state(app);
    crate::live_pages::page_windows::save_all(app);
    super::remote_window::save_all(app);
    hide_windows_for_quit(app);
}

/// `hideWindowsForQuit`.
fn hide_windows_for_quit(app: &AppHandle) {
    if let Some(early) = life(app) {
        early.life.kept_hidden.store(true, Ordering::SeqCst);
    }
    for window in app.webview_windows().values() {
        let _ = window.hide();
    }
}

/// What an exit request (`RunEvent::ExitRequested`) does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitRequest {
    /// macOS, the last window closed and no quit started: the app keeps running.
    Stay,
    /// The last window closed and the app quits (Windows and Linux, or a quit that already started).
    LastWindowClosed,
    /// An exit with a code (a quit, an update, a restart): the app quits.
    Quit,
}

/// The decision of an exit request. `code` is Tauri's exit code (`None`: the last window closed). Only the code, the
/// system and the quit flag count: the menu bar mode and the quit guard do not, so an update relaunch (`quit` sets
/// the flag, then exits with code 0) always quits.
pub fn exit_request(code: Option<i32>, macos: bool, quitting: bool) -> ExitRequest {
    match code {
        None if macos && !quitting => ExitRequest::Stay,
        None => ExitRequest::LastWindowClosed,
        Some(_) => ExitRequest::Quit,
    }
}

/// `RunEvent::ExitRequested`: true when the exit must not happen. Without a code the last window has closed: macOS
/// keeps running (`window-all-closed` quits only elsewhere). Any other exit is the quit.
pub fn on_exit_requested(app: &AppHandle, code: Option<i32>) -> bool {
    if code.is_none() && !quitting(app) && super::window_rebuild::runs() {
        return true;
    }
    let decision = exit_request(code, cfg!(target_os = "macos"), quitting(app));
    if decision == ExitRequest::Stay {
        return true;
    }
    if decision == ExitRequest::LastWindowClosed {
        tracing::info!(reason = "window_all_closed", "quit");
        // Electron: the main window's `closed` quits Windows and Linux (`recordExit("main_window_closed")`).
        record_exit("main_window_closed");
    }
    begin_quit(app);
    false
}

/// `RunEvent::Exit`: the window place is saved, and a relaunch asked by a second launch during the quit starts the app
/// again (`app.relaunch`). The single instance lock is given up first, so the new process takes it.
pub fn on_exit(app: &AppHandle) {
    super::flush_window_state(app);
    super::power::stop(app);
    #[cfg(target_os = "macos")]
    super::lid::on_exit(life(app).is_some_and(|early| early.life.relaunches()));
    // `updater.stop()` and `idleRestart.dispose()`: no more checks; a held routine window is kept for the next start.
    if let Some(native) = app.try_state::<std::sync::Arc<crate::native::Native>>() {
        native.updates().stop();
    }
    // The end of `prepareForShutdown`: this run ended cleanly.
    super::run_marker::clean();
    super::single_instance::on_exit();
    if life(app).is_some_and(|early| early.life.installs()) {
        app.cleanup_before_exit();
    }
    let service_starts_again = start_relaunch(app);
    if let Some(code) = exit_code(service_starts_again, super::background_at_exit(app)) {
        std::process::exit(code);
    }
}

static INSTALLER_RUNS: AtomicBool = AtomicBool::new(false);
const INSTALLER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

fn run_installer(life: &Life) -> bool {
    if !life.installs() {
        return false;
    }
    quit_step("installer");
    codebot_bridge::runtime::hold_watchdogs();
    INSTALLER_RUNS.store(true, Ordering::SeqCst);
    let result = life.run_installer();
    INSTALLER_RUNS.store(false, Ordering::SeqCst);
    match result {
        Some(Ok(())) => true,
        Some(Err(error)) => {
            tracing::error!(%error, "the update was not installed: the version that is there starts again");
            false
        }
        None => false,
    }
}

fn exit_code(service_starts_again: bool, background: Option<i32>) -> Option<i32> {
    if service_starts_again { Some(super::background::EXIT_START_AGAIN) } else { background }
}

#[cfg(target_os = "linux")]
fn runs_in_desktop_service() -> bool {
    std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|groups| in_service(&groups, codebot_screen_x11::service::UNIT))
}

#[cfg(not(target_os = "linux"))]
fn runs_in_desktop_service() -> bool {
    false
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn in_service(groups: &str, unit: &str) -> bool {
    groups.lines().any(|line| line.split('/').any(|group| group == unit))
}

/// Starts the app again when a relaunch was asked (an update, a restart, a second launch during the quit). The single
/// instance lock is given up first, so the new process takes it. Only the first call starts it.
fn start_relaunch(app: &AppHandle) -> bool {
    let Some(arguments) = life(app).and_then(|early| early.life.take_relaunch()) else { return false };
    super::single_instance::release();
    if life(app).is_some_and(|early| run_installer(&early.life)) {
        return false;
    }
    if runs_in_desktop_service() {
        tracing::info!("the service starts the app again after the exit");
        return true;
    }
    tracing::info!("the app starts again after the exit");
    match tauri::process::current_binary(&app.env()) {
        Ok(program) => {
            if let Err(error) = relaunch_command(&program, &arguments).spawn() {
                tracing::error!(%error, "the relaunch did not start");
            }
        }
        Err(error) => tracing::error!(%error, "the relaunch has no program path"),
    }
    false
}

/// The environment variable that tells the new process that it was started by a relaunch (an update or a restart):
/// it stays awake while it starts (`power::hold_after_relaunch`), also when no one uses the computer.
pub const RELAUNCHED_ENV: &str = "CODEBOT_RELAUNCHED";

/// The shell script of the relaunch on macOS and Linux. `$1` is this process, `$2` its program, the rest is the
/// command that starts the app. It waits until this process has ended (at most 60 s), so the new process finds the
/// single instance lock, the Team API port and the database free. A process that still runs then (an exit that hangs)
/// gets SIGKILL, but only when `ps` names the same program (the number can belong to another process by then); the
/// script waits 5 s more for it to end. Then it starts the app.
#[cfg(unix)]
const RELAUNCH_SCRIPT: &str = r#"pid="$1"; program="$2"; shift 2
alive() { kill -0 "$pid" 2>/dev/null; }
i=0; while alive && [ "$i" -lt 300 ]; do sleep 0.2; i=$((i+1)); done
if alive && [ "$(ps -p "$pid" -o comm= 2>/dev/null)" = "$program" ]; then
  kill -KILL "$pid" 2>/dev/null
  i=0; while alive && [ "$i" -lt 25 ]; do sleep 0.2; i=$((i+1)); done
fi
exec "$@""#;

/// The app bundle of a macOS program (`<name>.app/Contents/MacOS/<program>`), else None.
pub fn app_bundle(program: &std::path::Path) -> Option<&std::path::Path> {
    let macos = program.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let named = |path: &std::path::Path, name: &str| path.file_name().is_some_and(|found| found == name);
    let app = bundle.extension().is_some_and(|extension| extension == "app");
    (named(macos, "MacOS") && named(contents, "Contents") && app).then_some(bundle)
}

/// The command line that starts the app again. macOS with an app bundle: `open -n -a <bundle>` (LaunchServices), so
/// the new app is a normal app as after a start by hand: in front, with its own Dock icon and privacy (TCC)
/// permissions. A program that the shell starts itself is not activated and stays half there. `open` gives the
/// app only the variables of `--env`: the relaunch mark and the data folder. Else: the program and its arguments.
pub fn launch_line(
    macos: bool,
    program: &std::path::Path,
    arguments: &[String],
    user_data: Option<&std::ffi::OsStr>,
) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;
    let Some(bundle) = app_bundle(program).filter(|_| macos) else {
        let mut line = vec![OsString::from(program)];
        line.extend(arguments.iter().map(OsString::from));
        return line;
    };
    let mut line: Vec<OsString> = ["/usr/bin/open", "-n", "-a"].into_iter().map(OsString::from).collect();
    line.push(bundle.into());
    line.push("--env".into());
    line.push(format!("{RELAUNCHED_ENV}=1").into());
    if let Some(dir) = user_data.filter(|dir| !dir.is_empty()) {
        let mut value = OsString::from(format!("{}=", crate::migration::USER_DATA_ENV));
        value.push(dir);
        line.push("--env".into());
        line.push(value);
    }
    if !arguments.is_empty() {
        line.push("--args".into());
        line.extend(arguments.iter().map(OsString::from));
    }
    line
}

/// The command that starts the app again. macOS and Linux: a small shell in its own process group (a signal to this
/// app's group does not stop it), which waits for this process to end. Windows: the program at once (the single
/// instance lock was given up).
fn relaunch_command(program: &std::path::Path, arguments: &[String]) -> std::process::Command {
    let user_data = std::env::var_os(crate::migration::USER_DATA_ENV);
    let line = launch_line(cfg!(target_os = "macos"), program, arguments, user_data.as_deref());
    relaunch_command_after(std::process::id(), program, &line)
}

fn relaunch_command_after(pid: u32, program: &std::path::Path, line: &[std::ffi::OsString]) -> std::process::Command {
    #[cfg(unix)]
    let mut command = {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(RELAUNCH_SCRIPT)
            .arg("codebot-relaunch")
            .arg(pid.to_string())
            .arg(program)
            .args(line)
            .process_group(0);
        command
    };
    #[cfg(not(unix))]
    let mut command = {
        let _ = (pid, program);
        // No console flag: it is this app, a window program.
        let mut command = std::process::Command::new(&line[0]);
        command.args(&line[1..]);
        command
    };
    command
        .env(RELAUNCHED_ENV, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    command
}

/// The window events of the main window (`close`, `closed`, `move`, `resize`, `show`).
pub fn on_main_window_event(window: &WebviewWindow, event: &WindowEvent) {
    let app = window.app_handle();
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            let Some(early) = life(app) else { return };
            let action = close_action(
                cfg!(target_os = "macos"),
                super::keep_running_in_background(app),
                early.life.quitting(),
                early.life.close_confirmed.load(Ordering::SeqCst),
                super::working_agents(app).len(),
            );
            match action {
                CloseAction::AskWhileWorking => {
                    api.prevent_close();
                    if !early.life.close_confirmation_open.swap(true, Ordering::SeqCst) {
                        confirm_close_while_working(window.clone());
                    }
                }
                CloseAction::Hide => {
                    super::remember_window_state(window);
                    api.prevent_close();
                    crate::browser::release_local_control(app);
                    let _ = window.hide();
                }
                CloseAction::Close => super::remember_window_state(window),
            }
        }
        WindowEvent::Destroyed => {
            // `webContents.once("destroyed", onRendererGone)`: links wait for the next main page.
            super::main_renderer_reset(app);
            super::remote_window::close_all(app);
            for (label, chat) in app.webview_windows() {
                if label.starts_with(shell::CHAT_PREFIX) || label.starts_with(shell::PAGE_WINDOW_PREFIX) {
                    let _ = chat.close();
                }
            }
            // `attachQuitOnMainWindowClose`: off macOS the app quits with its main window.
            if !cfg!(target_os = "macos") && !quitting(app) && !super::window_rebuild::runs() {
                quit(app, "main_window_closed");
            }
        }
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => super::remember_window_state(window),
        WindowEvent::Focused(true) => {
            super::set_hidden_while_working(app, false);
            super::renderer_recovery::shown(app);
        }
        #[cfg(target_os = "macos")]
        WindowEvent::Focused(false) => super::keys::blur(app, window.label()),
        _ => {}
    }
}

/// `confirmCloseWhileWorking`: Keep Running hides the window (the tray stays while it is hidden), Quit closes it.
fn confirm_close_while_working(window: WebviewWindow) {
    let app = window.app_handle().clone();
    let count = super::working_agents(&app).len();
    let message = text::close_working_title(count);
    let buttons = [text::CLOSE_KEEP_RUNNING, text::QUIT_CONFIRM, text::CANCEL];
    let (handle, target) = (app.clone(), window.clone());
    ask(&app, MessageDialogKind::Info, Some(&target), &message, text::CLOSE_WORKING_BODY, &buttons, 2, move |response| {
        let app = handle;
        if let Some(early) = life(&app) {
            early.life.close_confirmation_open.store(false, Ordering::SeqCst);
            match response {
                0 => {
                    super::remember_window_state(&window);
                    super::set_hidden_while_working(&app, true);
                    crate::browser::release_local_control(&app);
                    let _ = window.hide();
                }
                1 => {
                    early.life.close_confirmed.store(true, Ordering::SeqCst);
                    let _ = window.close();
                }
                _ => {}
            }
        }
    });
}

/// `macQuitItem` for ⌘Q (`triggeredByAccelerator`): with the quit guard on, ask first (one dialog at a time, never
/// after the quit started).
pub fn confirm_quit_from_shortcut(app: &AppHandle) {
    let Some(early) = life(app) else { return };
    if early.life.kept_hidden() || early.life.quit_confirmation_open.swap(true, Ordering::SeqCst) {
        return;
    }
    let handle = app.clone();
    let buttons = [text::QUIT_CONFIRM, text::CANCEL];
    ask(app, MessageDialogKind::Info, None, text::QUIT_CONFIRM_TITLE, text::QUIT_CONFIRM_BODY, &buttons, 1, move |response| {
        if let Some(early) = life(&handle) {
            early.life.quit_confirmation_open.store(false, Ordering::SeqCst);
        }
        if response == 0 {
            quit(&handle, "shortcut");
        }
    });
}

/// `dialog.showMessageBox` with its `type` (`kind`), `message`, `detail`, buttons (the first is the default) and
/// `cancelId`. macOS shows the message in bold and the detail under it (NSAlert); the other systems show both in the
/// text. `parent`: a sheet on that window; else a dialog of the app.
#[allow(clippy::too_many_arguments)]
pub(super) fn ask(
    app: &AppHandle,
    kind: MessageDialogKind,
    parent: Option<&WebviewWindow>,
    message: &str,
    detail: &str,
    buttons: &[&str],
    cancel_index: usize,
    answer: impl FnOnce(usize) + Send + 'static,
) {
    let (title, body) = if cfg!(target_os = "macos") {
        (Some(message.to_owned()), detail.to_owned())
    } else {
        (None, format!("{message}\n\n{detail}"))
    };
    let request = crate::dialogs::MessageRequest {
        kind,
        title,
        text: body,
        buttons: buttons.iter().map(|label| (*label).to_owned()).collect(),
        cancel_index,
    };
    let plugin_buttons = match buttons {
        [first, second] => MessageDialogButtons::OkCancelCustom((*first).into(), (*second).into()),
        [first, second, third, ..] => MessageDialogButtons::YesNoCancelCustom((*first).into(), (*second).into(), (*third).into()),
        [only] => MessageDialogButtons::OkCustom((*only).into()),
        [] => MessageDialogButtons::Ok,
    };
    let mut dialog = app.dialog().message(request.text.clone()).kind(request.kind).buttons(plugin_buttons);
    if let Some(title) = &request.title {
        dialog = dialog.title(title);
    }
    if let Some(window) = parent {
        dialog = dialog.parent(window);
    }
    dialog.show_with_result(move |result| answer(crate::dialogs::response_index(&request, &result)));
}

/// The renderer event of the menu: to `window` (one window, like `sendToRenderer`).
pub fn send_to_window(window: &WebviewWindow, channel: &str, value: Value) {
    use tauri::Emitter;
    let _ = window.emit_to(window.label(), shell::IPC_EVENT, serde_json::json!({ "channel": channel, "value": value }));
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn the_relaunch_starts_after_the_old_process_ended() {
        let folder = tempfile::tempdir().unwrap();
        let marker = folder.path().join("started");
        let mut old = std::process::Command::new("/bin/sleep").arg("1").spawn().unwrap();
        let pid = old.id();
        let reaper = std::thread::spawn(move || old.wait().unwrap());
        let started = std::time::Instant::now();
        let line = super::launch_line(
            true,
            std::path::Path::new("/usr/bin/touch"),
            &[marker.to_string_lossy().into_owned()],
            None,
        );
        let mut relaunch =
            super::relaunch_command_after(pid, std::path::Path::new("/bin/sleep"), &line).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(!marker.exists(), "the new process must wait for the old one");
        reaper.join().unwrap();
        assert!(relaunch.wait().unwrap().success());
        assert!(marker.exists());
        assert!(started.elapsed() >= std::time::Duration::from_millis(900));
    }

    use super::*;

    #[test]
    fn a_relaunch_in_the_desktop_service_leaves_the_start_to_the_service() {
        let unit = "codebot-desktop.service";
        let service = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/codebot-desktop.service\n";
        let session = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-codebot-4711.scope\n";
        assert!(in_service(service, unit));
        assert!(!in_service(session, unit));
        assert!(!in_service("", unit));
        assert_eq!(exit_code(true, None), Some(super::super::background::EXIT_START_AGAIN));
        assert_eq!(exit_code(false, None), None);
        assert_eq!(exit_code(false, Some(0)), Some(0));
    }

    #[test]
    fn the_second_launch_follows_electron() {
        assert_eq!(second_launch_response(true, true, true, true), SecondLaunch::Ignore);
        assert_eq!(second_launch_response(false, true, true, true), SecondLaunch::Relaunch);
        assert_eq!(second_launch_response(false, false, true, false), SecondLaunch::Present);
        assert_eq!(second_launch_response(false, false, false, true), SecondLaunch::Reopen);
        assert_eq!(second_launch_response(false, false, false, false), SecondLaunch::Ignore);
    }

    #[test]
    fn closing_the_main_window() {
        assert_eq!(close_action(true, false, false, false, 3), CloseAction::Hide, "macOS hides, it never asks");
        assert_eq!(close_action(true, false, true, false, 0), CloseAction::Close, "the quit closes");
        assert_eq!(close_action(false, false, false, false, 0), CloseAction::Close);
        assert_eq!(close_action(false, false, false, false, 2), CloseAction::AskWhileWorking);
        assert_eq!(close_action(false, false, false, true, 2), CloseAction::Close, "after Quit in the question");
        assert_eq!(close_action(false, true, false, false, 2), CloseAction::Hide, "the background run hides");
        assert_eq!(close_action(false, true, true, false, 2), CloseAction::Close);
    }

    /// macOS starts the new app through LaunchServices (`open -n -a <bundle>`), as a start by hand does; the relaunch
    /// mark and the data folder go with `--env`, the arguments after `--args`.
    #[test]
    fn a_macos_relaunch_opens_the_app_bundle() {
        use std::ffi::{OsStr, OsString};
        use std::path::Path;
        let program = Path::new("/Applications/CodeBot.app/Contents/MacOS/codebot-tauri-shell");
        assert_eq!(app_bundle(program), Some(Path::new("/Applications/CodeBot.app")));
        assert_eq!(app_bundle(Path::new("/target/debug/codebot-tauri-shell")), None);
        assert_eq!(app_bundle(Path::new("/Applications/CodeBot/Contents/MacOS/x")), None);
        let line = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        let data = OsStr::new("/Users/a/Library/Application Support/CodeBot");
        assert_eq!(
            launch_line(true, program, &["--flag".into()], Some(data)),
            line(&[
                "/usr/bin/open",
                "-n",
                "-a",
                "/Applications/CodeBot.app",
                "--env",
                "CODEBOT_RELAUNCHED=1",
                "--env",
                "CODEBOT_USER_DATA=/Users/a/Library/Application Support/CodeBot",
                "--args",
                "--flag",
            ])
        );
        assert_eq!(
            launch_line(true, program, &[], None),
            line(&["/usr/bin/open", "-n", "-a", "/Applications/CodeBot.app", "--env", "CODEBOT_RELAUNCHED=1"])
        );
        // Linux and Windows, and a program outside a bundle: the program itself.
        assert_eq!(
            launch_line(false, program, &["--flag".into()], Some(data)),
            line(&["/Applications/CodeBot.app/Contents/MacOS/codebot-tauri-shell", "--flag"])
        );
        let debug = Path::new("/target/debug/codebot-tauri-shell");
        assert_eq!(launch_line(true, debug, &[], None), line(&["/target/debug/codebot-tauri-shell"]));
    }

    /// A process that does not end in 60 s is not killed when its number now names another program.
    #[cfg(unix)]
    #[test]
    fn the_relaunch_kills_only_its_own_program() {
        let script = super::RELAUNCH_SCRIPT;
        assert!(script.contains(r#"[ "$(ps -p "$pid" -o comm= 2>/dev/null)" = "$program" ]"#));
        assert!(script.contains("kill -KILL"));
        // `ps -o comm=` names the full program path on macOS, which the check compares.
        #[cfg(target_os = "macos")]
        {
            let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
            let out = std::process::Command::new("/bin/ps")
                .args(["-p", &child.id().to_string(), "-o", "comm="])
                .output()
                .unwrap();
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "/bin/sleep");
        }
    }

    /// The Restart of an update: `relaunch_after_update` sets the quit flag, then exits with code 0. The exit goes on
    /// with the menu bar mode on, with agents at work and with Velm running. The quit guard asks only for ⌘Q
    /// (`confirm_quit_from_shortcut`); the update quit calls `quit` directly.
    #[test]
    fn an_update_relaunch_always_quits() {
        for macos in [true, false] {
            assert_eq!(exit_request(Some(0), macos, true), ExitRequest::Quit);
            assert_eq!(exit_request(Some(0), macos, false), ExitRequest::Quit);
            assert_eq!(exit_request(None, macos, true), ExitRequest::LastWindowClosed, "windows closed by the quit");
            // The menu bar mode and agents at work: a window that the quit closes closes; it is not hidden or asked.
            for keep_running_in_background in [true, false] {
                assert_eq!(close_action(macos, keep_running_in_background, true, false, 3), CloseAction::Close);
            }
        }
        // Only the last window of macOS without a quit keeps the app (the menu bar mode).
        assert_eq!(exit_request(None, true, false), ExitRequest::Stay);
        assert_eq!(exit_request(None, false, false), ExitRequest::LastWindowClosed);
        // Velm running: the first exit is held for velmd's stop, the exit that follows the stop goes on.
        let gate = crate::velm::ExitGate::default();
        assert!(gate.hold(true, Some(0)));
        assert!(!gate.hold(true, Some(0)));
    }

    static QUIT_STEP_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn own_quit_step() -> std::sync::MutexGuard<'static, ()> {
        QUIT_STEP_TESTS.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn an_installer_waits_for_the_end_of_the_quit_and_runs_once() {
        let _own = own_quit_step();
        let life = Life::default();
        assert!(!run_installer(&life));
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ran = std::sync::Arc::clone(&runs);
        life.keep_installer(Box::new(move || {
            ran.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        assert!(life.request_relaunch(vec![]));
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        assert!(run_installer(&life));
        assert!(!run_installer(&life));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        life.keep_installer(Box::new(|| Err("no installer".to_owned())));
        assert!(!run_installer(&life), "the version that is there starts again");
        assert_eq!(life.take_relaunch(), Some(vec![]));
    }

    #[test]
    fn the_relaunch_takes_the_link_of_the_second_launch() {
        let options = deep_links::InviteOptions::default();
        let own = vec!["--flag".to_owned(), "codebot://plugins/old-plugin".to_owned()];
        let second = vec!["--other".to_owned(), "https://codebot.example/plugins/new-plugin".to_owned()];
        assert_eq!(
            relaunch_arguments(&own, &second, &options),
            vec!["--flag".to_owned(), "https://codebot.example/plugins/new-plugin".to_owned()]
        );
        assert_eq!(relaunch_arguments(&own, &[], &options), vec!["--flag".to_owned()]);
        let life = Life::default();
        assert!(life.request_relaunch(vec![]));
        assert!(!life.request_relaunch(vec!["x".into()]), "only the first relaunch counts");
        assert_eq!(life.take_relaunch(), Some(vec![]));
        assert!(life.request_relaunch(vec![codebot_restart_guard::BACKGROUND_ARGUMENT.into(), "--flag".into()]));
        assert_eq!(life.take_relaunch(), Some(vec!["--flag".into()]), "a relaunch is a normal start");
    }

    /// A quit step that hangs does not hold the quit; the deadline can name the step that did not end.
    #[test]
    fn a_hanging_quit_step_is_left_after_its_limit() {
        let _own = own_quit_step();
        let limit = std::time::Duration::from_millis(200);
        assert!(run_quit_step("quick", limit, || {}));
        let started = std::time::Instant::now();
        let (_keep, hold) = std::sync::mpsc::channel::<()>();
        assert!(!run_quit_step("hanging", limit, move || {
            let _ = hold.recv();
        }));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(current_quit_step().map(|(step, _)| step), Some("hanging"));
        quit_step("exit");
        assert_eq!(current_quit_step().map(|(step, _)| step), Some("exit"));
    }

    #[test]
    fn the_electron_rules_are_the_ported_ones() {
        let read = |file: &str| std::fs::read_to_string(format!("{}/../../src/main/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let state = read("main-window-state.ts");
        assert!(state.contains(
            "  if (state.sessionEnding) return \"ignore\";\n  if (state.quitting) return \"relaunch\";\n  if (state.hasMainWindow) return \"present\";\n  return state.started ? \"reopen\" : \"ignore\";"
        ));
        let window = read("main-window.ts");
        assert!(window.contains("        process.platform !== \"darwin\" &&\n        !keepRunningInBackground() &&\n        !isQuitting() &&\n        !closeConfirmed &&\n        workingAgents().length > 0"));
        assert!(window.contains("if ((process.platform === \"darwin\" || keepRunningInBackground()) && !isQuitting()) {"));
        assert!(window.contains("buttons: [translate(\"menu.closeKeepRunning\"), translate(\"menu.quitConfirm\"), translate(\"common.cancel\")],\n        defaultId: 0,\n        cancelId: 2,"));
        assert!(window.contains("buttons: [translate(\"menu.quitConfirm\"), translate(\"common.cancel\")],\n          defaultId: 0,\n          cancelId: 1,"));
        let index = read("index.ts");
        assert!(index.contains("app.on(\"window-all-closed\", () => {\n  if (process.platform !== \"darwin\") app.quit();\n});"));
    }
}
