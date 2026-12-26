//! Restart after a crash or freeze.
//!
//! The app starts a watcher: its own program with [`WATCHER_FLAG`], in its own process group, with no window ([`app`]). The
//! agent host writes a heartbeat from a task of the async runtime that also asks the agent thread, so a blocked runtime
//! or agent thread stops it. The watcher ([`watch`]) restarts an app that is gone without a clean quit, or that has no
//! heartbeat for 30 minutes of awake time. The next start reads which agents worked and tells them to go on
//! ([`plan`]; the agent host sends the messages).
//!
//! All files are in `<data>/restart-guard/`, so there is one watcher for each app data folder. macOS only for now
//! ([`supported`]): the system parts are not tried on Windows and Linux.
pub mod app;
pub mod plan;
#[cfg(unix)]
pub mod system;
pub mod watch;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// The argument that makes the program of the app a watcher: `<program> --codebot-restart-watcher <data folder>`.
pub const WATCHER_FLAG: &str = "--codebot-restart-watcher";
/// The key of the switch "Restart after a crash or freeze" in the app behaviour file. On when it is not there.
pub const SETTING_KEY: &str = "restartAfterCrash";
const SETTINGS_FILE: &str = "codebot-app-behavior-preference-v1.json";
/// The run marker of the shell (`features/run_marker.rs`).
const RUN_MARKER_FILE: &str = "codebot-run-marker-v1.json";

pub const fn supported() -> bool {
    cfg!(target_os = "macos")
}

pub fn folder(data: &Path) -> PathBuf {
    data.join("restart-guard")
}

pub(crate) fn file(data: &Path, name: &str) -> PathBuf {
    folder(data).join(name)
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// The switch of the settings.
pub fn enabled(data: &Path) -> bool {
    let settings: Option<serde_json::Value> = read(&data.join(SETTINGS_FILE));
    settings.and_then(|settings| settings.get(SETTING_KEY).and_then(serde_json::Value::as_bool)).unwrap_or(true)
}

pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Writes a private file next to `path`, puts it on the disk and renames it over `path`, so a crash leaves the old or
/// the new file.
pub(crate) fn write(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    use std::io::Write as _;
    let content = serde_json::to_vec(value)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(&content)?;
    file.sync_data()?;
    drop(file);
    std::fs::rename(&temporary, path)
}
