//! The Node file calls of the agent store (`node:fs/promises` as `agent-store.ts` calls them), with Node's error
//! texts (`<CODE>: <text>, <call> '<path>'`). Every function blocks.
use crate::error::AgentError;
use crate::files::{io_failure, make_private_folder, node_error};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub type IoResult<T> = Result<T, AgentError>;

/// A Node file error as the channel error (its text and `errno/<CODE>`).
pub fn failure(error: io::Error, call: &str, path: &Path) -> AgentError {
    io_failure(node_error(error, call, Some(path), None))
}

/// The Node error code of a failure (`error.code`), from its text.
pub fn code(error: &AgentError) -> Option<&str> {
    let (name, _) = error.message.split_once(':')?;
    (name.len() > 1 && name.starts_with('E') && name.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')).then_some(name)
}

/// `mkdir(path, { recursive: true, mode: 0o700 })`.
pub fn mkdir(path: &Path) -> IoResult<()> {
    make_private_folder(path).map_err(io_failure)
}

/// The retry rule of `rm` with `maxRetries`: `EBUSY`, `EMFILE`, `ENFILE`, `ENOTEMPTY` and `EPERM`, after
/// `retryDelay * attempt` ms.
fn retryable(error: &io::Error) -> bool {
    if matches!(error.kind(), io::ErrorKind::ResourceBusy | io::ErrorKind::DirectoryNotEmpty) {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_TOO_MANY_OPEN_FILES, ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION, ERROR_BUSY,
        // ERROR_DIR_NOT_EMPTY, ERROR_PRIVILEGE_NOT_HELD.
        matches!(error.raw_os_error(), Some(4 | 5 | 32 | 33 | 145 | 170 | 1314))
    }
    #[cfg(not(windows))]
    {
        // EPERM, ENFILE, EMFILE (the same numbers on macOS and Linux).
        matches!(error.raw_os_error(), Some(1 | 23 | 24))
    }
}

fn remove_once(path: &Path, recursive: bool) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        if !recursive {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "is a directory"));
        }
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// `rm(path, { recursive, force: true, maxRetries, retryDelay })`: a missing path is no error; a symbolic link is
/// removed, not followed.
pub fn rm(path: &Path, recursive: bool, retries: u32, delay_ms: u64) -> IoResult<()> {
    let mut attempt = 0;
    loop {
        match remove_once(path, recursive) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) if attempt < retries && retryable(&error) => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(delay_ms * u64::from(attempt)));
            }
            Err(error) if error.kind() == io::ErrorKind::IsADirectory && error.raw_os_error().is_none() => {
                return Err(AgentError::new(format!(
                    "Path is a directory: rm returned EISDIR (is a directory) {}",
                    path.display()
                ))
                .with_reference("errno/ERR_FS_EISDIR"));
            }
            Err(error) => return Err(failure(error, "rm", path)),
        }
    }
}

/// `rm(path, { recursive: true, force: true })`.
pub fn rm_all(path: &Path) -> IoResult<()> {
    rm(path, true, 0, 0)
}

/// `rm(path, AGENT_FILES_REMOVAL)`: recursive, forced, 10 retries 150 ms apart.
pub fn rm_agent_files(path: &Path) -> IoResult<()> {
    rm(path, true, 10, 150)
}

/// `rm(path, { force: true })`.
pub fn rm_file(path: &Path) -> IoResult<()> {
    rm(path, false, 0, 0)
}

/// `writeFile(path, content, { flag: "wx", mode: 0o600 })`.
pub fn write_new(path: &Path, content: &[u8]) -> IoResult<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| failure(error, "open", path))?;
    file.write_all(content).map_err(|error| io_failure(node_error(error, "write", None, None)))
}

/// `readFile(path, "utf8")`.
pub fn read_text(path: &Path) -> IoResult<String> {
    crate::files::read_text(path).map_err(io_failure)
}

/// `rename(from, to)`.
pub fn rename(from: &Path, to: &Path) -> IoResult<()> {
    std::fs::rename(from, to).map_err(|error| io_failure(node_error(error, "rename", Some(from), Some(to))))
}

/// `lstat(path).isDirectory()`, false when the path is missing.
pub fn directory_exists(path: &Path) -> IoResult<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failure(error, "lstat", path)),
    }
}

/// `lstat(path).isFile()`, false when the path is missing.
pub fn file_exists(path: &Path) -> IoResult<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failure(error, "lstat", path)),
    }
}

/// `probeDirectory(path)`: `directoryExists`, or None (logged) when the check fails.
pub fn probe_directory(path: &Path) -> Option<bool> {
    match directory_exists(path) {
        Ok(found) => Some(found),
        Err(error) => {
            tracing::warn!(error = %error.message, "Could not check an agent directory during startup reconciliation.");
            None
        }
    }
}

/// One entry of `readdir(path, { withFileTypes: true })`.
pub struct Entry {
    pub name: String,
    pub file_type: std::fs::FileType,
}

/// `readdir(path, { withFileTypes: true })` (names that are not UTF-8 are skipped).
pub fn read_dir(path: &Path) -> IoResult<Vec<Entry>> {
    let entries = std::fs::read_dir(path).map_err(|error| failure(error, "scandir", path))?;
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| failure(error, "scandir", path))?;
        let Ok(name) = entry.file_name().into_string() else { continue };
        let file_type = entry.file_type().map_err(|error| failure(error, "scandir", path))?;
        found.push(Entry { name, file_type });
    }
    Ok(found)
}

/// `readlink(path)`.
pub fn read_link(path: &Path) -> IoResult<PathBuf> {
    std::fs::read_link(path).map_err(|error| failure(error, "readlink", path))
}

