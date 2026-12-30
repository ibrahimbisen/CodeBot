//! Node-style file helpers shared by the host's stores: atomic JSON writes (`writeFileAtomically` of
//! `src/backend/atomic-json-file.ts`), the stored-file reads (`parseStoredJson`, `isEmptyStoredFile`,
//! `readVersionedJsonFile` of `versioned-json-store.ts`, `readPreferenceFile` of `src/main/preference-file.ts`) and
//! Node's fs error texts (`EACCES: permission denied, open '<path>'`).
//!
//! Owner: REV-THREADS (shared: the agent store of RT-WIRE3 uses them too). Every function blocks: call it from a
//! blocking thread.
use crate::error::AgentError;
use codebot_runtime::js_text::js_trim;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

// ---------- Node's error texts ----------

/// Node's name and text of a system error (libuv's `uv_err_name` and `uv_strerror`): from the error number where it
/// means the same on every Unix, else from the error's kind. None for an error that did not come from the system.
pub fn errno(error: &io::Error) -> Option<(&'static str, &'static str)> {
    let number = error.raw_os_error()?;
    unix_errno(number).or_else(|| kind_errno(error.kind()))
}

/// The error numbers 1 to 34 are the same on Linux and macOS (except 11). EPERM and EACCES are both
/// `PermissionDenied`, so the number tells them apart.
#[cfg(unix)]
fn unix_errno(number: i32) -> Option<(&'static str, &'static str)> {
    Some(match number {
        1 => ("EPERM", "operation not permitted"),
        2 => ("ENOENT", "no such file or directory"),
        4 => ("EINTR", "interrupted system call"),
        5 => ("EIO", "i/o error"),
        9 => ("EBADF", "bad file descriptor"),
        12 => ("ENOMEM", "not enough memory"),
        13 => ("EACCES", "permission denied"),
        16 => ("EBUSY", "resource busy or locked"),
        17 => ("EEXIST", "file already exists"),
        18 => ("EXDEV", "cross-device link not permitted"),
        20 => ("ENOTDIR", "not a directory"),
        21 => ("EISDIR", "illegal operation on a directory"),
        22 => ("EINVAL", "invalid argument"),
        23 => ("ENFILE", "file table overflow"),
        24 => ("EMFILE", "too many open files"),
        26 => ("ETXTBSY", "text file is busy"),
        27 => ("EFBIG", "file too large"),
        28 => ("ENOSPC", "no space left on device"),
        30 => ("EROFS", "read-only file system"),
        31 => ("EMLINK", "too many links"),
        _ => return None,
    })
}

#[cfg(not(unix))]
fn unix_errno(number: i32) -> Option<(&'static str, &'static str)> {
    codebot_bridge::files::windows_errno(number)
}

/// The kinds of the numbers that differ between systems (and every Windows error).
fn kind_errno(kind: io::ErrorKind) -> Option<(&'static str, &'static str)> {
    use io::ErrorKind as Kind;
    Some(match kind {
        Kind::PermissionDenied => ("EACCES", "permission denied"),
        Kind::NotFound => ("ENOENT", "no such file or directory"),
        Kind::AlreadyExists => ("EEXIST", "file already exists"),
        Kind::StorageFull => ("ENOSPC", "no space left on device"),
        Kind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        Kind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        Kind::NotADirectory => ("ENOTDIR", "not a directory"),
        Kind::DirectoryNotEmpty => ("ENOTEMPTY", "directory not empty"),
        Kind::ResourceBusy => ("EBUSY", "resource busy or locked"),
        Kind::QuotaExceeded => ("EDQUOT", "disk quota exceeded"),
        Kind::FileTooLarge => ("EFBIG", "file too large"),
        Kind::InvalidFilename => ("ENAMETOOLONG", "name too long"),
        Kind::CrossesDevices => ("EXDEV", "cross-device link not permitted"),
        Kind::ExecutableFileBusy => ("ETXTBSY", "text file is busy"),
        Kind::TooManyLinks => ("EMLINK", "too many links"),
        Kind::Interrupted => ("EINTR", "interrupted system call"),
        Kind::OutOfMemory => ("ENOMEM", "not enough memory"),
        _ => return None,
    })
}

