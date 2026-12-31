//! The systemd user service that starts CodeBot on its virtual desktop after a restart, without a sign-in. It needs
//! no root: a unit file of the user and lingering.
use std::path::{Path, PathBuf};
use std::process::Command;

pub const UNIT: &str = "codebot-desktop.service";
/// Present when CodeBot turned lingering on, so that it turns it off again only then.
const LINGER_MARK: &str = "codebot-desktop.linger";

/// The word that the app gets from the service.
pub const WORD: &str = "--virtual-desktop";

fn unit_folder() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|path| path.is_absolute());
    let config = config.or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("systemd").join("user"))
}

/// `None`: the path of the program cannot be in a unit file.
fn unit(program: &Path) -> Option<String> {
    let program = program.to_str().filter(|path| path.starts_with('/') && !path.chars().any(|character| character.is_control() || matches!(character, '"' | '\\')))?;
    // `%` starts a specifier and `$` a variable in a unit file.
    let program = program.replace('%', "%%").replace('$', "$$");
    Some(format!(
        "[Unit]\nDescription=CodeBot on its own virtual desktop\n\n[Service]\nExecStart=\"{program}\" {WORD}\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n"
    ))
}

fn run(program: &str, words: &[&str]) -> Result<String, String> {
    // No console flag: systemd exists on Linux only.
    let out = Command::new(program).args(words).output().map_err(|error| format!("{program} did not start: {error}"))?;
    if !out.status.success() {
        return Err(format!("{program} {} failed: {}", words.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The computer has a systemd manager for this user.
pub fn supported() -> bool {
    run("systemctl", &["--user", "show-environment"]).is_ok()
}

pub fn enabled() -> bool {
    unit_folder().is_some_and(|folder| folder.join(UNIT).is_file()) && run("systemctl", &["--user", "is-enabled", UNIT]).is_ok()
}

/// The service starts at the next restart; nothing is started now.
pub fn enable(program: &Path) -> Result<(), String> {
    let folder = unit_folder().ok_or("The home folder was not found.")?;
    let text = unit(program).ok_or("The path of CodeBot cannot be used in a service.")?;
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    std::fs::write(folder.join(UNIT), text).map_err(|error| format!("The service file was not written: {error}"))?;
    let changed = run("systemctl", &["--user", "daemon-reload"]).and_then(|_| run("systemctl", &["--user", "enable", UNIT])).and_then(|_| {
        let user = std::env::var("USER").map_err(|_| "USER is not set.".to_string())?;
        if run("loginctl", &["show-user", &user, "--property=Linger", "--value"])? != "yes" {
            run("loginctl", &["enable-linger"])?;
            std::fs::write(folder.join(LINGER_MARK), "").map_err(|error| error.to_string())?;
        }
        Ok(())
    });
    if changed.is_err() {
        let _ = disable();
    }
    changed
}

/// Removes all that [`enable`] made. A running service keeps running until the next restart.
pub fn disable() -> Result<(), String> {
    let folder = unit_folder().ok_or("The home folder was not found.")?;
    if folder.join(UNIT).is_file() {
        let _ = run("systemctl", &["--user", "disable", UNIT]);
        std::fs::remove_file(folder.join(UNIT)).map_err(|error| format!("The service file was not removed: {error}"))?;
        run("systemctl", &["--user", "daemon-reload"])?;
    }
    if folder.join(LINGER_MARK).is_file() {
        run("loginctl", &["disable-linger"])?;
        std::fs::remove_file(folder.join(LINGER_MARK)).map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_starts_the_program_with_the_word() {
        let text = unit(Path::new("/opt/Code Bot/a%b$c")).unwrap();
        assert!(text.contains("ExecStart=\"/opt/Code Bot/a%%b$$c\" --virtual-desktop\n"), "{text}");
        for refused in ["relative", "/a\"b", "/a\nb", "/a\\b"] {
            assert!(unit(Path::new(refused)).is_none(), "{refused}");
        }
    }
}
