use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::{WATCHER_FLAG, file, now_ms, read, replace};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Heartbeat {
    pub pid: u32,
    pub process_started: u64,
    pub beat: u64,
    pub at: u64,
    #[serde(default)]
    pub after_unclean: bool,
}

pub fn heartbeat(data: &Path) -> Option<Heartbeat> {
    read(&file(data, "heartbeat.json"))
}

pub fn save_heartbeat(data: &Path, heartbeat: &Heartbeat) -> std::io::Result<()> {
    replace(&file(data, "heartbeat.json"), heartbeat, false)
}

struct App {
    data: PathBuf,
    program: PathBuf,
    heartbeat: Heartbeat,
}

static APP: Mutex<Option<App>> = Mutex::new(None);

fn process_started(pid: u32) -> u64 {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::Some(&[pid]), true, sysinfo::ProcessRefreshKind::nothing());
    system.process(pid).map_or(0, sysinfo::Process::start_time)
}

pub fn activate(data: &Path, program: &Path, after_unclean: bool) {
    let pid = std::process::id();
    let heartbeat = Heartbeat { pid, process_started: process_started(pid), beat: 0, at: now_ms(), after_unclean };
    let app = App { data: data.to_path_buf(), program: program.to_path_buf(), heartbeat };
    let _ = save_heartbeat(data, &app.heartbeat);
    ensure_watcher(&app);
    *APP.lock().unwrap_or_else(|e| e.into_inner()) = Some(app);
}

pub fn beat(data: &Path) {
    let mut app = APP.lock().unwrap_or_else(|e| e.into_inner());
    let Some(app) = app.as_mut().filter(|app| app.data == data) else { return };
    app.heartbeat.beat += 1;
    app.heartbeat.at = now_ms();
    let _ = save_heartbeat(data, &app.heartbeat);
    ensure_watcher(app);
}

pub fn setting_changed() {
    if let Some(app) = APP.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        ensure_watcher(app);
    }
}

pub fn watcher_lock(data: &Path) -> Option<std::fs::File> {
    let _ = std::fs::create_dir_all(crate::folder(data));
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(file(data, "watcher.lock")).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn ensure_watcher(app: &App) {
    if !crate::enabled(&app.data) || watcher_lock(&app.data).is_none() {
        return;
    }
    // No console flag: the watcher runs on macOS only (`supported`).
    let mut command = Command::new(&app.program);
    command.arg(WATCHER_FLAG).arg(&app.data).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    if let Ok(mut child) = command.spawn() {
        let _ = std::thread::Builder::new().name("codebot-restart-watcher-wait".into()).spawn(move || {
            let _ = child.wait();
        });
    }
}