/// A failed file call in Node's words (`uvException`): `<CODE>: <text>, <call>[ '<path>'][ -> '<target>']`. An error
/// that did not come from the system keeps its text. The kind stays.
pub fn node_error(error: io::Error, call: &str, path: Option<&Path>, target: Option<&Path>) -> io::Error {
    let Some((name, text)) = errno(&error) else { return error };
    let mut message = format!("{name}: {text}, {call}");
    if let Some(path) = path {
        message.push_str(&format!(" '{}'", path.display()));
    }
    if let Some(target) = target {
        message.push_str(&format!(" -> '{}'", target.display()));
    }
    io::Error::new(error.kind(), message)
}

/// The error of a channel for a failed file call: Node's text, with the reference `errno/<CODE>` that
/// `errorReference` finds in it.
pub fn io_failure(error: io::Error) -> AgentError {
    AgentError::new(error.to_string())
}

// ---------- small JavaScript values ----------

/// `randomUUID()`: a lowercase version 4 UUID.
pub fn random_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// `isUuidV4` of `@codebot/contracts/validation` (either case).
pub fn is_uuid_v4(value: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN
        .get_or_init(|| {
            Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$").expect("pattern")
        })
        .is_match(value)
}

/// `toLocaleLowerCase()` / `toLowerCase()`: the full Unicode mapping with the final sigma rule, as V8 does.
pub fn js_lower(text: &str) -> String {
    text.to_lowercase()
}

/// A JavaScript number as JSON: an integer prints without a fraction (`JSON.stringify(2)` is `2`, not `2.0`);
/// `NaN` and the infinities are `null`.
pub fn json_number(number: f64) -> Value {
    if number.is_finite() && number == number.trunc() && number.abs() < 9_007_199_254_740_992.0 {
        Value::from(number as i64)
    } else if number.is_finite() {
        serde_json::Number::from_f64(number).map_or(Value::Null, Value::Number)
    } else {
        Value::Null
    }
}

/// `JSON.stringify(value)` of a parsed JSON value. `serde_json` writes the same text for the values the stores keep
/// (strings, integers, booleans, null, arrays, objects in insertion order).
pub fn json_text(value: &Value) -> String {
    value.to_string()
}

// ---------- reading stored files ----------

/// `isEmptyStoredFile`: nothing but NUL characters and JavaScript white space.
pub fn is_empty_stored_file(contents: &str) -> bool {
    js_trim(&contents.replace('\0', "")).is_empty()
}

/// `JSON.parse(contents)`, after a byte order mark when `strip_bom` (the stores that skip it). None for text that is
/// not JSON (the `SyntaxError`).
pub fn parse_json(contents: &str, strip_bom: bool) -> Option<Value> {
    let text = if strip_bom { contents.strip_prefix('\u{feff}').unwrap_or(contents) } else { contents };
    js_json_parse(text).ok()
}

/// `String.prototype.localeCompare` with no locale and no options: the ICU root collation, as V8 compares with the
/// default locale (the root order for English and the other locales that do not tailor Latin text).
pub fn locale_compare(left: &str, right: &str) -> std::cmp::Ordering {
    use icu_collator::options::CollatorOptions;
    use icu_collator::{Collator, CollatorBorrowed};
    static ROOT: std::sync::LazyLock<Option<CollatorBorrowed<'static>>> =
        std::sync::LazyLock::new(|| Collator::try_new(Default::default(), CollatorOptions::default()).ok());
    match ROOT.as_ref() {
        Some(collator) => collator.compare(left, right),
        None => left.encode_utf16().cmp(right.encode_utf16()),
    }
}

/// `JSON.parse(text)` of a text that `JSON.stringify` wrote. A JS string can hold a lone UTF-16 surrogate (text cut
/// inside an emoji with `.slice`, as the agent preview is): `JSON.stringify` writes it as the escape `\udXXX`, which
/// `JSON.parse` reads back and serde_json refuses. A refused text is read again with U+FFFD in place of each lone
/// surrogate escape (`codebot_db::line_json`), the nearest Rust string; the error is that of the first read.
pub fn js_json_parse(text: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(text).or_else(|first| {
        codebot_db::line_json::replace_lone_surrogates(text)
            .and_then(|fixed| serde_json::from_str(&fixed).ok())
            .ok_or(first)
    })
}

