use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codebot_restart_guard::{BACKGROUND_ARGUMENT, BACKGROUND_SERVICE_LABEL, background_enabled};
use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::shell;

pub const TEST_LABEL_ENV: &str = "CODEBOT_SHELL_TEST_BACKGROUND";
const STOPPED_FILE: &str = "stopped";
const SESSION_END_FILE: &str = "session-end";
const TAKEOVERS_FILE: &str = "takeovers.json";
const REGISTERED_FILE: &str = "registered";
const TEST_SERVICE_FILE: &str = "test-service.json";
const LOG_FILE: &str = "background.log";
const LOG_LIMIT: u64 = 128 * 1024;
const WAIT_STEP: Duration = Duration::from_secs(1);
const TAKEOVER_WINDOW_MS: u64 = 10 * 60 * 1000;
const TAKEOVER_LIMIT: usize = 5;
const LOCK_FAILURES: u32 = 3;
const TAKEOVER_DELAY: Duration = Duration::from_secs(5);
const SECOND_QUIT_WINDOW: Duration = Duration::from_secs(60);
pub const EXIT_STAY_STOPPED: i32 = 0;
pub const EXIT_START_AGAIN: i32 = 75;
pub const NEEDS_APPROVAL: &str =
    "Allow CodeBot in System Settings > General > Login Items, then turn this setting on again.";

static HIDDEN: AtomicBool = AtomicBool::new(false);
static SESSION_ENDS: AtomicBool = AtomicBool::new(false);
static ASKED_TO_QUIT: Mutex<Option<Instant>> = Mutex::new(None);

pub fn folder(data: &Path) -> PathBuf {
    data.join("background")
}

pub fn requested() -> bool {
    std::env::args_os().skip(1).any(|argument| argument == BACKGROUND_ARGUMENT)
}

pub fn hidden() -> bool {
    HIDDEN.load(Ordering::SeqCst)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NotRegistered,
    Enabled,
    NeedsApproval,
}

pub trait ServiceManager: Send + Sync {
    fn state(&self) -> Result<State, String>;
    fn register(&self) -> Result<(), String>;
    fn unregister(&self) -> Result<(), String>;
    fn start(&self) -> Result<(), String>;
}

pub struct FileService {
    path: PathBuf,
    label: String,
}

impl FileService {
    pub fn new(data: &Path, label: String) -> Self {
        Self { path: folder(data).join(TEST_SERVICE_FILE), label }
    }

    fn read(&self) -> Value {
        std::fs::read(&self.path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or(Value::Null)
    }

    fn save(&self, registered: bool, starts: u64) -> Result<(), String> {
        let refused = self.read()["refused"] == true;
        let value = serde_json::json!({ "label": self.label, "registered": registered, "starts": starts, "refused": refused });
        crate::prefs::write_json_atomically(&self.path, &value).map_err(|error| error.to_string())
    }

    fn starts(&self) -> u64 {
        self.read()["starts"].as_u64().unwrap_or(0)
    }
}

impl ServiceManager for FileService {
    fn state(&self) -> Result<State, String> {
        let value = self.read();
        Ok(if value["refused"] == true {
            State::NeedsApproval
        } else if value["registered"] == true {
            State::Enabled
        } else {
            State::NotRegistered
        })
    }

    fn register(&self) -> Result<(), String> {
        self.save(true, self.starts() + 1)
    }

    fn unregister(&self) -> Result<(), String> {
        self.save(false, self.starts())
    }

    fn start(&self) -> Result<(), String> {
        self.save(true, self.starts() + 1)
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::msg_send;
    use objc2_foundation::NSString;

    use super::{BACKGROUND_SERVICE_LABEL, ServiceManager, State};

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}

    pub struct LaunchAgent;

    fn service() -> Result<Retained<AnyObject>, String> {
        let class = AnyClass::get(c"SMAppService").ok_or("This setting needs macOS 13 or later.")?;
        let name = NSString::from_str(&format!("{BACKGROUND_SERVICE_LABEL}.plist"));
        let service: Option<Retained<AnyObject>> = unsafe { msg_send![class, agentServiceWithPlistName: &*name] };
        service.ok_or_else(|| "The background service is not available.".into())
    }

    fn failure(error: *mut AnyObject) -> String {
        if error.is_null() {
            return "macOS did not change the background service.".into();
        }
        let text: Option<Retained<NSString>> = unsafe { msg_send![error, localizedDescription] };
        text.map_or_else(|| "macOS did not change the background service.".into(), |text| text.to_string())
    }

