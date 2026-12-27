//! Its own thread that asks the core a small question that goes through the core runtime and the agent thread. No
//! answer for a minute: the thread samples are written to the log folder, the connections of other computers close, and
//! after they connect again, each question about agents gets a refusal at once until the core answers.
//! Every five minutes it writes the health record ([`super::health`]).
//! The process of a server on this computer has a watch of its own ([`start_in_server`]).
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use super::{health, low_memory};
use crate::core::Core;

const CHECK_EVERY: Duration = Duration::from_secs(15);
const STEP: Duration = Duration::from_secs(5);
const STEPS: u32 = 12;
const CHECKS_PER_RECORD: u64 = 20;
const CHECKS_PER_MEMORY_READ: u64 = 4;
const PULSE: Duration = Duration::from_secs(5);
const STOOD_STILL: Duration = Duration::from_secs(30);

fn stood_still(pulse_took: Duration) -> Option<u64> {
    (pulse_took >= PULSE + STOOD_STILL).then_some(pulse_took.as_secs())
}

fn pulse() {
    let started = std::thread::Builder::new().name("codebot-pulse".into()).spawn(|| {
        loop {
            let before = Instant::now();
            std::thread::sleep(PULSE);
            if let Some(seconds) = stood_still(before.elapsed()) {
                tracing::warn!(seconds, "The app did not run for a time.");
            }
        }
    });
    if let Err(error) = started {
        tracing::warn!(%error, "The pulse of the app did not start.");
    }
}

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
    let Some(core) = app.try_state::<Arc<Core>>().map(|core| Arc::clone(core.inner())) else { return };
    let app = app.clone();
    let logs = crate::user_data_dir(&app).join("logs").join("main");
    let (pages_app, runtime) = (app.clone(), core.runtime_handle());
    let pages = move || {
        let read = async { tokio::time::timeout(STEP, crate::ws_groups::process_memory::web_processes(&pages_app)).await };
        runtime.block_on(read).ok().flatten().map(|web| web.pages)
    };
    watch(&core, logs, true, pages, move || crate::team_webrtc::page_gone(&app, crate::team_webrtc::LABEL));
}

/// The low memory notice comes from the desktop app only.
pub fn start_in_server(core: &Core, user_data: &Path) {
    let logs = user_data.join("logs").join("main");
    watch(core, logs, false, || None, || codebot_team_webrtc::relay::server_pages().stop_page());
}

fn watch(
    core: &Core,
    logs: PathBuf,
    notices: bool,
    pages: impl Fn() -> Option<HashSet<u32>> + Send + 'static,
    close_links: impl Fn() + Send + 'static,
) {
    pulse();
    let (services, runtime) = (core.app_services(), core.runtime_handle());
    let agents_silent = core.context().map(codebot_core::channels::host::agents_silent_teller);
    let started = std::thread::Builder::new().name("codebot-core-watch".into()).spawn(move || {
        let mut notice = low_memory::Notice::default();
        let tell = |silent: bool| {
            if let Some(agents_silent) = &agents_silent {
                agents_silent(silent);
            }
            close_links();
        };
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
                    let answered = asked.elapsed().as_millis() as u64;
                    let memory = (notices && check % CHECKS_PER_MEMORY_READ == 0)
                        .then(|| runtime.block_on(codebot_os::machine::read_memory()))
                        .flatten();
                    let free = memory
                        .and_then(|memory| low_memory::free_percent(memory.available_bytes, memory.total_bytes));
                    let biggest = free.zip(memory).and_then(|(free, memory)| {
                        let swaps = health::swaps_heavily(memory.total_bytes);
                        if !swaps && !low_memory::is_short(free, false, 0, memory.total_bytes) {
                            return None;
                        }
                        low_memory::biggest(&codebot_os::memory::all_processes())
                            .filter(|(_, bytes)| low_memory::is_short(free, swaps, *bytes, memory.total_bytes))
                            .filter(|_| notice.due(Instant::now()))
                    });
                    if check % CHECKS_PER_RECORD == 0 || biggest.is_some() {
                        let mut line = health::sample(working, answered, codebot_claude::agent::take_longest_hook_ms());
                        merge(&mut line, low_memory::app_memory(pages().as_ref()));
                        line["freeMemoryPercent"] = json!(free);
                        if let Some((program, bytes)) = &biggest {
                            line["biggestProgram"] = json!({ "name": program, "memoryMb": bytes >> 20 });
                        }
                        if let Err(error) = health::write(&logs, &line) {
                            tracing::warn!(%error, "The health record was not written.");
                        }
                    }
                    if let Some((program, bytes)) = biggest {
                        tracing::warn!(program, memory_mb = bytes >> 20, "The computer is almost out of memory.");
                        std::thread::spawn(move || low_memory::show(&program, bytes));
                    }
                    continue;
                }
                Answer::Stopped => return,
                Answer::Late => {}
            }
            tracing::error!("The core gave no answer for 60 seconds.");
            sample_process(std::process::id(), &logs.join("hang-sample.txt"));
            tell(true);
            if answer.recv().is_err() {
                return;
            }
            tracing::warn!("The core answers again.");
            tell(false);
        }
    });
    if let Err(error) = started {
        tracing::warn!(%error, "The watch of the core did not start.");
    }
}

fn merge(line: &mut Value, more: Value) {
    if let (Value::Object(line), Value::Object(more)) = (line, more) {
        line.extend(more);
    }
}

pub fn sample_process(pid: impl ToString, file: &Path) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let written = std::process::Command::new("/usr/bin/sample")
        .arg(pid.to_string())
        .args(["3", "-mayDie", "-file"])
        .arg(file)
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
    fn only_a_long_gap_of_the_pulse_is_told() {
        assert_eq!(stood_still(PULSE + Duration::from_secs(2)), None);
        assert_eq!(stood_still(Duration::from_secs(24_000)), Some(24_000));
    }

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