/// `parseStoredJson(path, contents, decode)`: the JSON value (a byte order mark first is skipped) given to `decode`,
/// or the error `error.storage.unreadableFile` naming the file.
pub fn parse_stored_json<T>(
    path: &Path,
    contents: &str,
    decode: impl FnOnce(Value) -> Result<T, AgentError>,
) -> Result<T, AgentError> {
    let Some(value) = parse_json(contents, true) else {
        let shown = path.display().to_string();
        return Err(AgentError::new(crate::texts::text_with(
            "error.storage.unreadableFile",
            &[("path", crate::texts::Param::Text(&shown))],
        )));
    };
    decode(value)
}

/// `readFile(path, "utf8")`: the text (invalid UTF-8 becomes U+FFFD, as Node decodes it), or Node's error.
pub fn read_text(path: &Path) -> io::Result<String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        // Node opens first, then reads: a folder opens and fails to read.
        Err(error) if error.kind() == io::ErrorKind::IsADirectory => Err(node_error(error, "read", None, None)),
        Err(error) => Err(node_error(error, "open", Some(path), None)),
    }
}

/// `setAsideDamagedFile`: renames the file to `<file>.corrupt-<ms>`; a failure is ignored.
pub fn set_aside_damaged_file(path: &Path) {
    let mut target = path.as_os_str().to_owned();
    target.push(format!(".corrupt-{}", codebot_db::schema::now_millis()));
    let _ = std::fs::rename(path, PathBuf::from(target));
}

/// The result of `readVersionedJsonFile`.
#[derive(Debug, Clone, PartialEq)]
pub struct VersionedLoad<T> {
    pub value: Option<T>,
    /// Where the next write goes: the file, or `<file>.v<current>` when the file is from a newer app.
    pub write_path: PathBuf,
}

/// `versionedJsonFallbackPath(path, version)`.
pub fn versioned_fallback_path(path: &Path, version: f64) -> PathBuf {
    let mut fallback = path.as_os_str().to_owned();
    fallback.push(format!(".v{}", crate::texts::js_number(version)));
    PathBuf::from(fallback)
}

enum OneFile<T> {
    Missing,
    Unreadable,
    Kept,
    Loaded(T),
    Damaged,
}

/// `readVersionedJsonFile(path, format)`. `decode(version, file)` is the release step of that version: None when the
/// format has no such release or the file does not fit it. A file from a newer app is kept as it is, and the store
/// reads and writes `<file>.v<current>`; a damaged file is set aside.
pub fn read_versioned<T>(
    path: &Path,
    current: f64,
    decode: impl Fn(f64, &Map<String, Value>) -> Option<T>,
) -> VersionedLoad<T> {
    match read_one(path, current, &decode) {
        OneFile::Kept | OneFile::Unreadable => {
            let fallback = versioned_fallback_path(path, current);
            let value = match read_one(&fallback, current, &decode) {
                OneFile::Loaded(value) => Some(value),
                _ => None,
            };
            VersionedLoad { value, write_path: fallback }
        }
        OneFile::Loaded(value) => VersionedLoad { value: Some(value), write_path: path.to_path_buf() },
        OneFile::Missing | OneFile::Damaged => VersionedLoad { value: None, write_path: path.to_path_buf() },
    }
}

fn read_one<T>(path: &Path, current: f64, decode: &impl Fn(f64, &Map<String, Value>) -> Option<T>) -> OneFile<T> {
    let contents = match read_text(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return OneFile::Missing,
        Err(_) => return OneFile::Unreadable,
    };
    let parsed = if is_empty_stored_file(&contents) { None } else { parse_json(&contents, true) };
    let file = parsed.as_ref().and_then(Value::as_object);
    let version = file.and_then(|file| file.get("version")).and_then(Value::as_f64);
    if version.is_some_and(|version| version > current) {
        return OneFile::Kept;
    }
    if let (Some(file), Some(version)) = (file, version)
        && let Some(value) = decode(version, file)
    {
        return OneFile::Loaded(value);
    }
    set_aside_damaged_file(path);
    OneFile::Damaged
}

