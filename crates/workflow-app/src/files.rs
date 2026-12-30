//! The file rules of the TypeScript app: `writeFileAtomically` (src/backend/atomic-json-file.ts) and the reads of
//! `PreferenceStore` (src/main/preference-file.ts).
use crate::fail::{Failure, node_error_code};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The waits before a write in place when Windows holds the target (`HELD_TARGET_WAITS_MS`).
const HELD_TARGET_WAITS_MS: &[u64] = &[10, 50, 100, 250, 500];

fn write_and_flush(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(content)?;
    file.sync_all()
}

/// A failed file step, as Node reports it: `<CODE>: <text>, <syscall> '<path>'` (a rename adds ` -> '<target>'`).
#[derive(Debug)]
pub struct FileFailure {
    pub error: std::io::Error,
    pub syscall: &'static str,
    pub path: PathBuf,
    pub dest: Option<PathBuf>,
}

impl FileFailure {
    pub fn new(error: std::io::Error, syscall: &'static str, path: &Path) -> Self {
        Self { error, syscall, path: path.to_path_buf(), dest: None }
    }
}

impl From<FileFailure> for Failure {
    fn from(failure: FileFailure) -> Self {
        let (code, text) = node_error_code(&failure.error);
        let target = failure.dest.map(|dest| format!(" -> '{}'", dest.display())).unwrap_or_default();
        Failure::with_reference(
            format!("{code}: {text}, {} '{}'{target}", failure.syscall, failure.path.display()),
            format!("errno/{code}"),
        )
    }
}

/// `writeFileAtomically`: a temporary file `<path>.<uuid>.tmp` (mode 0600, flushed), then a rename over the target.
pub fn write_atomic(path: &Path, content: &[u8]) -> Result<(), FileFailure> {
    let temporary = PathBuf::from(format!("{}.{}.tmp", path.display(), uuid::Uuid::new_v4()));
    let result = (|| {
        write_and_flush(&temporary, content).map_err(|e| FileFailure::new(e, "open", &temporary))?;
        let mut attempt = 0;
        loop {
            match std::fs::rename(&temporary, path) {
                Ok(()) => return Ok(()),
                Err(error) if codebot_bridge::files::held_by_another_program(&error) => match HELD_TARGET_WAITS_MS.get(attempt) {
                    Some(wait) => std::thread::sleep(std::time::Duration::from_millis(*wait)),
                    None => return write_and_flush(path, content).map_err(|e| FileFailure::new(e, "open", path)),
                },
                Err(error) => {
                    return Err(FileFailure {
                        error,
                        syscall: "rename",
                        path: temporary.clone(),
                        dest: Some(path.to_path_buf()),
                    });
                }
            }
            attempt += 1;
        }
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}

/// `writeJsonFileAtomically`: `JSON.stringify(value)` and a new line.
pub fn write_json_atomic(path: &Path, value: &Value) -> Result<(), FileFailure> {
    write_atomic(path, format!("{}\n", crate::js::stringify(value)).as_bytes())
}

/// The read of `PreferenceStore.load`: `None` when the file is missing or is not JSON (the default stays). Other
/// failures are logged and also keep the default (the TypeScript app stops its start then; this app goes on).
pub fn read_preference(path: &Path) -> Option<Value> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(?path, %error, "a preference file could not be read; the defaults apply");
            return None;
        }
    };
    serde_json::from_str(&String::from_utf8_lossy(&bytes)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_atomic_write_leaves_only_the_target() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let path = dir.path().join("a.json");
        write_json_atomic(&path, &json!({ "version": 1, "b": [1] })).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), Some("{\"version\":1,\"b\":[1]}\n"));
        assert_eq!(std::fs::read_dir(dir.path()).map(Iterator::count).ok(), Some(1));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).map(|m| m.permissions().mode() & 0o777).ok();
            assert_eq!(mode, Some(0o600));
        }
        assert_eq!(read_preference(&path), Some(json!({ "version": 1, "b": [1] })));
        std::fs::write(&path, "{nope").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(read_preference(&path), None);
        assert_eq!(read_preference(&dir.path().join("missing.json")), None);
    }
}
