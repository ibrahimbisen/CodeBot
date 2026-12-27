pub mod app;
pub mod plan;
#[cfg(unix)]
pub mod system;
pub mod watch;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;

pub const WATCHER_FLAG: &str = "--codebot-restart-watcher";
pub const SETTING_KEY: &str = "restartAfterCrash";
pub const BACKGROUND_SETTING_KEY: &str = "backgroundEngine";
pub const BACKGROUND_ARGUMENT: &str = "--codebot-background";
pub const BACKGROUND_SERVICE_LABEL: &str = "app.codebot.desktop.engine";
const SETTINGS_FILE: &str = "codebot-app-behavior-preference-v1.json";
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

pub fn enabled(data: &Path) -> bool {
    let settings: Option<serde_json::Value> = read(&data.join(SETTINGS_FILE));
    settings.and_then(|settings| settings.get(SETTING_KEY).and_then(serde_json::Value::as_bool)).unwrap_or(true)
}

pub fn background_enabled(data: &Path) -> bool {
    let settings: Option<serde_json::Value> = read(&data.join(SETTINGS_FILE));
    settings.and_then(|settings| settings.get(BACKGROUND_SETTING_KEY).and_then(serde_json::Value::as_bool)).unwrap_or(false)
}

pub fn background_stopped(data: &Path) -> bool {
    data.join("background").join("stopped").exists()
}

#[cfg(unix)]
#[allow(unsafe_code)]
pub fn kickstart(label: &str) -> bool {
    let user = unsafe { libc::getuid() };
    std::process::Command::new("/bin/launchctl")
        .args(["kickstart", &format!("gui/{user}/{label}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub(crate) fn write(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    replace(path, value, true)
}

pub(crate) fn replace(path: &Path, value: &impl Serialize, durable: bool) -> std::io::Result<()> {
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
    if durable {
        file.sync_data()?;
    }
    drop(file);
    std::fs::rename(&temporary, path)
}