/// `readPreferenceFile(path, decode)` inside a store's `load()`: the decoded value; `Ok(None)` for a missing file and
/// for text that is not JSON (both are ignored by every preference store) and when `decode` refuses the file; an
/// error for a file that cannot be read.
pub fn read_preference<T>(path: &Path, decode: impl FnOnce(&Value) -> Option<T>) -> Result<Option<T>, AgentError> {
    let contents = match read_text(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_failure(error)),
    };
    // `JSON.parse` of the raw text: here a byte order mark is a `SyntaxError`, so the store starts empty.
    Ok(parse_json(&contents, false).and_then(|value| decode(&value)))
}

// ---------- writing ----------

/// `HELD_TARGET_WAITS_MS`: Windows can refuse a rename while another program holds the target.
const HELD_TARGET_WAITS_MS: [u64; 5] = [10, 50, 100, 250, 500];

/// The paths written in place since a rename over them failed (`inPlacePaths`).
fn in_place_paths() -> &'static Mutex<HashSet<PathBuf>> {
    static PATHS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    PATHS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Keeps the in-place writes in order (`inPlaceWrites`).
fn in_place_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// `writeAndFlush`: open (`w`, mode 0600 for a new file), write, `fsync`, close.
fn write_and_flush(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| node_error(error, "open", Some(path), None))?;
    file.write_all(content).map_err(|error| node_error(error, "write", None, None))?;
    file.sync_all().map_err(|error| node_error(error, "fsync", None, None))?;
    Ok(())
}

fn write_in_place(path: &Path, content: &[u8]) -> io::Result<()> {
    in_place_paths().lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_path_buf());
    let _order = in_place_lock().lock().unwrap_or_else(PoisonError::into_inner);
    write_and_flush(path, content)
}

/// `mkdir(folder, { recursive: true, mode: 0o700 })`: the folders it makes are private.
pub fn make_private_folder(folder: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(folder).map_err(|error| node_error(error, "mkdir", Some(folder), None))
}

