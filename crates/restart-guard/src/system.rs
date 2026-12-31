use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sysinfo::{ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

use crate::watch::{Config, Process, Signal, World, watch};
use crate::{WATCHER_FLAG, file, now_ms};

const LOG_LIMIT: u64 = 256 * 1024;

struct Computer {
    data: PathBuf,
    program: PathBuf,
    system: System,
    start: Instant,
    test: bool,
}

impl World for Computer {
    fn awake(&self) -> Duration {
        self.start.elapsed()
    }

    fn wall_ms(&self) -> u64 {
        now_ms()
    }

    fn sleep(&mut self, time: Duration) -> bool {
        std::thread::sleep(time);
        true
    }

    fn own_pid(&self) -> u32 {
        std::process::id()
    }

    fn processes(&mut self) -> Vec<Process> {
        let kind = ProcessRefreshKind::nothing().without_tasks();
        self.system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        self.system
            .processes()
            .iter()
            .filter(|(_, p)| !matches!(p.status(), ProcessStatus::Zombie | ProcessStatus::Dead) && p.thread_kind().is_none())
            .map(|(pid, p)| Process { pid: pid.as_u32(), parent: p.parent().map_or(0, sysinfo::Pid::as_u32), started: p.start_time() })
            .collect()
    }

    #[allow(unsafe_code)]
    fn signal(&mut self, pid: u32, signal: Signal) {
        let signal = match signal {
            Signal::Terminate => libc::SIGTERM,
            Signal::Continue => libc::SIGCONT,
            Signal::Kill => libc::SIGKILL,
        };
        if let Ok(pid) = i32::try_from(pid)
            && pid > 1
        {
            unsafe { libc::kill(pid, signal) };
        }
    }

    fn launch(&mut self) {
        if crate::background_stopped(&self.data) {
            return;
        }
        if cfg!(target_os = "macos") && !self.test && crate::background_enabled(&self.data) && crate::kickstart(crate::BACKGROUND_SERVICE_LABEL) {
            return;
        }
        let user_data = std::env::var_os("CODEBOT_USER_DATA");
        let line = launch_line(cfg!(target_os = "macos"), &self.program, user_data.as_deref());
        // No console flag: this module is not compiled on Windows.
        let mut command = Command::new(&line[0]);
        command.args(&line[1..]).env("CODEBOT_RELAUNCHED", "1").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        match command.spawn() {
            Ok(mut child) => {
                let _ = std::thread::Builder::new().spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(error) => self.log(&format!("the app did not start: {error}")),
        }
    }

    fn free_memory_percent(&mut self) -> Option<u64> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        self.system.refresh_memory();
        let output = Command::new("/usr/bin/vm_stat").stdin(Stdio::null()).output().ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        let memory = codebot_os::machine::darwin_memory(&text, self.system.total_memory())?;
        Some(memory.available_bytes.saturating_mul(100) / memory.total_bytes)
    }

    fn log(&mut self, line: &str) {
        let path = file(&self.data, "watcher.log");
        if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > LOG_LIMIT) {
            let _ = std::fs::rename(&path, path.with_extension("old.log"));
        }
        if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(log, "{} {line}", now_ms());
        }
    }
}

pub fn launch_line(macos: bool, program: &Path, user_data: Option<&std::ffi::OsStr>) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;
    let contents = program.parent().filter(|folder| folder.ends_with("Contents/MacOS"));
    let bundle = contents.and_then(Path::parent).and_then(Path::parent).filter(|b| b.extension().is_some_and(|e| e == "app"));
    let Some(bundle) = bundle.filter(|_| macos) else { return vec![program.into()] };
    let mut line: Vec<OsString> = ["/usr/bin/open", "-n", "-a"].into_iter().map(OsString::from).collect();
    line.push(bundle.into());
    line.push("--env".into());
    line.push("CODEBOT_RELAUNCHED=1".into());
    if let Some(dir) = user_data.filter(|dir| !dir.is_empty()) {
        let mut value = OsString::from("CODEBOT_USER_DATA=");
        value.push(dir);
        line.push("--env".into());
        line.push(value);
    }
    line
}

fn times(text: &str) -> Option<Config> {
    let mut parts = text.split(',').map(|part| part.parse::<u64>().ok().map(Duration::from_secs));
    let tick = parts.next()??;
    let frozen = parts.next()??;
    Some(Config {
        tick,
        frozen_after: frozen,
        frozen_after_background: frozen,
        frozen_after_low_memory: frozen,
        crash_wait: parts.next()??,
        start_wait: Duration::from_secs(30),
        soft_wait: parts.next()??,
        ..Config::default()
    })
}

#[allow(unsafe_code)]
pub fn run_if_requested(test_times: Option<&str>) -> bool {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().is_none_or(|first| first != WATCHER_FLAG) {
        return false;
    }
    let (Some(data), Ok(program)) = (arguments.next().map(PathBuf::from), std::env::current_exe()) else { return true };
    for handle in 3..4096 {
        unsafe { libc::close(handle) };
    }
    let Some(_lock) = crate::app::watcher_lock(&data) else { return true };
    let config = test_times.and_then(times).unwrap_or_default();
    let mut computer = Computer { data: data.clone(), program, system: System::new(), start: Instant::now(), test: test_times.is_some() };
    computer.log("watching");
    let end = watch(&data, config, &mut computer);
    computer.log(&format!("the watcher ends: {end:?}"));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn the_free_memory_of_this_mac_is_read() {
        let mut computer = Computer { data: PathBuf::new(), program: PathBuf::new(), system: System::new(), start: Instant::now(), test: true };
        let free = computer.free_memory_percent().expect("vm_stat");
        assert!(free <= 100, "{free}");
    }

    #[test]
    fn a_bundle_starts_through_launch_services_and_a_test_has_short_times() {
        let program = Path::new("/Applications/CodeBot.app/Contents/MacOS/codebot-tauri-shell");
        let line = launch_line(true, program, Some("/data".as_ref()));
        assert_eq!(
            line,
            ["/usr/bin/open", "-n", "-a", "/Applications/CodeBot.app", "--env", "CODEBOT_RELAUNCHED=1", "--env", "CODEBOT_USER_DATA=/data"]
        );
        assert_eq!(launch_line(true, Path::new("/t/debug/x"), None), ["/t/debug/x"]);
        assert_eq!(times("1,20,3,2").unwrap().frozen_after, Duration::from_secs(20));
        assert!(times("1,20").is_none());
    }
}
