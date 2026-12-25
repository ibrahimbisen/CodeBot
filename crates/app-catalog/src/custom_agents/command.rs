//! Finding a custom agent's command (`resolveAgentCommand` of src/backend/acp-agent-command.ts) and the `PATH` that
//! an agent starts with (`agentLaunchPath` of src/backend/cli.ts). Blocking: the login shell runs once a minute.
use std::path::{Component, Path, PathBuf};

use codebot_services::custom_agents::{agent_command_form, text};

use crate::error::ChannelError;

/// `process.platform`.
pub fn node_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

/// `path.join(...)` of POSIX: the parts joined with `/`, then `.` and `..` resolved lexically and repeated `/` removed.
fn posix_join(parts: &[&str]) -> String {
    let joined = parts.iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("/");
    if joined.is_empty() {
        return ".".to_owned();
    }
    let absolute = joined.starts_with('/');
    let trailing = joined.ends_with('/');
    let mut kept: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if kept.last().is_some_and(|last| *last != "..") {
                    kept.pop();
                } else if !absolute {
                    kept.push("..");
                }
            }
            other => kept.push(other),
        }
    }
    let mut text = kept.join("/");
    if absolute {
        text.insert(0, '/');
    }
    if trailing && !text.is_empty() && !text.ends_with('/') {
        text.push('/');
    }
    if text.is_empty() { ".".to_owned() } else { text }
}

/// `path.join` of the platform.
fn join(parts: &[&str]) -> String {
    if cfg!(windows) {
        let mut path = PathBuf::new();
        for part in parts {
            path.push(part);
        }
        let mut clean = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    clean.pop();
                }
                other => clean.push(other.as_os_str()),
            }
        }
        clean.display().to_string()
    } else {
        posix_join(parts)
    }
}

/// `isExecutableFile(path)`: a file (links followed) that this user may run (`access(X_OK)`; on Windows only that it
/// exists).
pub fn is_executable_file(path: &str) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else { return false };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        nix::unistd::access(Path::new(path), nix::unistd::AccessFlags::X_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_absolute(folder: &str) -> bool {
    Path::new(folder).is_absolute()
}

/// `windowsWhere(command)` and `pickWindowsExecutable(stdout, PATHEXT)`.
#[cfg(windows)]
fn where_exe(command: &str) -> Option<String> {
    let output = codebot_bridge::process::hide_console(&mut std::process::Command::new("where.exe")).arg(command).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned()).to_ascii_lowercase();
    let runnable = |line: &&str| {
        let lower = line.to_ascii_lowercase();
        pathext.split(';').filter(|extension| !extension.is_empty()).any(|extension| lower.ends_with(extension))
    };
    lines.iter().find(|line| runnable(line)).or_else(|| lines.first()).map(|line| (*line).to_owned())
}

#[cfg(not(windows))]
fn where_exe(_command: &str) -> Option<String> {
    None
}

/// `os.homedir()`: `HOME` when it is set, else the user's home folder in the user database.
fn home_dir() -> String {
    if let Some(home) = std::env::var_os("HOME") {
        return home.to_string_lossy().into_owned();
    }
    #[allow(deprecated)]
    std::env::home_dir().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `resolveAgentCommand(command)`: the file that runs, `None` when there is none, or the error of a command that is
/// not a full path, a `~/` path or a command name. A command name is looked up in the login shell's `PATH`.
pub fn resolve_agent_command(command: &str) -> Result<Option<String>, ChannelError> {
    resolve_agent_command_in(command, None)
}

/// `resolveAgentCommand(command, { searchPath })`: a command name is looked up in `search_path` when it is given (on
/// Windows too), else in the login shell's `PATH` (Windows: `where.exe`).
pub fn resolve_agent_command_in(command: &str, search_path: Option<&[String]>) -> Result<Option<String>, ChannelError> {
    let platform = node_platform();
    let Some(form) = agent_command_form(command, platform) else {
        return Err(ChannelError::plain(text::COMMAND_INVALID));
    };
    Ok(match form {
        "path" => is_executable_file(command).then(|| command.to_owned()),
        "home" => {
            let path = join(&[&home_dir(), &command[2..]]);
            is_executable_file(&path).then_some(path)
        }
        _ if platform == "win32" && search_path.is_none() => where_exe(command),
        _ => {
            let login;
            let folders = match search_path {
                Some(folders) => folders,
                None => {
                    login = codebot_services::bw_cli::login_search_path();
                    &login[..]
                }
            };
            folders
                .iter()
                .filter(|folder| is_absolute(folder))
                .map(|folder| join(&[folder, command]))
                .find(|candidate| is_executable_file(candidate))
        }
    })
}

/// `agentLaunchPath()`: the absolute folders of the login shell's `PATH`, or `None` (Windows, or no folder).
pub fn agent_launch_path() -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let folders: Vec<String> =
        codebot_services::bw_cli::login_search_path().into_iter().filter(|folder| is_absolute(folder)).collect();
    (!folders.is_empty()).then(|| folders.join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_like_node_path_join() {
        assert_eq!(posix_join(&["/home/a", "bin/../tool"]), "/home/a/tool");
        assert_eq!(posix_join(&["/usr/bin/", "codex"]), "/usr/bin/codex");
        assert_eq!(posix_join(&["/a//b", "./c/"]), "/a/b/c/");
        assert_eq!(posix_join(&["", "x"]), "x");
        assert_eq!(posix_join(&["/", "../x"]), "/x");
    }

    #[test]
    fn a_bad_command_is_refused_and_a_missing_path_is_none() {
        assert_eq!(resolve_agent_command("two words").unwrap_err().message, text::COMMAND_INVALID);
        assert_eq!(resolve_agent_command("/no/such/agent-binary").unwrap(), None);
        let folder = tempfile::tempdir().unwrap();
        let plain = folder.path().join("plain");
        std::fs::write(&plain, "x").unwrap();
        #[cfg(unix)]
        assert_eq!(resolve_agent_command(plain.to_str().unwrap()).unwrap(), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(resolve_agent_command(plain.to_str().unwrap()).unwrap().as_deref(), plain.to_str());
        }
    }
}
