//! File reads and writes with the failures of Node's `fs` (`readFile`, and `writeFileAtomically` of
//! src/backend/atomic-json-file.ts): the same steps, the same temporary name `<path>.<uuid>.tmp` (mode 0600), the
//! Windows retries for a held target and the same error texts and references. The steps themselves are
//! `codebot_services::fsutil`'s; only the error of the failed step is said in Node's words here.
use std::collections::HashSet;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use codebot_services::fsutil::is_held_target_error;

use super::fail::Failure;

const HELD_TARGET_WAITS_MS: [u64; 5] = [10, 50, 100, 250, 500];

static IN_PLACE_PATHS: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static IN_PLACE_WRITES: Mutex<()> = Mutex::new(());

/// What `readFile(path, "utf8")` gives.
pub enum Text {
    /// `ENOENT` (`isMissingFileError`).
    Missing,
    Failed(Failure),
    /// The text; bytes that are not UTF-8 become U+FFFD.
    Read(String),
}

pub fn read_text(path: &Path) -> Text {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Text::Missing,
        Err(error) => return Text::Failed(Failure::io(&error, "open", path)),
    };
    let mut bytes = Vec::new();
    match file.read_to_end(&mut bytes) {
        Ok(_) => Text::Read(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) => Text::Failed(Failure::io_bare(&error, "read")),
    }
}

fn is_kept_already(path: &Path) -> bool {
    let (Some(folder), Some(name), Ok(damaged)) = (path.parent(), path.file_name().and_then(|name| name.to_str()), std::fs::read(path)) else {
        return false;
    };
    let start = format!("{name}.corrupt-");
    std::fs::read_dir(folder).into_iter().flatten().flatten().any(|entry| {
        entry.file_name().to_str().is_some_and(|name| name.starts_with(&start)) && std::fs::read(entry.path()).is_ok_and(|kept| kept == damaged)
    })
}

pub fn keep_damaged_file(path: &Path) -> Result<(), Failure> {
    if is_kept_already(path) {
        return Ok(());
    }
    let mut kept = path.as_os_str().to_owned();
    kept.push(format!(".corrupt-{}", codebot_db::schema::now_millis()));
    match std::fs::copy(path, &kept) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(Failure::io(&error, "copyfile", path)),
        _ => Ok(()),
    }
}

/// `JSON.parse` of a read text: `None` for a `SyntaxError`.
pub fn parse_json(text: &str) -> Option<serde_json::Value> {
    serde_json::from_str(text).ok()
}

fn write_and_flush(path: &Path, content: &[u8]) -> Result<(), Failure> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| Failure::io(&error, "open", path))?;
    file.write_all(content).map_err(|error| Failure::io_bare(&error, "write"))?;
    file.sync_all().map_err(|error| Failure::io_bare(&error, "fsync"))
}

fn write_in_place(path: &Path, content: &[u8]) -> Result<(), Failure> {
    IN_PLACE_PATHS.lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_path_buf());
    let _serial = IN_PLACE_WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    write_and_flush(path, content)
}

/// `writeFileAtomically(path, content)`: a temporary file next to `path`, flushed, then renamed over it. The temporary
/// file is removed afterwards in every case.
pub fn write_atomically(path: &Path, content: &[u8]) -> Result<(), Failure> {
    if IN_PLACE_PATHS.lock().unwrap_or_else(PoisonError::into_inner).contains(path) {
        return write_in_place(path, content);
    }
    let mut name = path.file_name().map(|name| name.to_os_string()).unwrap_or_default();
    name.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let temporary = path.with_file_name(name);
    let result = (|| {
        write_and_flush(&temporary, content)?;
        let mut attempt = 0;
        loop {
            match std::fs::rename(&temporary, path) {
                Ok(()) => return Ok(()),
                Err(error) if !is_held_target_error(&error) => {
                    return Err(Failure::io_rename(&error, &temporary, path));
                }
                Err(_) => match HELD_TARGET_WAITS_MS.get(attempt) {
                    Some(ms) => std::thread::sleep(Duration::from_millis(*ms)),
                    None => return write_in_place(path, content),
                },
            }
            attempt += 1;
        }
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}

/// `writeJsonFileAtomically(path, value)`: `JSON.stringify(value)` and a line end.
pub fn write_json_atomically(path: &Path, value: &serde_json::Value) -> Result<(), Failure> {
    write_atomically(path, format!("{value}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_file_is_kept_beside_the_new_one() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.json");
        keep_damaged_file(&path).unwrap();
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
        std::fs::write(&path, "{half").unwrap();
        for _ in 0..3 {
            keep_damaged_file(&path).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        let mut texts = Vec::new();
        for entry in std::fs::read_dir(folder.path()).unwrap() {
            texts.push(std::fs::read_to_string(entry.unwrap().path()).unwrap());
        }
        assert_eq!(texts, ["{half", "{half"]);
    }

    #[test]
    fn reads_and_writes_like_node() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.json");
        assert!(matches!(read_text(&path), Text::Missing));
        write_json_atomically(&path, &serde_json::json!({ "version": 1, "rule": "x" })).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"version\":1,\"rule\":\"x\"}\n");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1, "no temporary file is left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::write(&path, [0xff, b'{']).unwrap();
        match read_text(&path) {
            Text::Read(text) => assert_eq!(text, "\u{fffd}{"),
            _ => panic!("the text is read"),
        }
        match read_text(folder.path()) {
            Text::Failed(failure) => {
                if cfg!(unix) {
                    assert_eq!(failure.message, "EISDIR: illegal operation on a directory, read");
                    assert_eq!(failure.reference.as_deref(), Some("errno/EISDIR"));
                }
            }
            _ => panic!("a folder is not a file"),
        }
        let gone = folder.path().join("missing").join("a.json");
        let failure = write_json_atomically(&gone, &serde_json::json!({})).unwrap_err();
        assert!(failure.message.starts_with("ENOENT: no such file or directory, open '"), "{}", failure.message);
        assert!(failure.message.ends_with(".tmp'"), "{}", failure.message);
        assert_eq!(failure.reference.as_deref(), Some("errno/ENOENT"));
    }
}
