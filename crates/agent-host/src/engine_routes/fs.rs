//! The `fs.*` ports of the thread lifecycle: the `node:fs/promises` calls of `thread-lifecycle.ts` and
//! `codex-archive-retries.ts` (the files `provider-handoffs/`, `provider-toolsets/`, `provider-work-steps/` and
//! `provider-archive-retries.json` in the app data folder), with Node's answers and error texts.
//!
//! The TypeScript calls wait (promises), so each answer waits too: the file call runs on a blocking thread and other
//! jobs of the agent thread run meanwhile. A failure is the error JSON of the contract (`rt-c.md`, item 6):
//! `{"kind":"Error","message":"ENOENT: no such file or directory, open '<path>'","code":"ENOENT"}`.
//!
//! Owner: AGENT-ENGINES.
use crate::files::{errno, node_error};
use crate::host::AgentHost;
use crate::ports::{Answer, PortRequest, PortResult};
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Every port of this part.
pub const PORTS: &[&str] = &["fs.mkdir", "fs.readFile", "fs.readdir", "fs.rename", "fs.rm", "fs.writeFile"];

/// Registers the `fs.*` ports in `scope`.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    ports.answer_async(scope, "fs.readFile", |request| later(request, |args| read_file(&path_arg(args, 0)?)));
    ports.answer_async(scope, "fs.writeFile", |request| {
        later(request, |args| write_file(&path_arg(args, 0)?, args.first_text(1), mode_of(args.get(2))))
    });
    ports.answer_async(scope, "fs.mkdir", |request| {
        later(request, |args| {
            let options = args.get(1);
            let recursive = options.get("recursive").and_then(Value::as_bool) == Some(true);
            mkdir(&path_arg(args, 0)?, recursive, mode_of(options))
        })
    });
    ports.answer_async(scope, "fs.rm", |request| {
        later(request, |args| {
            let options = args.get(1);
            let flag = |key: &str| options.get(key).and_then(Value::as_bool) == Some(true);
            rm(&path_arg(args, 0)?, flag("force"), flag("recursive"))
        })
    });
    ports.answer_async(scope, "fs.readdir", |request| later(request, |args| read_dir(&path_arg(args, 0)?)));
    ports.answer_async(scope, "fs.rename", |request| later(request, |args| rename(&path_arg(args, 0)?, &path_arg(args, 1)?)));
}

/// The arguments of one call, owned (the call runs on a blocking thread).
struct Args(Vec<Value>);

impl Args {
    fn get(&self, index: usize) -> &Value {
        self.0.get(index).unwrap_or(&Value::Null)
    }

    /// `String(value)` of a text argument (the file contents).
    fn first_text(&self, index: usize) -> String {
        match self.get(index) {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        }
    }
}

/// A file call on a blocking thread, as an answer that waits.
fn later(request: &mut PortRequest<'_>, work: impl FnOnce(&Args) -> Result<Value, String> + Send + 'static) -> Answer {
    let args = Args(request.args.to_vec());
    Answer::Later(Box::pin(async move {
        tokio::task::spawn_blocking(move || work(&args)).await.unwrap_or_else(|error| Err(plain_error(&error.to_string())))
    }))
}

/// A path argument. Node refuses a value that is no text (`ERR_INVALID_ARG_TYPE`).
fn path_arg(args: &Args, index: usize) -> Result<PathBuf, String> {
    match args.get(index) {
        Value::String(path) => Ok(PathBuf::from(path)),
        other => Err(error_json(
            "TypeError",
            &format!(
                "The \"path\" argument must be of type string or an instance of Buffer or URL. Received {}",
                received(other)
            ),
            Some("ERR_INVALID_ARG_TYPE"),
        )),
    }
}

/// Node's `Received ...` part of an argument error.
fn received(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(flag) => format!("type boolean ({flag})"),
        Value::Number(number) => format!("type number ({number})"),
        Value::Array(_) => "an instance of Array".into(),
        Value::Object(_) => "an instance of Object".into(),
        Value::String(text) => format!("type string ('{text}')"),
    }
}

