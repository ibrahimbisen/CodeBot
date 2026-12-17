//! The move of an installed `OpenBot Code.app` to `CodeBot.app` (macOS).
//!
//! The visible name is "CodeBot" (decision D18, changed by the user on 2026-12-15). The bundle of earlier releases is
//! `OpenBot Code.app`, and the updater (`tauri-plugin-updater`, and Squirrel.Mac of the Electron app) replaces the
//! files at the path of the running app: after an update the new version still runs from `OpenBot Code.app`, and
//! Finder and System Settings show that file name. At its start the new version gives its bundle the new name, then
//! runs again from the new path (`exec`, the same process). The bundle identifier `app.codebot.desktop` does not
//! change, so the macOS permissions, the Keychain items and the data folder stay the same. Dock items follow the
//! renamed bundle.
//!
//! The rename does not occur when:
//! - the app is not a packaged release, or runs in test mode;
//! - the bundle has a different name, or a `CodeBot.app` is already beside it;
//! - another process runs from the bundle (a running copy of the app). A process that started this one (the restart
//!   after an update) gets some seconds to end first;
//! - the folder cannot be changed (a disk image, App Translocation, no permission). The app then runs from the old
//!   path, as before.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The bundle name of the releases before the rename.
pub const FORMER_BUNDLE_NAME: &str = "OpenBot Code.app";
/// The bundle name of this release (`productName` of `tauri.release.conf.json`).
pub const BUNDLE_NAME: &str = "CodeBot.app";
/// Set for the process that runs again after the rename: the former bundle path (for the log).
const RENAMED_FROM_ENV: &str = "CODEBOT_BUNDLE_RENAMED_FROM";
/// How long the start waits for the process that started it (the old version after an update) to end.
const PARENT_EXIT_WAIT: Duration = Duration::from_secs(20);

/// A rename: the bundle, its new path, and the executable in the new bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub bundle: PathBuf,
    pub target: PathBuf,
    pub executable: PathBuf,
}

/// The rename of the bundle that holds `executable` (`<bundle>/Contents/MacOS/<name>`), when the bundle has the former
/// name.
pub fn plan(executable: &Path) -> Option<Plan> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    if macos.file_name()? != "MacOS" || contents.file_name()? != "Contents" {
        return None;
    }
    if bundle.file_name()? != FORMER_BUNDLE_NAME {
        return None;
    }
    let target = bundle.with_file_name(BUNDLE_NAME);
    let executable = target.join("Contents").join("MacOS").join(executable.file_name()?);
    Some(Plan { bundle: bundle.to_path_buf(), target, executable })
}

/// One line of `ps -ax -o pid=,ppid=,comm=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub ppid: u32,
    pub command: String,
}

/// The lines of `ps -ax -o pid=,ppid=,comm=`.
pub fn parse_processes(output: &str) -> Vec<Process> {
    output
        .lines()
        .filter_map(|line| {
            let mut rest = line.trim_start();
            let mut number = || {
                let (value, after) = rest.split_once(char::is_whitespace)?;
                rest = after.trim_start();
                value.parse::<u32>().ok()
            };
            let pid = number()?;
            let ppid = number()?;
            let command = rest.trim_end();
            (!command.is_empty()).then(|| Process { pid, ppid, command: command.to_owned() })
        })
        .collect()
}

/// What the start does with the other processes that run from the bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Others {
    /// None: rename now.
    None,
    /// The process that started this one runs from the bundle (the restart after an update): wait for them to end.
    Wait,
    /// A running copy of the app: no rename this time.
    Running,
}

/// The other processes from `bundle` (not this one).
pub fn others(processes: &[Process], bundle: &Path, own_pid: u32) -> Others {
    let prefix = format!("{}/", bundle.display());
    let from_bundle: Vec<&Process> =
        processes.iter().filter(|process| process.pid != own_pid && process.command.starts_with(&prefix)).collect();
    if from_bundle.is_empty() {
        return Others::None;
    }
    let parent = processes.iter().find(|process| process.pid == own_pid).map(|process| process.ppid);
    if parent.is_some_and(|parent| from_bundle.iter().any(|process| process.pid == parent)) {
        Others::Wait
    } else {
        Others::Running
    }
}

fn list_processes() -> Option<Vec<Process>> {
    let output = std::process::Command::new("/bin/ps").args(["-ax", "-o", "pid=,ppid=,comm="]).output().ok()?;
    output.status.success().then(|| parse_processes(&String::from_utf8_lossy(&output.stdout)))
}

