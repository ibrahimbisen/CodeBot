//! `src/backend/pi-windows-shell.ts`: on Windows, Pi runs its commands with bash. When no bash runs commands (no Git
//! bash, and the `bash.exe` on the PATH is the WSL launcher without a working distribution), Pi gets
//! `--tools -bash,+powershell`. A `shellPath` in Pi's settings wins over both.

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::process::Command;

const WSL_LAUNCHER_FOLDERS: [&str; 3] = ["system32", "sysnative", "windowsapps"];
const WSL_CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const WHERE_TIMEOUT: Duration = Duration::from_secs(5);
const BROKEN_LAUNCHER_REUSE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Launchers {
    working: HashSet<String>,
    broken: HashMap<String, Instant>,
}

fn launchers() -> std::sync::MutexGuard<'static, Launchers> {
    static CELL: OnceLock<Mutex<Launchers>> = OnceLock::new();
    CELL.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

/// `variable(environment, name)`: the value of the first key that equals `name` without regard to case.
pub fn variable<'a>(environment: &'a [(String, String)], name: &str) -> Option<&'a str> {
    environment.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
}

/// `piAgentDirectory(env, home)`.
pub fn pi_agent_directory(environment: &[(String, String)], home: &Path) -> PathBuf {
    let own = environment.iter().find(|(key, _)| key == "PI_CODING_AGENT_DIR").map(|(_, value)| value.trim());
    match own {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => home.join(".pi").join("agent"),
    }
}

fn win32_parts(path: &str) -> Vec<&str> {
    path.split(['\\', '/']).filter(|part| !part.is_empty()).collect()
}

/// `isWslLauncher(path)`: the folder of the file is `System32`, `Sysnative` or `WindowsApps`.
pub fn is_wsl_launcher(path: &str) -> bool {
    let parts = win32_parts(path);
    parts.len() >= 2 && WSL_LAUNCHER_FOLDERS.contains(&parts[parts.len() - 2].to_lowercase().as_str())
}

async fn exists(path: &str) -> bool {
    tokio::fs::metadata(path).await.is_ok()
}

async fn has_shell_setting(cwd: &str, environment: &[(String, String)], home: &Path) -> bool {
    let files = [pi_agent_directory(environment, home).join("settings.json"), Path::new(cwd).join(".pi").join("settings.json")];
    for file in files {
        let Ok(text) = tokio::fs::read_to_string(&file).await else { continue };
        let Ok(Value::Object(settings)) = serde_json::from_str::<Value>(&text) else { continue };
        if settings.get("shellPath").and_then(Value::as_str).is_some_and(|shell| !shell.trim().is_empty()) {
            return true;
        }
    }
    false
}

fn command(program: &str, args: &[&str], cwd: &str, environment: &[(String, String)]) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(environment.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    command
}

async fn bash_path(cwd: &str, environment: &[(String, String)]) -> Option<String> {
    for name in ["ProgramFiles", "ProgramFiles(x86)"] {
        let Some(root) = variable(environment, name).filter(|root| !root.is_empty()) else { continue };
        let git_bash = format!("{root}\\Git\\bin\\bash.exe");
        if exists(&git_bash).await {
            return Some(git_bash);
        }
    }
    let system_root = variable(environment, "SystemRoot").unwrap_or("C:\\Windows");
    let where_exe = format!("{}\\System32\\where.exe", system_root.trim_end_matches(['\\', '/']));
    let mut lookup = command(&where_exe, &["bash.exe"], cwd, environment);
    lookup.stdout(Stdio::piped());
    let output = tokio::time::timeout(WHERE_TIMEOUT, lookup.output()).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let found = text.trim().split('\n').next().unwrap_or_default().trim().to_string();
    if !found.is_empty() && exists(&found).await { Some(found) } else { None }
}

async fn launcher_runs(bash: &str, cwd: &str, environment: &[(String, String)]) -> bool {
    {
        let known = launchers();
        if known.working.contains(bash) {
            return true;
        }
        if known.broken.get(bash).is_some_and(|at| at.elapsed() < BROKEN_LAUNCHER_REUSE) {
            return false;
        }
    }
    let mut check = command(bash, &["-c", "true"], cwd, environment);
    check.stdout(Stdio::null());
    match tokio::time::timeout(WSL_CHECK_TIMEOUT, check.status()).await {
        Err(_) => true,
        Ok(Ok(status)) if status.success() => {
            launchers().working.insert(bash.to_string());
            true
        }
        Ok(_) => {
            launchers().broken.insert(bash.to_string(), Instant::now());
            false
        }
    }
}

/// `piWindowsShellArguments(cwd, environment)`.
pub async fn pi_windows_shell_arguments(cwd: &str, environment: &[(String, String)], home: &Path) -> Vec<String> {
    if has_shell_setting(cwd, environment, home).await {
        return Vec::new();
    }
    if let Some(bash) = bash_path(cwd, environment).await
        && (!is_wsl_launcher(&bash) || launcher_runs(&bash, cwd, environment).await)
    {
        return Vec::new();
    }
    vec!["--tools".into(), "-bash,+powershell".into()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_launchers_live_in_system_folders() {
        assert!(is_wsl_launcher("C:\\Windows\\System32\\bash.exe"));
        assert!(is_wsl_launcher("C:\\Users\\a\\AppData\\Local\\Microsoft\\WindowsApps\\bash.exe"));
        assert!(!is_wsl_launcher("C:\\Program Files\\Git\\bin\\bash.exe"));
    }

    #[test]
    fn variables_ignore_case_and_the_agent_folder_can_move() {
        let environment = vec![("Path".to_string(), "x".to_string()), ("PI_CODING_AGENT_DIR".to_string(), " /d ".to_string())];
        assert_eq!(variable(&environment, "PATH"), Some("x"));
        assert_eq!(pi_agent_directory(&environment, Path::new("/h")), PathBuf::from("/d"));
        assert_eq!(pi_agent_directory(&[], Path::new("/h")), PathBuf::from("/h/.pi/agent"));
    }

    #[tokio::test]
    async fn a_shell_setting_or_git_bash_keeps_bash() {
        let root = std::env::temp_dir().join(format!("pi-shell-{}", uuid::Uuid::new_v4()));
        let home = root.join("home");
        let cwd = root.join("work");
        std::fs::create_dir_all(cwd.join(".pi")).unwrap();
        std::fs::create_dir_all(home.join(".pi/agent")).unwrap();
        let cwd_text = cwd.to_string_lossy().to_string();
        let git = root.join("pf");
        let git_bash = format!("{}\\Git\\bin\\bash.exe", git.to_string_lossy());
        std::fs::create_dir_all(std::path::Path::new(&git_bash).parent().unwrap()).unwrap();
        std::fs::write(&git_bash, "").unwrap();
        let environment = vec![("ProgramFiles".to_string(), git.to_string_lossy().to_string())];
        assert!(pi_windows_shell_arguments(&cwd_text, &environment, &home).await.is_empty());
        let none = vec![("SystemRoot".to_string(), root.join("no-windows").to_string_lossy().to_string())];
        assert_eq!(pi_windows_shell_arguments(&cwd_text, &none, &home).await, vec!["--tools", "-bash,+powershell"]);
        std::fs::write(cwd.join(".pi/settings.json"), r#"{"shellPath":"C:\\sh.exe"}"#).unwrap();
        assert!(pi_windows_shell_arguments(&cwd_text, &none, &home).await.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