/// The `mode` of an options object (a number), if any.
fn mode_of(options: &Value) -> Option<u32> {
    options.get("mode").and_then(Value::as_u64).and_then(|mode| u32::try_from(mode).ok())
}

/// The error JSON of the contract: `{kind, message, code?}`.
fn error_json(kind: &str, message: &str, code: Option<&str>) -> String {
    let mut error = json!({ "kind": kind, "message": message });
    if let Some(code) = code {
        error["code"] = json!(code);
    }
    error.to_string()
}

fn plain_error(message: &str) -> String {
    error_json("Error", message, None)
}

/// A failed system call in Node's words, with its `code`.
fn failure(error: io::Error, call: &str, path: Option<&Path>, target: Option<&Path>) -> String {
    let code = errno(&error).map(|(name, _)| name);
    let error = node_error(error, call, path, target);
    error_json("Error", &error.to_string(), code)
}

/// `readFile(path, "utf8")`.
fn read_file(path: &Path) -> PortResult {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|error| failure(error, "open", Some(path), None))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|error| failure(error, "read", None, None))?;
    Ok(json!(String::from_utf8_lossy(&bytes)))
}

/// `writeFile(path, text, { mode })`: a new file gets `mode`; an existing file keeps its own.
fn write_file(path: &Path, text: String, mode: Option<u32>) -> PortResult {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode.unwrap_or(0o666));
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options.open(path).map_err(|error| failure(error, "open", Some(path), None))?;
    file.write_all(text.as_bytes()).map_err(|error| failure(error, "write", None, None))?;
    Ok(Value::Null)
}

/// `mkdir(path, { recursive, mode })`. Recursive: the first folder that it made, or `undefined` when the folder was
/// there. Not recursive: `undefined`, or `EEXIST`.
fn mkdir(path: &Path, recursive: bool, mode: Option<u32>) -> PortResult {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(mode.unwrap_or(0o777));
    }
    #[cfg(not(unix))]
    let _ = mode;
    if !recursive {
        builder.create(path).map_err(|error| failure(error, "mkdir", Some(path), None))?;
        return Ok(Value::Null);
    }
    let first = first_missing(path);
    match std::fs::metadata(path) {
        Ok(found) if found.is_dir() => return Ok(Value::Null),
        Ok(_) => return Err(failure(io::Error::from_raw_os_error(EEXIST), "mkdir", Some(path), None)),
        Err(_) => {}
    }
    builder.create(path).map_err(|error| failure(error, "mkdir", Some(path), None))?;
    Ok(first.map_or(Value::Null, |made| json!(made.display().to_string())))
}

#[cfg(unix)]
const EEXIST: i32 = libc::EEXIST;
#[cfg(not(unix))]
const EEXIST: i32 = 183;

/// The highest folder of `path` that is not there (the one a recursive `mkdir` makes first).
fn first_missing(path: &Path) -> Option<PathBuf> {
    let mut first = None;
    let mut current = Some(path);
    while let Some(folder) = current {
        if folder.as_os_str().is_empty() || std::fs::symlink_metadata(folder).is_ok() {
            break;
        }
        first = Some(folder.to_path_buf());
        current = folder.parent();
    }
    first
}

/// `rm(path, { force, recursive })`: `force` ignores a missing path; a folder needs `recursive`
/// (`ERR_FS_EISDIR` otherwise).
fn rm(path: &Path, force: bool, recursive: bool) -> PortResult {
    let found = match std::fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(error) if force && error.kind() == io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(error) => return Err(failure(error, "lstat", Some(path), None)),
    };
    if found.is_dir() {
        if !recursive {
            return Err(error_json(
                "SystemError",
                &format!("Path is a directory: rm returned EISDIR (is a directory) {}", path.display()),
                Some("ERR_FS_EISDIR"),
            ));
        }
        return match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(Value::Null),
            Err(error) if force && error.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
            Err(error) => Err(failure(error, "rm", Some(path), None)),
        };
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(Value::Null),
        Err(error) if force && error.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
        Err(error) => Err(failure(error, "unlink", Some(path), None)),
    }
}