/// Renames the bundle `OpenBot Code.app` to `CodeBot.app` and runs this executable again from there. Call in `main`
/// before the app starts (no windows, no lock, no data folder, no threads), and not in the child processes that the
/// app starts from its own executable. Returns the note for the log of this start; it returns only when the app goes
/// on from the path it has now.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn move_to_new_name() -> Option<String> {
    if let Some(from) = std::env::var_os(RENAMED_FROM_ENV) {
        // SAFETY: `main` calls this while the process has one thread.
        unsafe { std::env::remove_var(RENAMED_FROM_ENV) };
        return Some(format!("The app moved from {} to {BUNDLE_NAME}.", PathBuf::from(from).display()));
    }
    if !crate::features::packaged() || crate::shell::test_mode() {
        return None;
    }
    let executable = std::env::current_exe().ok()?;
    let plan = plan(&executable)?;
    if std::fs::symlink_metadata(&plan.target).is_ok() {
        return Some(format!("The app stays at {}: {} is already there.", plan.bundle.display(), plan.target.display()));
    }
    let own = std::process::id();
    let started = Instant::now();
    // After the restart of an update, the old version and its helpers get some time to end.
    let mut restarted = false;
    loop {
        let Some(processes) = list_processes() else {
            return Some("The app keeps its old bundle name: the process list could not be read.".to_owned());
        };
        let found = others(&processes, &plan.bundle, own);
        restarted |= found == Others::Wait;
        if found == Others::None {
            break;
        }
        if !restarted || started.elapsed() >= PARENT_EXIT_WAIT {
            return Some("The app keeps its old bundle name: another CodeBot process runs from it.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if let Err(error) = std::fs::rename(&plan.bundle, &plan.target) {
        return Some(format!("The app keeps its old bundle name ({}): {error}", plan.bundle.display()));
    }
    use std::os::unix::process::CommandExt;
    // No console flag: macOS only.
    let error = std::process::Command::new(&plan.executable)
        .args(std::env::args_os().skip(1))
        .env(RENAMED_FROM_ENV, &plan.bundle)
        .exec();
    // `exec` returns only when it failed: put the bundle back, so that this process finds its files.
    let back = std::fs::rename(&plan.target, &plan.bundle);
    Some(format!("The app did not start from {}: {error}. Moved back: {}.", plan.target.display(), back.is_ok()))
}

#[cfg(not(target_os = "macos"))]
pub fn move_to_new_name() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bundle_with_the_former_name_moves() {
        let plan = plan(Path::new("/Users/a/Applications/OpenBot Code.app/Contents/MacOS/codebot-tauri-shell")).unwrap();
        assert_eq!(plan.bundle, PathBuf::from("/Users/a/Applications/OpenBot Code.app"));
        assert_eq!(plan.target, PathBuf::from("/Users/a/Applications/CodeBot.app"));
        assert_eq!(plan.executable, PathBuf::from("/Users/a/Applications/CodeBot.app/Contents/MacOS/codebot-tauri-shell"));
        assert_eq!(super::plan(Path::new("/Applications/CodeBot.app/Contents/MacOS/codebot-tauri-shell")), None);
        assert_eq!(super::plan(Path::new("/Applications/OpenBot Code.app/Contents/Resources/bin/velmd")), None);
        assert_eq!(super::plan(Path::new("/opt/codebot/codebot-tauri-shell")), None);
        assert_eq!(super::plan(Path::new("codebot")), None);
    }

    #[test]
    fn the_process_list_is_read() {
        let listed = "  101     1 /Applications/OpenBot Code.app/Contents/MacOS/codebot-tauri-shell\n 202   101 /bin/zsh \nbad line\n";
        assert_eq!(
            parse_processes(listed),
            vec![
                Process {
                    pid: 101,
                    ppid: 1,
                    command: "/Applications/OpenBot Code.app/Contents/MacOS/codebot-tauri-shell".into()
                },
                Process { pid: 202, ppid: 101, command: "/bin/zsh".into() },
            ]
        );
    }

    #[test]
    fn the_start_waits_only_for_the_process_that_started_it() {
        let bundle = Path::new("/Applications/OpenBot Code.app");
        let exe = "/Applications/OpenBot Code.app/Contents/MacOS/codebot-tauri-shell";
        let process = |pid, ppid, command: &str| Process { pid, ppid, command: command.into() };
        let alone = [process(10, 1, exe), process(11, 1, "/Applications/OpenBot Code.app.old/x")];
        assert_eq!(others(&alone, bundle, 10), Others::None);
        let after_update = [process(5, 1, exe), process(10, 5, exe)];
        assert_eq!(others(&after_update, bundle, 10), Others::Wait);
        let second_copy = [process(5, 1, exe), process(10, 1, exe)];
        assert_eq!(others(&second_copy, bundle, 10), Others::Running);
    }
}
