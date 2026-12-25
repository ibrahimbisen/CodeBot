//! The files with secrets of a Claude process: its settings with the sign-in of the user, and its MCP servers
//! (`writeClaudeFlagSettings`, `writeClaudeMcpConfig` and `removeClaudeQueryFile`).
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const LEFT_OVER_AFTER: Duration = Duration::from_secs(60 * 60);

static OPEN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn open_files() -> MutexGuard<'static, Vec<PathBuf>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file that only the user can read. It goes when this value goes.
#[derive(Debug)]
pub(crate) struct PrivateFile(PathBuf);

impl PrivateFile {
    pub(crate) fn write(directory: &Path, name: &str, body: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
        remove_left_over_files(directory);
        let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
        let path = directory.join(format!("{name}-{}.json", super::new_uuid()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut out = options.open(&path)?;
        open_files().push(path.clone());
        let file = Self(path);
        out.write_all(body.as_bytes())?;
        Ok(file)
    }

    pub(crate) fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for PrivateFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        open_files().retain(|file| *file != self.0);
    }
}

/// The files that a crash of the app left.
fn remove_left_over_files(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    let open = open_files().clone();
    for path in entries.flatten().map(|entry| entry.path()) {
        let age = path.metadata().and_then(|data| data.modified()).ok().and_then(|at| at.elapsed().ok());
        let ours = path.extension().is_some_and(|extension| extension == "json") && !open.contains(&path);
        if ours && age.is_some_and(|age| age > LEFT_OVER_AFTER) {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn a_file_that_a_crash_left_goes_and_an_open_one_stays() {
        let folder = tempfile::tempdir().expect("folder");
        let old = |path: &Path| {
            let file = std::fs::File::options().write(true).open(path).expect("file");
            file.set_modified(SystemTime::now() - 2 * LEFT_OVER_AFTER).expect("time");
        };
        let open = PrivateFile::write(folder.path(), "chat/1", "{}").expect("open");
        old(&open.0);
        let left = folder.path().join("left.json");
        std::fs::write(&left, "{}").expect("left");
        old(&left);
        let fresh = folder.path().join("fresh.json");
        std::fs::write(&fresh, "{}").expect("fresh");

        let second = PrivateFile::write(folder.path(), "chat/1", "{}").expect("second");
        assert!(open.0.exists() && second.0.exists() && fresh.exists() && !left.exists());
        assert_ne!(open.path(), second.path());
        assert!(second.0.file_name().is_some_and(|name| name.to_string_lossy().starts_with("chat_1-")));

        let path = second.0.clone();
        drop(second);
        assert!(!path.exists());
    }
}
