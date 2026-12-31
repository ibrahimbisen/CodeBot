use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codebot_restart_guard::plan::{self, Found, Reason};
use codebot_restart_guard::{app, watch};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::MessageDialogKind;

use super::{lifecycle, text};
use crate::core::Core;
use crate::shell;

const TICK_EVERY: Duration = Duration::from_secs(5);
const TEST_TIMES: &str = "CODEBOT_SHELL_TEST_RESTART";
const TEST_BLOCK: &str = "test-block-runtime";

static FOUND: Mutex<Option<Found>> = Mutex::new(None);
static AFTER_UNCLEAN: AtomicBool = AtomicBool::new(false);

fn test_times() -> Option<String> {
    if !shell::TEST_BUILD {
        return None;
    }
    std::env::var(TEST_TIMES).ok().filter(|times| !times.is_empty())
}

fn on() -> bool {
    codebot_restart_guard::supported() && ((super::packaged() && !shell::test_mode()) || test_times().is_some())
}

pub fn run_watcher_if_requested() -> bool {
    #[cfg(unix)]
    return codebot_restart_guard::system::run_if_requested(test_times().as_deref());
    #[cfg(not(unix))]
    false
}

pub fn read_last_run(user_data: &Path, unclean: Option<u64>) {
    if on() {
        let found = plan::at_start(user_data, unclean, codebot_restart_guard::now_ms());
        AFTER_UNCLEAN.store(unclean.is_some() || found.restarted.is_some(), Ordering::Relaxed);
        *FOUND.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn let_windows_start_it_again_after_a_crash(user_data: &Path) {
    use windows::Win32::System::Recovery::{
        REGISTER_APPLICATION_RESTART_FLAGS, RESTART_NO_HANG, RESTART_NO_PATCH, RESTART_NO_REBOOT,
        RegisterApplicationRestart,
    };
    if !super::packaged() || shell::test_mode() || !codebot_restart_guard::enabled(user_data) {
        return;
    }
    let only_crashes =
        REGISTER_APPLICATION_RESTART_FLAGS(RESTART_NO_HANG.0 | RESTART_NO_PATCH.0 | RESTART_NO_REBOOT.0);
    if let Err(error) = unsafe { RegisterApplicationRestart(windows::core::PCWSTR::null(), only_crashes) } {
        tracing::warn!(%error, "Windows will not start CodeBot again after a crash.");
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn quitting() {
    let _ = unsafe { windows::Win32::System::Recovery::UnregisterApplicationRestart() };
}

#[cfg(not(windows))]
pub fn quitting() {}

#[cfg(windows)]
pub fn keeps_running(handle: &AppHandle) {
    let_windows_start_it_again_after_a_crash(&crate::user_data_dir(handle));
}

#[cfg(not(windows))]
pub fn keeps_running(_handle: &AppHandle) {}

pub fn start(handle: &AppHandle) {
    #[cfg(windows)]
    let_windows_start_it_again_after_a_crash(&crate::user_data_dir(handle));
    if !on() {
        return;
    }
    let Some(core) = handle.try_state::<Arc<Core>>().map(|core| Arc::clone(core.inner())) else { return };
    let user_data = crate::user_data_dir(handle);
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            tracing::warn!(%error, "The restart watcher did not start: the program of the app is unknown.");
            return;
        }
    };
    app::activate(&user_data, &program, AFTER_UNCLEAN.load(Ordering::Relaxed));
    tell(handle, &user_data);
    let services = core.app_services();
    let runtime = core.runtime_handle();
    let block = codebot_restart_guard::folder(&user_data).join(TEST_BLOCK);
    core.runtime_handle().spawn(async move {
        let mut work = None;
        loop {
            tokio::time::sleep(TICK_EVERY).await;
            if test_times().is_some() && std::fs::remove_file(&block).is_ok() {
                for _ in 0..512 {
                    runtime.spawn(async { std::thread::sleep(Duration::from_secs(3600)) });
                }
            }
            let agents = services.agents();
            agents.restart_beat().await;
            start_when_done(&mut work, async move {
                agents.restart_tick().await;
            });
        }
    });
}

fn start_when_done(running: &mut Option<tokio::task::JoinHandle<()>>, work: impl Future<Output = ()> + Send + 'static) {
    if running.as_ref().is_none_or(tokio::task::JoinHandle::is_finished) {
        *running = Some(tokio::spawn(work));
    }
}

fn tell(handle: &AppHandle, user_data: &Path) {
    let found = FOUND.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(Found { restarted: Some(reason), agents }) = found {
        tracing::warn!(?reason, agents, "CodeBot was restarted by its watcher.");
        let request = codebot_os::notify::NotificationRequest {
            title: text::RESTARTED_TITLE.to_owned(),
            body: text::restarted_body(reason == Reason::Froze, agents),
            silent: false,
        };
        std::thread::spawn(move || {
            if let Err(error) = codebot_os::notify::show(&request) {
                tracing::warn!(%error, "The notification of the restart was not shown.");
            }
        });
    }
    let mut history = watch::history(user_data);
    if history.gave_up {
        history.gave_up = false;
        watch::save_history(user_data, &history);
        tracing::warn!("The automatic restart stopped after too many restarts.");
        lifecycle::ask(
            handle,
            MessageDialogKind::Warning,
            None,
            text::RESTART_GAVE_UP_TITLE,
            text::RESTART_GAVE_UP_BODY,
            &["OK"],
            0,
            |_| {},
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn slow_work_does_not_hold_the_beat_and_runs_once_at_a_time() {
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let mut running = None;
        start_when_done(&mut running, async move {
            let _ = wait.await;
        });
        let second = Arc::new(AtomicBool::new(false));
        let ran = Arc::clone(&second);
        start_when_done(&mut running, async move { ran.store(true, Ordering::SeqCst) });
        tokio::task::yield_now().await;
        assert!(!second.load(Ordering::SeqCst), "no second send beside the first one");
        let _ = release.send(());
        if let Some(first) = running.take() {
            first.await.unwrap();
        }
    }
}