/// `writeFileAtomically(path, content, { createDirectory })`: written to `<path>.<uuid>.tmp` (mode 0600), flushed to
/// disk and renamed over `path`; the temporary file is removed after a failure. On Windows a held target is tried
/// again after 10, 50, 100, 250 and 500 ms, then written in place (and that path is written in place from then on).
pub fn write_file_atomically(path: &Path, content: &[u8], create_directory: bool) -> io::Result<()> {
    if create_directory && let Some(folder) = path.parent().filter(|folder| !folder.as_os_str().is_empty()) {
        make_private_folder(folder)?;
    }
    if in_place_paths().lock().unwrap_or_else(PoisonError::into_inner).contains(path) {
        return write_in_place(path, content);
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", random_uuid()));
    let temporary = PathBuf::from(temporary);
    let outcome = write_then_rename(&temporary, path, content);
    // `rm(temporaryPath, { force: true })`, always: after a rename nothing is left to remove.
    let _ = std::fs::remove_file(&temporary);
    outcome
}

fn write_then_rename(temporary: &Path, path: &Path, content: &[u8]) -> io::Result<()> {
    write_and_flush(temporary, content)?;
    let mut waits = HELD_TARGET_WAITS_MS.iter();
    loop {
        match std::fs::rename(temporary, path) {
            Ok(()) => return Ok(()),
            Err(error) if codebot_bridge::files::held_by_another_program(&error) => match waits.next() {
                Some(wait) => std::thread::sleep(std::time::Duration::from_millis(*wait)),
                None => return write_in_place(path, content),
            },
            Err(error) => return Err(node_error(error, "rename", Some(temporary), Some(path))),
        }
    }
}

/// `writeJsonFileAtomically(path, value)`: `JSON.stringify(value)` and a line end.
pub fn write_json_atomically(path: &Path, value: &Value, create_directory: bool) -> io::Result<()> {
    write_file_atomically(path, format!("{}\n", json_text(value)).as_bytes(), create_directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn node_texts_of_file_errors() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("nope").join("file.json");
        let error = write_json_atomically(&missing, &json!({ "version": 1 }), false).unwrap_err();
        let text = error.to_string();
        assert!(text.starts_with(&format!("ENOENT: no such file or directory, open '{}.", missing.display())), "{text}");
        assert!(text.ends_with(".tmp'"), "{text}");
        assert_eq!(io_failure(error).reference.as_deref(), Some("errno/ENOENT"));
        let read = read_text(folder.path()).unwrap_err();
        #[cfg(unix)]
        assert_eq!(read.to_string(), "EISDIR: illegal operation on a directory, read");
        #[cfg(windows)]
        assert!(read.to_string().starts_with("EACCES"), "{read}");
    }

    #[cfg(windows)]
    #[test]
    fn a_save_waits_while_another_program_holds_the_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.json");
        write_json_atomically(&path, &json!(1), false).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            drop(held);
        });
        write_json_atomically(&path, &json!(2), false).unwrap();
        release.join().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "2\n");
    }

    #[test]
    fn atomic_write_makes_a_private_file_and_leaves_no_temporary() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("deep").join("a.json");
        write_json_atomically(&path, &json!({ "version": 2, "a": "é\u{2028}" }), true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"version\":2,\"a\":\"é\u{2028}\"}\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn versioned_reads() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("s.json");
        let decode = |version: f64, file: &Map<String, Value>| (version == 1.0).then(|| file.get("x").cloned());
        assert_eq!(read_versioned(&path, 1.0, decode), VersionedLoad { value: None, write_path: path.clone() });
        std::fs::write(&path, "\u{feff}{\"version\":1,\"x\":3}").unwrap();
        assert_eq!(read_versioned(&path, 1.0, decode).value, Some(Some(json!(3))));
        std::fs::write(&path, "{\"version\":5}").unwrap();
        let kept = read_versioned(&path, 1.0, decode);
        assert_eq!(kept.write_path, folder.path().join("s.json.v1"));
        assert!(path.exists());
        std::fs::write(&path, "\0\0 \n").unwrap();
        assert_eq!(read_versioned(&path, 1.0, decode).value, None);
        assert!(!path.exists(), "an empty file is set aside");
        let names: Vec<String> =
            std::fs::read_dir(folder.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert!(names.iter().any(|name| name.starts_with("s.json.corrupt-")), "{names:?}");
    }

    #[test]
    fn preference_reads() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("p.json");
        assert_eq!(read_preference(&path, |v| Some(v.clone())).unwrap(), None);
        std::fs::write(&path, "\u{feff}{\"version\":1}").unwrap();
        assert_eq!(read_preference(&path, |v| Some(v.clone())).unwrap(), None, "a byte order mark is a SyntaxError");
        std::fs::write(&path, "{\"version\":1}").unwrap();
        assert_eq!(read_preference(&path, |v| Some(v.clone())).unwrap(), Some(json!({ "version": 1 })));
        let error = read_preference(folder.path(), |v| Some(v.clone())).unwrap_err();
        #[cfg(unix)]
        assert_eq!(error.message, "EISDIR: illegal operation on a directory, read");
        #[cfg(windows)]
        assert!(error.message.starts_with("EACCES"), "{}", error.message);
    }

    #[test]
    fn values() {
        assert!(is_uuid_v4("0F3B1C2D-1A2B-4C3D-8E4F-0123456789AB"));
        assert!(!is_uuid_v4("0f3b1c2d-1a2b-5c3d-8e4f-0123456789ab"));
        assert!(is_uuid_v4(&random_uuid()));
        assert_eq!(json_number(3.0).to_string(), "3");
        assert_eq!(json_number(1.5).to_string(), "1.5");
        assert_eq!(js_lower("ΟΔΟΣ"), "οδο\u{3c2}");
        assert!(is_empty_stored_file("\0 \u{feff}\n"));
    }
}