/// `realpath(path)`.
pub fn real_path(path: &Path) -> IoResult<PathBuf> {
    std::fs::canonicalize(path).map_err(|error| failure(error, "realpath", path))
}

/// `symlink(target, path)`.
pub fn symlink(target: &Path, path: &Path) -> IoResult<()> {
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, path);
    #[cfg(windows)]
    let made = if std::fs::metadata(path.parent().unwrap_or(path).join(target)).is_ok_and(|m| m.is_dir()) {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    };
    made.map_err(|error| io_failure(node_error(error, "symlink", Some(target), Some(path))))
}

/// `copyFile(from, to)`.
pub fn copy_file(from: &Path, to: &Path) -> IoResult<()> {
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|error| io_failure(node_error(error, "copyfile", Some(from), Some(to))))
}

/// `cp(from, to, { recursive: true, dereference: false, errorOnExist: true, force: false, verbatimSymlinks: true })`:
/// folders (with their mode), files (with their mode) and symbolic links as they are. An existing target is an error.
pub fn copy_tree(from: &Path, to: &Path) -> IoResult<()> {
    copy_tree_with(from, to, &mut |_| Ok(true))
}

/// [`copy_tree`] with `cp`'s `filter`: a path for which `keep` is false is not copied (nor what is under it).
pub fn copy_tree_with(from: &Path, to: &Path, keep: &mut dyn FnMut(&Path) -> IoResult<bool>) -> IoResult<()> {
    if !keep(from)? {
        return Ok(());
    }
    let metadata = std::fs::symlink_metadata(from).map_err(|error| failure(error, "lstat", from))?;
    if metadata.file_type().is_symlink() {
        if std::fs::symlink_metadata(to).is_ok() {
            return Err(exists(to));
        }
        let target = read_link(from)?;
        return symlink(&target, to);
    }
    if metadata.is_dir() {
        match std::fs::symlink_metadata(to) {
            Ok(existing) if !existing.is_dir() => return Err(exists(to)),
            Ok(_) => {}
            Err(_) => {
                std::fs::create_dir(to).map_err(|error| failure(error, "mkdir", to))?;
                std::fs::set_permissions(to, metadata.permissions()).map_err(|error| failure(error, "chmod", to))?;
            }
        }
        for entry in read_dir(from)? {
            copy_tree_with(&from.join(&entry.name), &to.join(&entry.name), keep)?;
        }
        return Ok(());
    }
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(exists(to));
    }
    copy_file(from, to)
}

/// `symlink(target, path, "dir")`.
#[cfg(windows)]
pub fn symlink_dir(target: &Path, path: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_dir(target, path)
}

/// `symlink(target, path, "dir")`.
#[cfg(unix)]
pub fn symlink_dir(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// `symlink(target, path, "junction")`: a junction to the absolute `target` (`mklink /J`, with no window).
#[cfg(windows)]
pub fn junction(target: &Path, path: &Path) -> IoResult<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let made = std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(path)
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    match made {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err(io_failure(node_error(io::Error::from_raw_os_error(1314), "symlink", Some(target), Some(path)))),
        Err(error) => Err(io_failure(node_error(error, "symlink", Some(target), Some(path)))),
    }
}

/// `symlink(target, path, "junction")`: a symbolic link outside Windows, as Node makes.
#[cfg(not(windows))]
pub fn junction(target: &Path, path: &Path) -> IoResult<()> {
    symlink(target, path)
}

/// `ERR_FS_CP_EEXIST`.
fn exists(path: &Path) -> AgentError {
    AgentError::new(format!("Target already exists: cp returned EEXIST ({} already exists)", path.display()))
        .with_reference("errno/ERR_FS_CP_EEXIST")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_folder_that_another_program_uses_is_busy() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("agent");
        mkdir(&path).unwrap();
        std::fs::write(path.join("f"), "x").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(path.join("f")).unwrap();
        assert_eq!(code(&rm_all(&path).unwrap_err()), Some("EBUSY"));
        drop(held);
        rm_all(&path).unwrap();
    }

    #[test]
    fn removal_and_texts() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a").join("b");
        mkdir(&path).unwrap();
        std::fs::write(path.join("f"), "x").unwrap();
        rm_agent_files(&folder.path().join("a")).unwrap();
        assert!(!folder.path().join("a").exists());
        rm_all(&folder.path().join("missing")).unwrap();
        let error = write_new(&folder.path().join("no").join("f"), b"").unwrap_err();
        assert!(error.message.starts_with("ENOENT: no such file or directory, open '"), "{}", error.message);
        assert_eq!(error.reference.as_deref(), Some("errno/ENOENT"));
        assert_eq!(code(&error), Some("ENOENT"));
        write_new(&folder.path().join("f"), b"1").unwrap();
        let again = write_new(&folder.path().join("f"), b"2").unwrap_err();
        assert_eq!(code(&again), Some("EEXIST"));
    }

    #[cfg(unix)]
    #[test]
    fn copies_keep_links_and_modes() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("s");
        std::fs::create_dir_all(source.join("d")).unwrap();
        std::fs::write(source.join("d").join("f"), "x").unwrap();
        std::fs::set_permissions(source.join("d").join("f"), std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("d/f", source.join("l")).unwrap();
        copy_tree(&source, &folder.path().join("t")).unwrap();
        assert_eq!(std::fs::read_link(folder.path().join("t").join("l")).unwrap(), PathBuf::from("d/f"));
        let mode = std::fs::metadata(folder.path().join("t").join("d").join("f")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert!(copy_tree(&source.join("d").join("f"), &folder.path().join("t").join("d").join("f")).is_err());
    }
}
