//! Child programs without a console window on Windows: Node's `spawn(..., { windowsHide: true })`.
//!
//! The app is a GUI program on Windows. A console program that it starts (an MCP server, a CLI, `taskkill`) gets a
//! console window of its own unless the start asks for none. Node's `windowsHide: true` asks libuv for
//! `CREATE_NO_WINDOW` (plus a hidden first window for GUI programs); the Rust ports call [`hide_console`] where the
//! TypeScript code passes `windowsHide: true`. Other systems: nothing changes.
//!
//! [`leave_out_own_variables`]: the programs of the agents, the dev servers and the terminal do not get the variables
//! that CodeBot sets for itself.
use std::process::Command;

/// `CREATE_NO_WINDOW` (`winbase.h`): the console program runs without a console window.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `windowsHide: true` for a `std::process::Command`. For a `tokio::process::Command` pass `command.as_std_mut()`.
pub fn hide_console(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

pub fn start_installed<T>(mut start: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for _ in 0..BUSY_TRIES {
        match start() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => std::thread::sleep(BUSY_WAIT),
            started => return started,
        }
    }
    start()
}

const BUSY_TRIES: u32 = 10;
const BUSY_WAIT: std::time::Duration = std::time::Duration::from_millis(10);

/// The variables that CodeBot sets in its own process: the data folder, the switches of a release and the mark of a
/// restart.
pub const OWN_VARIABLES: [&str; 8] = [
    "CODEBOT_USER_DATA",
    "CODEBOT_RELAUNCHED",
    "CODEBOT_RUST_TEAM_WEBRTC",
    "CODEBOT_TAURI_LIVE_PAGES",
    "CODEBOT_TAURI_MIGRATE",
    "CODEBOT_TAURI_PROTOCOLS",
    "CODEBOT_VELM",
    "SPIKE_MODE",
];

/// For a program that runs commands of an agent or of the user. With these variables, a development build of CodeBot or
/// one of its tests that starts there would open the data of this app. Call it after the variables of the command are
/// set.
pub fn leave_out_own_variables(command: &mut Command) -> &mut Command {
    for name in OWN_VARIABLES {
        command.env_remove(name);
    }
    crate::app_image::leave_out(command)
}

pub fn environment() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_still_runs() {
        let program = if cfg!(windows) { "cmd" } else { "true" };
        let mut command = Command::new(program);
        if cfg!(windows) {
            command.args(["/C", "exit", "0"]);
        }
        let status = hide_console(&mut command).status().expect("start");
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn a_variable_that_is_not_text_is_left_out() {
        use std::os::unix::ffi::OsStrExt;
        if std::env::var_os("CODEBOT_TEST_NOT_TEXT").is_some() {
            assert!(environment().any(|(name, value)| name == "CODEBOT_TEST_TEXT" && value == "text"));
            assert!(environment().all(|(name, _)| name != "CODEBOT_TEST_NOT_TEXT"));
            return;
        }
        let status = Command::new(std::env::current_exe().expect("this program"))
            .args(["--exact", "process::tests::a_variable_that_is_not_text_is_left_out"])
            .env("CODEBOT_TEST_NOT_TEXT", std::ffi::OsStr::from_bytes(b"\xff"))
            .env("CODEBOT_TEST_TEXT", "text")
            .status()
            .expect("start");
        assert!(status.success());
    }

    #[test]
    fn only_a_busy_program_is_started_again() {
        use std::io::ErrorKind::{ExecutableFileBusy, NotFound};
        let fails = |kind: std::io::ErrorKind, times: u32| {
            let mut starts = 0;
            let started = start_installed(|| {
                starts += 1;
                if starts > times { Ok(()) } else { Err(kind.into()) }
            });
            (started.map_err(|error| error.kind()), starts)
        };
        assert_eq!(fails(ExecutableFileBusy, 2), (Ok(()), 3));
        assert_eq!(fails(ExecutableFileBusy, u32::MAX), (Err(ExecutableFileBusy), BUSY_TRIES + 1));
        assert_eq!(fails(NotFound, 2), (Err(NotFound), 1));
    }

    #[test]
    fn a_program_does_not_get_the_variables_of_the_app() {
        let mut command = Command::new("agent");
        command.env_clear().envs(OWN_VARIABLES.map(|name| (name, "1"))).env("PATH", "/bin");
        let left: Vec<_> = leave_out_own_variables(&mut command).get_envs().filter(|(_, value)| value.is_some()).collect();
        assert_eq!(left, [("PATH".as_ref(), Some("/bin".as_ref()))]);
        let mut inherits = Command::new("agent");
        let removed = leave_out_own_variables(&mut inherits).get_envs().filter(|(_, value)| value.is_none()).count();
        assert_eq!(removed, OWN_VARIABLES.len());
    }
}
