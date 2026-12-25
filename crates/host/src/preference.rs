//! `PreferenceStore` of `src/main/preference-file.ts` and the atomic file write of `src/backend/atomic-json-file.ts`.
//!
//! A store reads its file once (Electron reads it at the app start, `load()`): a missing file, a file that is not JSON
//! and content that the decoder refuses keep the default; every other read error is an error, and the next use reads
//! again (Electron stops its start on it). A change writes `{"version":1,...value}` and a line end atomically
//! (`<path>.<uuid>.tmp`, mode 0600, flushed, renamed over the file), one write at a time, and the kept value changes
//! only after the write.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value};

use crate::error::HostError;

/// `isHeldTargetError` waits (Windows only: another process holds the target).
const HELD_TARGET_WAITS_MS: [u64; 5] = [10, 50, 100, 250, 500];

/// The Node error of an I/O failure: `code` (`EACCES`, `ENOENT`, ...) and Node's text
/// (`EACCES: permission denied, open '<path>'`).
pub fn io_error(error: &std::io::Error, syscall: &str, path: &Path) -> HostError {
    let (code, description) = errno_of(error);
    HostError::system(code, format!("{code}: {description}, {syscall} '{}'", path.display()))
}

/// The Node `code` and description of an I/O error (libuv names).
pub fn errno_of(error: &std::io::Error) -> (&'static str, &'static str) {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        ErrorKind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        ErrorKind::NotADirectory => ("ENOTDIR", "not a directory"),
        ErrorKind::StorageFull => ("ENOSPC", "no space left on device"),
        ErrorKind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        ErrorKind::ResourceBusy => ("EBUSY", "resource busy or locked"),
        _ => ("EIO", "i/o error"),
    }
}

/// `writeFileAtomically(path, content)` without `createDirectory`.
pub fn write_file_atomically(path: &Path, content: &[u8]) -> Result<(), HostError> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let temporary = PathBuf::from(temporary);
    let outcome = write_and_flush(&temporary, content).and_then(|()| rename_over(&temporary, path, content));
    let _ = std::fs::remove_file(&temporary);
    outcome
}

fn write_and_flush(path: &Path, content: &[u8]) -> Result<(), HostError> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| io_error(&error, "open", path))?;
    file.write_all(content).map_err(|error| io_error(&error, "write", path))?;
    file.sync_all().map_err(|error| io_error(&error, "fsync", path))
}

fn rename_over(temporary: &Path, path: &Path, content: &[u8]) -> Result<(), HostError> {
    let mut attempt = 0;
    loop {
        match std::fs::rename(temporary, path) {
            Ok(()) => return Ok(()),
            Err(error) if cfg!(windows) && is_held_target(&error) => {
                let Some(wait) = HELD_TARGET_WAITS_MS.get(attempt).copied() else {
                    return write_and_flush(path, content);
                };
                std::thread::sleep(std::time::Duration::from_millis(wait));
                attempt += 1;
            }
            Err(error) => {
                let (code, description) = errno_of(&error);
                return Err(HostError::system(
                    code,
                    format!("{code}: {description}, rename '{}' -> '{}'", temporary.display(), path.display()),
                ));
            }
        }
    }
}

fn is_held_target(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ResourceBusy)
}

/// The failure of a preference write as Electron throws it: `AtomicFileWriteError` (tagged, no message of its own)
/// with the Node error as its cause.
fn write_failure(cause: HostError) -> HostError {
    HostError { cause: Some(Box::new(cause)), ..HostError::tagged("AtomicFileWriteError", "") }
}

/// One preference file with a decoder (`(parsed) => value | null`) and a default.
pub struct PreferenceStore {
    path: PathBuf,
    default: Map<String, Value>,
    decode: fn(&Value) -> Option<Map<String, Value>>,
    kept: Mutex<Option<Map<String, Value>>>,
    writes: Mutex<()>,
}

impl PreferenceStore {
    pub fn new(path: PathBuf, default: Map<String, Value>, decode: fn(&Value) -> Option<Map<String, Value>>) -> Self {
        Self { path, default, decode, kept: Mutex::new(None), writes: Mutex::new(()) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `load()`, then `get()`.
    pub fn get(&self) -> Result<Map<String, Value>, HostError> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(value) = kept.as_ref() {
            return Ok(value.clone());
        }
        let value = match std::fs::read(&self.path) {
            Ok(bytes) => match parse_json(&bytes) {
                Some(parsed) => (self.decode)(&parsed).unwrap_or_else(|| self.default.clone()),
                None => self.default.clone(),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.default.clone(),
            Err(error) => return Err(io_error(&error, "open", &self.path)),
        };
        *kept = Some(value.clone());
        Ok(value)
    }

    /// `set(value)`: the write, then the kept value. Blocking: run it on a blocking thread.
    pub fn set(&self, value: Map<String, Value>) -> Result<Map<String, Value>, HostError> {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let mut file = Map::new();
        file.insert("version".into(), Value::from(1));
        for (key, field) in &value {
            file.insert(key.clone(), field.clone());
        }
        let text = format!("{}\n", Value::Object(file));
        write_file_atomically(&self.path, text.as_bytes()).map_err(write_failure)?;
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = Some(value.clone());
        Ok(value)
    }
}

/// `JSON.parse` of the UTF-8 text (`readFile(path, "utf8")`: a byte order mark stays and makes the text not JSON).
fn parse_json(bytes: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode(value: &Value) -> Option<Map<String, Value>> {
        let record = value.as_object()?;
        (record.get("version") == Some(&json!(1)) && record.get("x").is_some_and(Value::is_boolean))
            .then(|| json!({ "x": record["x"] }).as_object().cloned().unwrap_or_default())
    }

    fn store(folder: &Path) -> PreferenceStore {
        PreferenceStore::new(folder.join("p.json"), json!({ "x": false }).as_object().cloned().unwrap(), decode)
    }

    #[test]
    fn a_missing_damaged_or_refused_file_keeps_the_default_and_a_change_is_saved() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(store(folder.path()).get().unwrap(), *json!({ "x": false }).as_object().unwrap());
        std::fs::write(folder.path().join("p.json"), "{not json").unwrap();
        assert_eq!(store(folder.path()).get().unwrap()["x"], json!(false));
        std::fs::write(folder.path().join("p.json"), "{\"version\":2,\"x\":true}").unwrap();
        assert_eq!(store(folder.path()).get().unwrap()["x"], json!(false));
        let saved = store(folder.path());
        saved.set(json!({ "x": true }).as_object().cloned().unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(folder.path().join("p.json")).unwrap(), "{\"version\":1,\"x\":true}\n");
        assert_eq!(store(folder.path()).get().unwrap()["x"], json!(true));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(folder.path().join("p.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_folder_in_the_way_is_a_read_error_and_a_failed_write_keeps_the_old_value() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("p.json")).unwrap();
        let blocked = store(folder.path());
        let error = blocked.get().unwrap_err();
        assert_eq!(error.code.as_deref(), Some(if cfg!(windows) { "EACCES" } else { "EISDIR" }));
        let gone = store(&folder.path().join("missing-folder"));
        let failure = gone.set(json!({ "x": true }).as_object().cloned().unwrap()).unwrap_err();
        assert_eq!(failure.reference().as_deref(), Some("errno/ENOENT"));
        assert_eq!(gone.get().unwrap()["x"], json!(false));
    }
}
