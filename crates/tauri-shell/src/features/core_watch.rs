//! Its own thread that asks the core a small question that goes through the core runtime and the agent thread. No
//! answer for a minute: the thread samples are written to the log folder and the connections of other computers close.
//! Every five minutes it writes the health record ([`super::health`]).
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use super::health;

const CHECK_EVERY: Duration = Duration::from_secs(15);
const STEP: Duration = Duration::from_secs(5);
const STEPS: u32 = 12;
const CHECKS_PER_RECORD: u64 = 20;

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Came(usize),
    Late,
    Stopped,
}

fn wait(answer: &Receiver<usize>, step: Duration, steps: u32) -> Answer {
    for _ in 0..steps {
        match answer.recv_timeout(step) {
            Ok(working) => return Answer::Came(working),
            Err(RecvTimeoutError::Disconnected) => return Answer::Stopped,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    Answer::Late
}

pub fn start(app: &AppHandle) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>().map(|core| Arc::clone(core.inner())) else { return };
    let (services, runtime) = (core.app_services(), core.runtime_handle());
    let logs = crate::user_data_dir(app).join("logs").join("main");
    let app = app.clone();
    let started = std::thread::Builder::new().name("codebot-core-watch".into()).spawn(move || {
        for check in 0_u64.. {
            std::thread::sleep(CHECK_EVERY);
            let asked = Instant::now();
            let (sender, answer) = std::sync::mpsc::channel();
            let services = services.clone();
            runtime.spawn(async move {
                let _ = sender.send(services.agents().working_agents().await.len());
            });
            match wait(&answer, STEP, STEPS) {
                Answer::Came(working) => {
                    if check % CHECKS_PER_RECORD == 0 {
                        let answered = asked.elapsed().as_millis() as u64;
                        let line = health::sample(working, answered, codebot_claude::agent::take_longest_hook_ms());
                        if let Err(error) = health::write(&logs, &line) {
                            tracing::warn!(%error, "The health record was not written.");
                        }
                    }
                    continue;
                }
                Answer::Stopped => return,
                Answer::Late => {}
            }
            tracing::error!("The core gave no answer for 60 seconds.");
            sample(&logs);
            crate::team_webrtc::page_gone(&app);
            if answer.recv().is_err() {
                return;
            }
            tracing::warn!("The core answers again.");
        }
    });
    if let Err(error) = started {
        tracing::warn!(%error, "The watch of the core did not start.");
    }
}

fn sample(logs: &Path) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let file: PathBuf = logs.join("hang-sample.txt");
    let written = std::process::Command::new("/usr/bin/sample")
        .arg(std::process::id().to_string())
        .args(["3", "-mayDie", "-file"])
        .arg(&file)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match written {
        Ok(status) if status.success() => tracing::error!(file = %file.display(), "A sample of all threads was written."),
        Ok(status) => tracing::warn!(%status, "The sample of the threads was not written."),
        Err(error) => tracing::warn!(%error, "The sample of the threads was not written."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_core_is_late_and_an_answer_or_a_stop_is_seen() {
        let step = Duration::from_millis(5);
        let (sender, answer) = std::sync::mpsc::channel();
        assert_eq!(wait(&answer, step, 3), Answer::Late);
        sender.send(2).unwrap();
        assert_eq!(wait(&answer, step, 3), Answer::Came(2));
        drop(sender);
        assert_eq!(wait(&answer, step, 3), Answer::Stopped);
    }
}
