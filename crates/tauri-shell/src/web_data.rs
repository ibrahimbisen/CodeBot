//! The web data of the windows (local storage, IndexedDB, cookies, caches) in the test mode (`shell::test_mode`).
//! Electron keeps the storage of its renderers in the `--user-data-dir` folder, so every data folder of the end-to-end
//! harness has its own and a relaunch on the same folder finds it again. WebKit keeps it per app instead
//! (`~/Library/WebKit/<app>`), for every run. So in the test mode every window (main, chat, overlay, migration
//! progress) uses a store of the data folder (`CODEBOT_USER_DATA`):
//! - macOS 14 and later, Windows: the web view profile whose identifier is the UUID v5 of the data folder path (URL
//!   namespace; `WKWebsiteDataStore(forIdentifier:)`, a WebView2 profile);
//! - macOS before 14, which has no stores of an app's own: no kept data (incognito);
//! - Linux: the folder `tauri-web-data` in the data folder (the WebKitGTK data of the windows).
//!
//! The log gives the store once. With `CODEBOT_SHELL_TEST_DROP_WEB_DATA=1` too, the quit (`quit.rs`) closes every
//! window, waits until they are gone (at most 2 s), and removes the store; the log gives the time and, when the store
//! stays, the windows that were still open.
//! Outside the test mode the windows keep the default store of the system web view.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, Runtime, WebviewWindowBuilder};
use uuid::Uuid;

/// The switch that removes the store of the test run at its quit.
pub const DROP_ENV: &str = "CODEBOT_SHELL_TEST_DROP_WEB_DATA";
/// The folder of the windows' web data in the data folder (Linux).
pub const FOLDER_NAME: &str = "tauri-web-data";
/// The waits before each try to remove the store: the system web view lets a store go shortly after its last
/// window is closed.
const REMOVE_WAITS_MS: [u64; 7] = [0, 50, 100, 200, 400, 800, 1600];
/// How long the drop waits for the closed windows to be gone (a web view that still lives keeps its store in use).
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// The time between two looks at the windows while they close.
const CLOSE_STEP: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Store {
    /// A web view profile of the data folder (macOS 14 and later, Windows).
    Profile(Uuid),
    /// A folder of the data folder (Linux).
    Folder(PathBuf),
    /// Nothing is kept (macOS before 14).
    Incognito,
}

/// What the system web view can give the windows of one data folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Profiles,
    /// Linux only.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Folders,
    Nothing,
}

/// The profile identifier of a data folder: the same folder gives the same identifier at every launch.
pub fn profile_id(folder: &Path) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_URL, folder.as_os_str().as_encoded_bytes())
}

/// The store of the windows of `folder`.
pub fn choose(folder: &Path, support: Support) -> Store {
    match support {
        Support::Profiles => Store::Profile(profile_id(folder)),
        Support::Folders => Store::Folder(folder.join(FOLDER_NAME)),
        Support::Nothing => Store::Incognito,
    }
}

/// The support of this system.
fn support() -> Support {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSOperatingSystemVersion, NSProcessInfo};
        let sonoma = NSOperatingSystemVersion { majorVersion: 14, minorVersion: 0, patchVersion: 0 };
        if NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(sonoma) {
            Support::Profiles
        } else {
            Support::Nothing
        }
    }
    #[cfg(windows)]
    {
        Support::Profiles
    }
    #[cfg(target_os = "linux")]
    {
        Support::Folders
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        Support::Nothing
    }
}

/// The data folder of the windows: `CODEBOT_USER_DATA` (the harness gives it), else the app's data folder, with its
/// links resolved, so `/var/...` and `/private/var/...` give one store.
fn data_folder<R: Runtime>(app: &AppHandle<R>) -> PathBuf {
    let folder = match std::env::var_os("CODEBOT_USER_DATA").filter(|value| !value.is_empty()) {
        Some(folder) => PathBuf::from(folder),
        None => app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir().join("codebot-tauri-shell")),
    };
    resolved(folder)
}

/// The path with its links resolved; for a folder that is not there yet, its parent's (the same store before and after
/// the folder is made).
fn resolved(folder: PathBuf) -> PathBuf {
    if let Ok(path) = std::fs::canonicalize(&folder) {
        return path;
    }
    match (folder.parent(), folder.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent).map(|parent| parent.join(name)).unwrap_or(folder),
        _ => folder,
    }
}

/// The store of the windows: `None` outside the test mode. Chosen at the first window and written to the log once.
pub fn store<R: Runtime>(app: &AppHandle<R>) -> Option<&'static Store> {
    static STORE: OnceLock<Option<Store>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            if !crate::shell::test_mode() {
                return None;
            }
            let folder = data_folder(app);
            let store = choose(&folder, support());
            match &store {
                Store::Profile(id) => {
                    tracing::info!(profile = %id, ?folder, "test mode: the web data profile of the data folder")
                }
                Store::Folder(path) => tracing::info!(?path, "test mode: the web data folder of the data folder"),
                Store::Incognito => tracing::info!(?folder, "test mode: no web data is kept (macOS before 14)"),
            }
            Some(store)
        })
        .as_ref()
}

/// Gives a window the store of the test mode.
pub fn apply<'a, R: Runtime, M: Manager<R>>(
    app: &AppHandle<R>,
    builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
    match store(app) {
        #[cfg(any(target_os = "macos", windows))]
        Some(Store::Profile(id)) => builder.profile_identifier(*id.as_bytes()),
        Some(Store::Folder(path)) => builder.data_directory(path.clone()),
        Some(Store::Incognito) => builder.incognito(true),
        _ => builder,
    }
}

