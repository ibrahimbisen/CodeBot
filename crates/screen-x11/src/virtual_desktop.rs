//! The own desktop of a computer at whose screen nobody signs in: an X server in memory (`Xvfb`) and a small desktop
//! in it. The program installs nothing; [`missing`] says what is not there.
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub const SERVER: &str = "Xvfb";
/// The first of these that is there starts in the virtual desktop.
pub const DESKTOPS: [&str; 5] = ["startxfce4", "openbox-session", "openbox", "fluxbox", "icewm-session"];
const SIZE: &str = "1920x1080x24";

fn find(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).map(|folder| folder.join(name)).find(|file| file.is_file())
}

fn missing_in(path: &std::ffi::OsStr) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if find(SERVER, path).is_none() {
        missing.push(SERVER);
    }
    if DESKTOPS.iter().all(|desktop| find(desktop, path).is_none()) {
        missing.push("a desktop (xfce4 or openbox)");
    }
    missing
}

/// The programs that the virtual desktop needs and that this computer does not have.
pub fn missing() -> Vec<&'static str> {
    missing_in(&std::env::var_os("PATH").unwrap_or_default())
}

/// An entry of an Xauthority file that counts for each display (`FamilyWild`).
fn authority(cookie: &[u8; 16]) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFF, 0, 0, 0, 0];
    for part in [b"MIT-MAGIC-COOKIE-1".as_slice(), cookie] {
        bytes.extend((part.len() as u16).to_be_bytes());
        bytes.extend(part);
    }
    bytes
}

/// Without this file another user of the computer could connect to the display.
fn write_authority(file: &Path) -> std::io::Result<()> {
    let mut cookie = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut cookie)?;
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(file)?.write_all(&authority(&cookie))
}

/// A running virtual display. Dropping it ends its programs.
pub struct VirtualDisplay {
    pub display: String,
    pub authority: PathBuf,
    children: Vec<Child>,
}

impl VirtualDisplay {
    /// Starts the X server only; `folder` gets its cookie file.
    pub fn start(folder: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(folder).map_err(|error| format!("The folder for the virtual desktop was not made: {error}"))?;
        let authority = folder.join("virtual-desktop.xauthority");
        write_authority(&authority).map_err(|error| format!("The cookie file was not written: {error}"))?;
        // No console flag: Xvfb exists on Linux only.
        let mut server = Command::new(SERVER)
            .args(["-displayfd", "1", "-screen", "0", SIZE, "-nolisten", "tcp", "-auth"])
            .arg(&authority)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Xvfb did not start: {error}"))?;
        let mut line = String::new();
        let read = server.stdout.take().map(|out| BufReader::new(out).read_line(&mut line));
        let number = line.trim();
        if !matches!(read, Some(Ok(_))) || number.parse::<u32>().is_err() {
            let _ = server.kill();
            let _ = server.wait();
            return Err("Xvfb started no display.".to_string());
        }
        Ok(Self { display: format!(":{number}"), authority, children: vec![server] })
    }

    /// Starts the first desktop of [`DESKTOPS`] that is there.
    pub fn start_desktop(&mut self) -> Result<&'static str, String> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let name = DESKTOPS.into_iter().find(|name| find(name, &path).is_some()).ok_or("No desktop is installed.")?;
        // No console flag: these desktops exist on Linux only.
        let child = Command::new(name)
            .env("DISPLAY", &self.display)
            .env("XAUTHORITY", &self.authority)
            .env("XDG_SESSION_TYPE", "x11")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .spawn()
            .map_err(|error| format!("{name} did not start: {error}"))?;
        self.children.push(child);
        Ok(name)
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The user has a session with a screen on this computer now (logind). A second desktop would then only be in the way.
pub fn graphical_session() -> bool {
    // No console flag: logind exists on Linux only.
    let ask = |words: &[&str]| Command::new("loginctl").args(words).output().ok().map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
    let Ok(user) = std::env::var("USER") else { return false };
    let Some(sessions) = ask(&["show-user", &user, "--property=Sessions", "--value"]) else { return false };
    sessions.split_whitespace().any(|session| ask(&["show-session", session, "--property=Type", "--value"]).is_some_and(|kind| matches!(kind.trim(), "x11" | "wayland")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_missing_is_named() {
        assert_eq!(missing_in(std::ffi::OsStr::new("/nowhere")), [SERVER, "a desktop (xfce4 or openbox)"]);
    }

    #[test]
    fn the_cookie_file_has_the_form_of_xauthority() {
        let bytes = authority(&[7; 16]);
        assert_eq!(&bytes[..8], [0xFF, 0xFF, 0, 0, 0, 0, 0, 18]);
        assert_eq!(&bytes[8..26], b"MIT-MAGIC-COOKIE-1");
        assert_eq!(&bytes[26..28], [0, 16]);
        assert_eq!(bytes.len(), 44);
    }
}