    impl ServiceManager for LaunchAgent {
        fn state(&self) -> Result<State, String> {
            let service = service()?;
            let status: isize = unsafe { msg_send![&*service, status] };
            Ok(match status {
                1 => State::Enabled,
                2 => State::NeedsApproval,
                _ => State::NotRegistered,
            })
        }

        fn register(&self) -> Result<(), String> {
            let service = service()?;
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let done: Bool = unsafe { msg_send![&*service, registerAndReturnError: &mut error] };
            if done.as_bool() { Ok(()) } else { Err(failure(error)) }
        }

        fn unregister(&self) -> Result<(), String> {
            let service = service()?;
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let done: Bool = unsafe { msg_send![&*service, unregisterAndReturnError: &mut error] };
            if done.as_bool() { Ok(()) } else { Err(failure(error)) }
        }

        fn start(&self) -> Result<(), String> {
            if codebot_restart_guard::kickstart(BACKGROUND_SERVICE_LABEL) {
                Ok(())
            } else {
                Err("macOS did not start the background service.".into())
            }
        }
    }
}

fn test_label() -> Option<String> {
    if !shell::TEST_BUILD {
        return None;
    }
    std::env::var(TEST_LABEL_ENV).ok().filter(|label| !label.is_empty())
}

pub fn service(data: &Path) -> Option<Box<dyn ServiceManager>> {
    if let Some(label) = test_label() {
        return Some(Box::new(FileService::new(data, label)));
    }
    #[cfg(target_os = "macos")]
    if super::packaged() && !shell::test_mode() {
        return Some(Box::new(macos::LaunchAgent));
    }
    None
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

fn log(data: &Path, line: &str) {
    use std::io::Write as _;
    tracing::info!("background: {line}");
    let path = folder(data).join(LOG_FILE);
    let _ = std::fs::create_dir_all(folder(data));
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > LOG_LIMIT) {
        let _ = std::fs::rename(&path, path.with_extension("old.log"));
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{} {} {line}", now_ms(), std::process::id());
    }
}

fn program_identity() -> Option<(u64, u64, Option<SystemTime>)> {
    let meta = std::fs::metadata(std::env::current_exe().ok()?).ok()?;
    #[cfg(unix)]
    let number = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let number = 0;
    Some((number, meta.len(), meta.modified().ok()))
}

fn number_in(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn write_mark(data: &Path, name: &str, value: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(folder(data))?;
    crate::prefs::write_atomically(&folder(data).join(name), value.as_bytes())
}

pub fn takeovers_within(old: &[u64], now: u64) -> Option<Vec<u64>> {
    let mut recent: Vec<u64> = old.iter().copied().filter(|at| now.saturating_sub(*at) < TAKEOVER_WINDOW_MS).collect();
    if recent.len() >= TAKEOVER_LIMIT {
        return None;
    }
    recent.push(now);
    Some(recent)
}

fn count_takeover(data: &Path) -> bool {
    let path = folder(data).join(TAKEOVERS_FILE);
    let old: Vec<u64> = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let Some(recent) = takeovers_within(&old, now_ms()) else { return false };
    let _ = std::fs::create_dir_all(folder(data));
    let _ = crate::prefs::write_json_atomically(&path, &serde_json::json!(recent));
    true
}

pub enum Standby {
    Run(File),
    End(i32),
}

fn end_reason(data: &Path, since: u64, waited: bool) -> Option<(&'static str, i32)> {
    if !background_enabled(data) {
        return Some(("the setting is off", EXIT_STAY_STOPPED));
    }
    if folder(data).join(STOPPED_FILE).exists() {
        return Some(("CodeBot was quit completely; it stays stopped", EXIT_STAY_STOPPED));
    }
    let session_ended = number_in(&folder(data).join(SESSION_END_FILE)).is_some_and(|at| at >= since);
    (waited && session_ended).then_some(("the user signs out or the computer shuts down", EXIT_STAY_STOPPED))
}

pub fn standby(data: &Path) -> Standby {
    let program = program_identity();
    let since = now_ms();
    let mut waited = false;
    let mut delayed = false;
    let mut failures = 0;
    loop {
        if let Some((reason, code)) = end_reason(data, since, waited) {
            if !background_enabled(data)
                && let Some(service) = service(data)
            {
                let _ = std::fs::remove_file(folder(data).join(REGISTERED_FILE));
                let _ = service.unregister();
            }
            log(data, reason);
            return Standby::End(code);
        }
        if program_identity() != program {
            log(data, "the program changed");
            return Standby::End(EXIT_START_AGAIN);
        }
        if codebot_migrate::engine::app_is_running(data) {
            if !waited {
                log(data, "another CodeBot runs; this one waits");
            }
            waited = true;
            delayed = false;
        } else if waited && !delayed {
            delayed = true;
            std::thread::sleep(TAKEOVER_DELAY);
            continue;
        } else {
            match codebot_migrate::engine::hold_app_lock(data) {
                Ok(lock) => {
                    if let Some((reason, code)) = end_reason(data, since, waited) {
                        log(data, reason);
                        return Standby::End(code);
                    }
                    if !count_takeover(data) {
                        log(data, "too many starts in 10 minutes; CodeBot stays stopped");
                        return Standby::End(EXIT_STAY_STOPPED);
                    }
                    log(data, if waited { "the other CodeBot ended; this one takes over" } else { "starts" });
                    HIDDEN.store(true, Ordering::SeqCst);
                    return Standby::Run(lock);
                }
                Err(why) if !codebot_migrate::engine::app_is_running(data) => {
                    failures += 1;
                    if failures >= LOCK_FAILURES {
                        log(data, &format!("the data folder has no lock: {why}"));
                        return Standby::End(EXIT_START_AGAIN);
                    }
                }
                Err(_) => {}
            }
        }
        std::thread::sleep(WAIT_STEP);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemQuit {
    SessionEnds,
    Dock,
    Person,
    Program,
}

pub fn system_quit(has_reason: bool, sender: Option<&str>) -> SystemQuit {
    match sender {
        _ if has_reason => SystemQuit::SessionEnds,
        Some("com.apple.loginwindow") => SystemQuit::SessionEnds,
        Some("com.apple.dock") => SystemQuit::Dock,
        _ => SystemQuit::Person,
    }
}

pub fn keeps_running_after(quit: SystemQuit, asked_again: bool) -> bool {
    quit == SystemQuit::Dock || (quit == SystemQuit::Person && !asked_again)
}

pub fn refuse_quit(app: &AppHandle, quit: SystemQuit) -> bool {
    if quit == SystemQuit::SessionEnds {
        SESSION_ENDS.store(true, Ordering::SeqCst);
        return false;
    }
    if !super::background_engine_on(app) {
        return false;
    }
    let mut asked = ASKED_TO_QUIT.lock().unwrap_or_else(PoisonError::into_inner);
    let again = asked.is_some_and(|at| at.elapsed() < SECOND_QUIT_WINDOW);
    if quit == SystemQuit::Person {
        *asked = Some(Instant::now());
    }
    let refused = keeps_running_after(quit, again);
    if refused {
        tracing::info!("a quit request closed the windows; CodeBot keeps running in the background");
        hide_all(app);
    }
    refused
}

pub struct Background {
    data: PathBuf,
    service: Box<dyn ServiceManager>,
    started_by_service: bool,
}

impl Background {
    pub fn new(data: &Path, service: Box<dyn ServiceManager>) -> Self {
        Self { data: data.to_path_buf(), service, started_by_service: requested() }
    }

    pub fn available(&self) -> bool {
        self.service.state().is_ok()
    }

    pub fn allowed(&self) -> bool {
        !matches!(self.service.state(), Ok(State::NeedsApproval))
    }

    pub fn turn_on(&self) -> Result<(), String> {
        let _ = std::fs::remove_file(folder(&self.data).join(STOPPED_FILE));
        write_mark(&self.data, REGISTERED_FILE, "1").map_err(|error| error.to_string())?;
        if self.service.state()? != State::Enabled {
            self.service.register().map_err(|error| if self.allowed() { error } else { NEEDS_APPROVAL.into() })?;
        }
        if !self.allowed() {
            return Err(NEEDS_APPROVAL.into());
        }
        if !self.started_by_service
            && let Err(error) = self.service.start()
        {
            tracing::warn!(%error, "the background service waits for the next sign-in");
        }
        Ok(())
    }

    pub fn turn_off(&self) {
        let _ = std::fs::remove_file(folder(&self.data).join(STOPPED_FILE));
        if !self.started_by_service {
            self.remove();
        }
    }

    pub fn forget_takeovers(&self) {
        let _ = std::fs::remove_file(folder(&self.data).join(TAKEOVERS_FILE));
    }

    fn remove(&self) {
        if !folder(&self.data).join(REGISTERED_FILE).exists() {
            return;
        }
        match self.service.unregister() {
            Ok(()) => {
                let _ = std::fs::remove_file(folder(&self.data).join(REGISTERED_FILE));
            }
            Err(error) => tracing::warn!(%error, "the background service was not removed"),
        }
    }

    pub fn at_start(&self, enabled: bool) {
        if !enabled {
            if !self.started_by_service {
                self.remove();
            }
            return;
        }
        if !self.started_by_service {
            self.forget_takeovers();
        }
        if !self.allowed() {
            tracing::warn!("CodeBot is turned off in System Settings > General > Login Items");
            return;
        }
        if let Err(error) = self.turn_on() {
            tracing::warn!(%error, "CodeBot does not run in the background");
        }
    }

    pub fn at_exit(&self, enabled: bool) -> Option<i32> {
        if !enabled {
            self.remove();
            return None;
        }
        if SESSION_ENDS.load(Ordering::SeqCst) {
            if let Err(error) = write_mark(&self.data, SESSION_END_FILE, &now_ms().to_string()) {
                tracing::warn!(%error, "the end of the session was not marked");
            }
            return None;
        }
        let stopped = folder(&self.data).join(STOPPED_FILE).exists();
        (self.started_by_service && !stopped).then_some(EXIT_START_AGAIN)
    }

    pub fn stay_stopped(&self) {
        if let Err(error) = write_mark(&self.data, STOPPED_FILE, "1") {
            tracing::warn!(%error, "the stop was not saved; the background service is removed until the next start");
            let _ = self.service.unregister();
        }
    }
}

pub fn shown(app: &AppHandle) {
    if !HIDDEN.swap(false, Ordering::SeqCst) {
        return;
    }
    tracing::info!("the window is opened from the background");
    #[cfg(target_os = "macos")]
    if !shell::test_mode() {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
        let _ = app.set_dock_visibility(true);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

fn closes_with_the_windows(label: &str) -> bool {
    shell::is_app_window(label) || label.starts_with(shell::PAGE_WINDOW_PREFIX) || label == crate::browser::WINDOW_LABEL
}

#[cfg(unix)]
pub fn show_full_program_path() {
    use std::os::unix::process::CommandExt as _;
    let Ok(program) = std::env::current_exe() else { return };
    let mut arguments = std::env::args_os();
    if arguments.next().is_none_or(|first| Path::new(&first).is_absolute()) {
        return;
    }
    // No console flag: `exec` exists on macOS and Linux only.
    let error = std::process::Command::new(program).args(arguments).exec();
    tracing::warn!(%error, "the program keeps its short name in the process list");
}

pub fn hide_all(app: &AppHandle) {
    for (label, window) in app.webview_windows() {
        if label == shell::MAIN_LABEL {
            let _ = window.hide();
        } else if closes_with_the_windows(&label) {
            let _ = window.close();
        }
    }
    HIDDEN.store(true, Ordering::SeqCst);
    tracing::info!("the windows are closed; CodeBot runs in the background");
    #[cfg(target_os = "macos")]
    if !shell::test_mode() {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
        let _ = app.set_dock_visibility(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by_service(data: &Path) -> Background {
        Background { started_by_service: true, ..Background::new(data, Box::new(FileService::new(data, "test".into()))) }
    }

    #[test]
    fn a_start_by_the_service_keeps_the_count_of_takeovers() {
        let data = tempfile::tempdir().unwrap();
        assert!(count_takeover(data.path()));
        by_service(data.path()).at_start(true);
        assert!(folder(data.path()).join(TAKEOVERS_FILE).exists(), "else a crash after the start loops for ever");
        Background::new(data.path(), Box::new(FileService::new(data.path(), "test".into()))).at_start(true);
        assert!(!folder(data.path()).join(TAKEOVERS_FILE).exists(), "an open by the user starts a new count");
    }

    #[test]
    fn the_dock_never_ends_it_and_a_session_end_always_does() {
        let dock = system_quit(false, Some("com.apple.dock"));
        assert!(keeps_running_after(dock, false) && keeps_running_after(dock, true));
        for ending in [system_quit(true, None), system_quit(true, Some("com.apple.dock")), system_quit(false, Some("com.apple.loginwindow"))] {
            assert!(!keeps_running_after(ending, false), "{ending:?}");
        }
        let other = system_quit(false, None);
        assert!(keeps_running_after(other, false) && !keeps_running_after(other, true));
    }
}