/// The values that turn the drop on: the true values of the app's other switches.
pub fn drop_asked_from(value: Option<&str>) -> bool {
    crate::shell::test_mode_from(value)
}

static DROP_BEGUN: AtomicBool = AtomicBool::new(false);

/// True once: for the quit of a test run that asked for the drop and has a store to remove.
pub fn begin_drop<R: Runtime>(app: &AppHandle<R>) -> bool {
    crate::shell::test_mode()
        && drop_asked_from(std::env::var(DROP_ENV).ok().as_deref())
        && matches!(store(app), Some(Store::Profile(_) | Store::Folder(_)))
        && !DROP_BEGUN.swap(true, Ordering::SeqCst)
}

/// Closes every window and waits until they are gone (a store in use cannot be removed), then removes the store.
#[cfg_attr(not(any(debug_assertions, feature = "test-mode")), allow(dead_code))]
pub async fn drop_store(app: &AppHandle) {
    let Some(store) = store(app) else { return };
    let started = Instant::now();
    crate::overlays::shutdown(app);
    let open = close_windows(app).await;
    if !open.is_empty() {
        tracing::warn!(?open, "test mode: windows were still open at the web data drop");
    }
    let removed = match store {
        Store::Profile(id) => remove_profile(app, *id).await,
        Store::Folder(path) => remove_folder(path).await,
        Store::Incognito => Ok(()),
    };
    let ms = started.elapsed().as_millis();
    match removed {
        Ok(()) => tracing::info!(?store, ?ms, "test mode: the web data was removed"),
        Err(error) => {
            let open: Vec<String> = app.webview_windows().into_keys().collect();
            tracing::warn!(%error, ?store, ?ms, ?open, "test mode: the web data was not removed");
        }
    }
}

/// Destroys the windows until none is left, for at most [`CLOSE_WAIT`]: a window goes from the app's list when its
/// web view is gone (on the main thread, after the destroy), and a window that something opens during the quit is
/// destroyed too. Gives the labels of the windows that are still there.
async fn close_windows(app: &AppHandle) -> Vec<String> {
    let deadline = Instant::now() + CLOSE_WAIT;
    let mut asked = std::collections::HashSet::new();
    loop {
        let windows = app.webview_windows();
        if windows.is_empty() || Instant::now() >= deadline {
            return windows.into_keys().collect();
        }
        for (label, window) in windows {
            // Once per window: its destroy is under way.
            if asked.insert(label.clone())
                && let Err(error) = window.destroy()
            {
                tracing::warn!(%error, %label, "test mode: a window was not closed before the web data drop");
            }
        }
        tokio::time::sleep(CLOSE_STEP).await;
    }
}

#[cfg(any(target_os = "macos", windows))]
async fn remove_profile(app: &AppHandle, id: Uuid) -> Result<(), String> {
    let mut last = String::new();
    for wait in REMOVE_WAITS_MS {
        tokio::time::sleep(Duration::from_millis(wait)).await;
        match app.remove_profile(*id.as_bytes()).await {
            Ok(()) => return Ok(()),
            Err(error) => last = error.to_string(),
        }
    }
    Err(last)
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn remove_profile(_app: &AppHandle, _id: Uuid) -> Result<(), String> {
    Err("this system has no web view profiles".into())
}

async fn remove_folder(path: &Path) -> Result<(), String> {
    let mut last = String::new();
    for wait in REMOVE_WAITS_MS {
        tokio::time::sleep(Duration::from_millis(wait)).await;
        match std::fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => last = error.to_string(),
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_data_folder_keeps_its_profile_and_two_folders_have_two() {
        let first = Path::new("/private/var/folders/x/codebot-e2e-A");
        let id = profile_id(first);
        assert_eq!(id, profile_id(first), "the same at every launch");
        assert_eq!(id.get_version_num(), 5);
        assert_ne!(id, profile_id(Path::new("/private/var/folders/x/codebot-e2e-B")));
        // The rule the harness can repeat: UUID v5 of the path in the URL namespace.
        assert_eq!(id, Uuid::new_v5(&Uuid::NAMESPACE_URL, b"/private/var/folders/x/codebot-e2e-A"));
    }

    #[test]
    fn each_system_gets_its_store() {
        let folder = Path::new("/tmp/codebot-e2e");
        assert_eq!(choose(folder, Support::Profiles), Store::Profile(profile_id(folder)));
        assert_eq!(choose(folder, Support::Folders), Store::Folder(folder.join("tauri-web-data")));
        assert_eq!(choose(folder, Support::Nothing), Store::Incognito);
    }

    #[test]
    fn the_drop_takes_the_true_values_of_the_switches() {
        for value in ["1", "true", "on", "yes", " TRUE "] {
            assert!(drop_asked_from(Some(value)), "{value}");
        }
        for value in [None, Some(""), Some("0"), Some("false"), Some("no")] {
            assert!(!drop_asked_from(value), "{value:?}");
        }
    }

    #[test]
    fn a_folder_has_one_store_before_and_after_it_is_made() {
        let base = std::env::temp_dir().join(format!("codebot-web-data-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let folder = base.join("user-data");
        let before = resolved(folder.clone());
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(before, resolved(folder.clone()));
        assert_eq!(before, std::fs::canonicalize(&folder).unwrap());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_has_profiles_from_macos_14() {
        use objc2_foundation::NSProcessInfo;
        let major = NSProcessInfo::processInfo().operatingSystemVersion().majorVersion;
        assert_eq!(support() == Support::Profiles, major >= 14);
    }
}
