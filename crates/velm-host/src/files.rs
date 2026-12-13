//! The host's own small files in the Velm data folder (next to velmd's `boards/` and `blobs/`):
//!
//! - `velm-host.lock`: an OS lock held while this app supervises a velmd for the folder, so a second CodeBot
//!   (another profile pointed at the same folder) cannot start a second writer. velmd holds its own lock as well
//!   (`boards/velmd.lock`, exit 75 when taken).
//! - `velm-host.json`: `{"lastPort": P}`. The next start asks for the same port first, so the server URL stays the
//!   same: the native Velm app keys its remote board ids by server URL.
//! - `runtime.json`: `{"url","port","pid","token","version","startedAt"}` while velmd runs, so the native Velm app on
//!   this computer can find and sync with it. Readable only by the user (mode 0600 on Unix; `%APPDATA%` is per user on
//!   Windows). Removed when velmd ends.
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

pub const LOCK_FILE: &str = "velm-host.lock";
pub const STATE_FILE: &str = "velm-host.json";
pub const RUNTIME_FILE: &str = "runtime.json";

#[derive(Debug)]
pub enum LockError {
    /// Another process holds the lock.
    InUse,
    Io(std::io::Error),
}

/// Takes the folder's lock. The lock lasts as long as the returned file is open.
pub fn lock(dir: &Path) -> Result<File, LockError> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK_FILE))
        .map_err(LockError::Io)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(LockError::InUse),
        Err(std::fs::TryLockError::Error(error)) => return Err(LockError::Io(error)),
    }
    // Who holds it, for a person looking at the folder. Not read by any code.
    let _ = file.set_len(0).and_then(|()| writeln!(file, "{}", std::process::id()));
    Ok(file)
}

/// The port of the last velmd that became ready, when the state file has one.
pub fn read_last_port(dir: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(dir.join(STATE_FILE)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("lastPort")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
}

pub fn write_last_port(dir: &Path, port: u16) -> std::io::Result<()> {
    let body = serde_json::to_vec_pretty(&serde_json::json!({ "lastPort": port }))?;
    write_atomic(&dir.join(STATE_FILE), &body, false)
}

/// What `runtime.json` holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeInfo {
    pub url: String,
    pub port: u16,
    pub pid: u32,
    pub token: String,
    pub version: Option<String>,
    /// Milliseconds since the Unix epoch.
    pub started_at: u64,
}

pub fn write_runtime(dir: &Path, info: &RuntimeInfo) -> std::io::Result<()> {
    let body = serde_json::to_vec_pretty(info)?;
    write_atomic(&dir.join(RUNTIME_FILE), &body, true)
}

/// Removes `runtime.json`; a missing file is fine.
pub fn remove_runtime(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(dir.join(RUNTIME_FILE)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Writes a temporary file beside `path` and renames it over `path`, so a reader never sees half a file.
/// `private`: mode 0600 on Unix, set before any byte is written.
fn write_atomic(path: &Path, body: &[u8], private: bool) -> std::io::Result<()> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp: PathBuf = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let result = (|| {
        let mut file = options.open(&temp)?;
        file.write_all(body)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_is_exclusive_until_the_file_closes() {
        let dir = tempfile::tempdir().unwrap();
        let first = lock(dir.path()).unwrap();
        assert!(matches!(lock(dir.path()), Err(LockError::InUse)));
        drop(first);
        let again = lock(dir.path()).unwrap();
        drop(again);
        let held_by = std::fs::read_to_string(dir.path().join(LOCK_FILE)).unwrap();
        assert_eq!(held_by.trim(), std::process::id().to_string());
    }

    #[test]
    fn the_last_port_round_trips_and_bad_files_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_last_port(dir.path()), None);
        write_last_port(dir.path(), 54321).unwrap();
        assert_eq!(read_last_port(dir.path()), Some(54321));
        std::fs::write(dir.path().join(STATE_FILE), "{not json").unwrap();
        assert_eq!(read_last_port(dir.path()), None);
        std::fs::write(dir.path().join(STATE_FILE), r#"{"lastPort":0}"#).unwrap();
        assert_eq!(read_last_port(dir.path()), None);
    }

    #[test]
    fn the_runtime_file_is_private_and_removed_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let info = RuntimeInfo {
            url: "http://127.0.0.1:5".into(),
            port: 5,
            pid: 9,
            token: "t".into(),
            version: Some("1.1.0".into()),
            started_at: 1,
        };
        write_runtime(dir.path(), &info).unwrap();
        let text = std::fs::read_to_string(dir.path().join(RUNTIME_FILE)).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "url": "http://127.0.0.1:5", "port": 5, "pid": 9, "token": "t", "version": "1.1.0", "startedAt": 1 })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(RUNTIME_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        remove_runtime(dir.path()).unwrap();
        assert!(!dir.path().join(RUNTIME_FILE).exists());
        remove_runtime(dir.path()).unwrap();
    }
}