/// `readdir(path, { withFileTypes: true })` as `[{name, isFile}]`, in libuv's order (byte order of the names).
fn read_dir(path: &Path) -> PortResult {
    let entries = std::fs::read_dir(path).map_err(|error| failure(error, "scandir", Some(path), None))?;
    let mut found: Vec<(Vec<u8>, String, bool)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| failure(error, "scandir", Some(path), None))?;
        let name = entry.file_name();
        let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        let text = name.to_string_lossy().into_owned();
        found.push((name_bytes(&name), text, is_file));
    }
    found.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(Value::Array(found.into_iter().map(|(_, name, is_file)| json!({ "name": name, "isFile": is_file })).collect()))
}

#[cfg(unix)]
fn name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    name.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    name.to_string_lossy().as_bytes().to_vec()
}

/// `rename(from, to)`.
fn rename(from: &Path, to: &Path) -> PortResult {
    std::fs::rename(from, to).map_err(|error| failure(error, "rename", Some(from), Some(to)))?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let folder = std::env::temp_dir().join(format!("codebot-engine-fs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn error_of(result: PortResult) -> Value {
        serde_json::from_str(&result.unwrap_err()).unwrap()
    }

    #[test]
    fn read_and_write_answer_like_node() {
        let folder = temp();
        let file = folder.join("a.json");
        let missing = error_of(read_file(&file));
        assert_eq!(missing["kind"], "Error");
        assert_eq!(missing["code"], "ENOENT");
        assert_eq!(missing["message"], format!("ENOENT: no such file or directory, open '{}'", file.display()));
        assert_eq!(write_file(&file, "x\u{e9}".into(), Some(0o600)), Ok(Value::Null));
        assert_eq!(read_file(&file), Ok(json!("x\u{e9}")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let folder_read = error_of(read_file(&folder));
        if cfg!(windows) {
            assert_eq!(folder_read["code"], "EACCES");
        } else {
            assert_eq!(folder_read["code"], "EISDIR");
            assert_eq!(folder_read["message"], "EISDIR: illegal operation on a directory, read");
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn mkdir_answers_the_first_folder_it_made() {
        let folder = temp();
        let deep = folder.join("a").join("b");
        assert_eq!(mkdir(&deep, true, Some(0o700)), Ok(json!(folder.join("a").display().to_string())));
        assert_eq!(mkdir(&deep, true, Some(0o700)), Ok(Value::Null));
        let exists = error_of(mkdir(&deep, false, None));
        assert_eq!(exists["code"], "EEXIST");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn rm_readdir_and_rename() {
        let folder = temp();
        assert_eq!(rm(&folder.join("none"), true, false), Ok(Value::Null));
        assert_eq!(error_of(rm(&folder.join("none"), false, false))["code"], "ENOENT");
        std::fs::write(folder.join("b"), "1").unwrap();
        std::fs::write(folder.join("B"), "1").unwrap();
        std::fs::create_dir(folder.join("a")).unwrap();
        let listed = read_dir(&folder).unwrap();
        let names: Vec<&str> = listed.as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        if names.len() == 3 {
            assert_eq!(names, ["B", "a", "b"], "byte order");
            assert_eq!(listed[1]["isFile"], false);
        }
        assert_eq!(error_of(rm(&folder.join("a"), true, false))["code"], "ERR_FS_EISDIR");
        assert_eq!(rename(&folder.join("b"), &folder.join("c")), Ok(Value::Null));
        let gone = error_of(rename(&folder.join("b"), &folder.join("d")));
        assert_eq!(
            gone["message"],
            format!("ENOENT: no such file or directory, rename '{}' -> '{}'", folder.join("b").display(), folder.join("d").display())
        );
        assert_eq!(rm(&folder.join("c"), true, false), Ok(Value::Null));
        assert_eq!(error_of(read_dir(&folder.join("none")))["code"], "ENOENT");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
