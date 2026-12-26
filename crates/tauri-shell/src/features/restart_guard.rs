//! "Restart after a crash or freeze": the shell's part of `codebot_restart_guard`. The start reads how the last run
//! ended, starts the watcher, and gives the agent host its tick, which is also the sign of life for the watcher.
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
/// Turns the feature on in a test build, with short times: `tick,frozen,crash,soft` in seconds.
const TEST_TIMES: &str = "CODEBOT_SHELL_TEST_RESTART";
/// A file in the watcher's folder that makes a test app freeze itself.
const TEST_BLOCK: &str = "test-block-runtime";

static FOUND: Mutex<Option<Found>> = Mutex::new(None);
static AFTER_UNCLEAN: AtomicBool = AtomicBool::new(false);

/// The short times of a test. A release never reads them.
fn test_times() -> Option<String> {
    if !shell::TEST_BUILD {
        return None;
    }
    std::env::var(TEST_TIMES).ok().filter(|times| !times.is_empty())
}

/// Only the desktop app that a person installed (macOS for now), and a test that asks for it.
fn on() -> bool {
    codebot_restart_guard::supported() && ((super::packaged() && !shell::test_mode()) || test_times().is_some())
}

/// The watcher process, when the program was started as one. Before anything else of the app.
pub fn run_watcher_if_requested() -> bool {
    #[cfg(unix)]
    return codebot_restart_guard::system::run_if_requested(test_times().as_deref());
    #[cfg(not(unix))]
    false
}

/// Right after the run marker, before the core starts. `unclean`: the last sign of life of a run that ended without a
/// quit.
pub fn read_last_run(user_data: &Path, unclean: Option<u64>) {
    if on() {
        let found = plan::at_start(user_data, unclean, codebot_restart_guard::now_ms());
        AFTER_UNCLEAN.store(unclean.is_some() || found.restarted.is_some(), Ordering::Relaxed);
        *FOUND.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
    }
}

/// After the core started.
pub fn start(handle: &AppHandle) {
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
        loop {
            tokio::time::sleep(TICK_EVERY).await;
            if test_times().is_some() && std::fs::remove_file(&block).is_ok() {
                // The end to end test: every worker of the runtime blocks, while the process lives on.
                for _ in 0..512 {
                    runtime.spawn(async { std::thread::sleep(Duration::from_secs(3600)) });
                }
            }
            services.agents().restart_tick().await;
        }
    });
}

/// Tells the person about a restart that the watcher made, and about the end of the automatic restarts.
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
