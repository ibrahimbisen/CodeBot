//! Where the Electron app and the Tauri app keep their data, on macOS, Windows and Linux. Pure functions of the OS,
//! the home folder and the environment, so the rules of all three systems are tested on any one of them.
//!
//! Electron (`src/main/index.ts`): `userData = <appData>/CodeBot` for a packaged app, where `appData` is
//! `~/Library/Application Support` (macOS), `%APPDATA%` (Windows, the roaming folder), and `$XDG_CONFIG_HOME` or
//! `~/.config` (Linux, Chromium's `GetXDGDirectory`: a set, non-empty variable is used as it is).
//! `--user-data-dir=<dir>` replaces it. Tauri's own folders come from the bundle identifier (`dirs` rules); they are
//! listed here for the decision record (`69bec9a41:docs/rust-migration/status/migration.md`).
use std::path::PathBuf;

/// The folder name of the Electron app data (`app.setPath("userData", join(appData, "CodeBot"))`).
pub const ELECTRON_FOLDER: &str = "CodeBot";
/// The Electron app id and the proposed Tauri identifier (bundle id on macOS, AppUserModelID on Windows).
pub const APP_ID: &str = "app.codebot.desktop";
/// The updater cache folder of electron-updater (`<name>-updater`, `name` from package.json).
pub const UPDATER_CACHE_FOLDER: &str = "codebot-updater";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Os {
    Mac,
    Windows,
    Linux,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    fn separator(self) -> char {
        if self == Self::Windows { '\\' } else { '/' }
    }
}

/// A lookup of environment variables.
pub type VarLookup<'a> = Box<dyn Fn(&str) -> Option<String> + 'a>;

/// The inputs of the path rules: the home folder and a lookup of environment variables.
pub struct Env<'a> {
    pub home: Option<String>,
    pub var: VarLookup<'a>,
}

impl Env<'static> {
    /// The environment of this process.
    pub fn from_process() -> Self {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).to_string_lossy().into_owned());
        Env { home, var: Box::new(|name| std::env::var(name).ok()) }
    }
}

impl<'a> Env<'a> {
    pub fn with(home: &str, vars: &'a [(&'a str, &'a str)]) -> Self {
        Env {
            home: Some(home.to_owned()),
            var: Box::new(move |name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())),
        }
    }

    fn non_empty(&self, name: &str) -> Option<String> {
        (self.var)(name).filter(|v| !v.is_empty())
    }
}

fn join(os: Os, base: &str, parts: &[&str]) -> PathBuf {
    let separator = os.separator();
    let mut out = base.trim_end_matches(['/', '\\']).to_owned();
    if out.is_empty() && base.starts_with(['/', '\\']) {
        out.push(separator);
    }
    for part in parts {
        if !out.ends_with(separator) {
            out.push(separator);
        }
        out.push_str(part);
    }
    PathBuf::from(out)
}

fn home(env: &Env<'_>) -> Option<String> {
    env.home.clone().filter(|h| !h.is_empty())
}

/// Electron `app.getPath("appData")`.
pub fn electron_app_data(os: Os, env: &Env<'_>) -> Option<PathBuf> {
    match os {
        Os::Mac => Some(join(os, &home(env)?, &["Library", "Application Support"])),
        Os::Windows => match env.non_empty("APPDATA") {
            Some(roaming) => Some(join(os, &roaming, &[])),
            None => Some(join(os, &home(env)?, &["AppData", "Roaming"])),
        },
        Os::Linux => match env.non_empty("XDG_CONFIG_HOME") {
            Some(config) => Some(join(os, &config, &[])),
            None => Some(join(os, &home(env)?, &[".config"])),
        },
    }
}

/// The Electron `userData` folder of the packaged app; `user_data_dir` is the `--user-data-dir` switch.
pub fn electron_user_data(os: Os, env: &Env<'_>, user_data_dir: Option<&str>) -> Option<PathBuf> {
    if let Some(dir) = user_data_dir.map(str::trim).filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let app_data = electron_app_data(os, env)?;
    Some(join(os, &app_data.to_string_lossy(), &[ELECTRON_FOLDER]))
}

/// The provider runtimes folder. `providerRuntimeRoot()` (`src/main/provider-runtime-manager.ts`) names "CodeBot"
/// under `appData` itself, so it is there even when `userData` is elsewhere (dev builds, `--user-data-dir`).
pub fn electron_provider_runtimes(os: Os, env: &Env<'_>, user_data_dir: Option<&str>) -> Option<PathBuf> {
    match user_data_dir.map(str::trim).filter(|d| !d.is_empty()) {
        Some(dir) => Some(join(os, dir, &["provider-runtimes"])),
        None => Some(join(os, &electron_app_data(os, env)?.to_string_lossy(), &[ELECTRON_FOLDER, "provider-runtimes"])),
    }
}

/// The user cache folder (`~/Library/Caches`, `%LOCALAPPDATA%`, `$XDG_CACHE_HOME` or `~/.cache`).
pub fn cache_dir(os: Os, env: &Env<'_>) -> Option<PathBuf> {
    match os {
        Os::Mac => Some(join(os, &home(env)?, &["Library", "Caches"])),
        Os::Windows => local_app_data(os, env),
        Os::Linux => match env.non_empty("XDG_CACHE_HOME") {
            Some(cache) => Some(join(os, &cache, &[])),
            None => Some(join(os, &home(env)?, &[".cache"])),
        },
    }
}

fn local_app_data(os: Os, env: &Env<'_>) -> Option<PathBuf> {
    match env.non_empty("LOCALAPPDATA") {
        Some(local) => Some(join(os, &local, &[])),
        None => Some(join(os, &home(env)?, &["AppData", "Local"])),
    }
}

/// electron-updater's download cache (`src/main/update-service.ts`).
pub fn electron_updater_cache(os: Os, env: &Env<'_>) -> Option<PathBuf> {
    Some(join(os, &cache_dir(os, env)?.to_string_lossy(), &[UPDATER_CACHE_FOLDER]))
}

/// Squirrel.Mac's ShipIt folder (`src/main/update-install-guard.ts`); macOS only.
pub fn electron_shipit_cache(os: Os, env: &Env<'_>) -> Option<PathBuf> {
    if os != Os::Mac {
        return None;
    }
    Some(join(os, &home(env)?, &["Library", "Caches", &format!("{APP_ID}.ShipIt")]))
}

/// Linux: the autostart entry (`src/main/login-item.ts`) and the AppImage desktop entry
/// (`src/main/linux-desktop-entry.ts`) of the default app variant.
pub fn linux_autostart_entry(env: &Env<'_>) -> Option<PathBuf> {
    let config = match env.non_empty("XDG_CONFIG_HOME") {
        Some(config) => config,
        None => join(Os::Linux, &home(env)?, &[".config"]).to_string_lossy().into_owned(),
    };
    Some(join(Os::Linux, &config, &["autostart", "codebot.desktop"]))
}

pub fn linux_desktop_entry(env: &Env<'_>) -> Option<PathBuf> {
    Some(join(Os::Linux, &linux_data_home(env)?, &["applications", "codebot.desktop"]))
}

fn linux_data_home(env: &Env<'_>) -> Option<String> {
    match env.non_empty("XDG_DATA_HOME") {
        Some(data) => Some(data),
        None => Some(join(Os::Linux, &home(env)?, &[".local", "share"]).to_string_lossy().into_owned()),
    }
}

/// Tauri `app_data_dir()` for an identifier: `dirs::data_dir()/<identifier>`.
pub fn tauri_app_data(os: Os, env: &Env<'_>, identifier: &str) -> Option<PathBuf> {
    match os {
        Os::Mac => Some(join(os, &home(env)?, &["Library", "Application Support", identifier])),
        Os::Windows => Some(join(os, &electron_app_data(os, env)?.to_string_lossy(), &[identifier])),
        Os::Linux => Some(join(os, &linux_data_home(env)?, &[identifier])),
    }
}

/// Where the system webview of a Tauri app keeps its storage (localStorage, IndexedDB, cookies). macOS: WKWebView's
/// default data store of the bundle id; Windows: the WebView2 user data folder Tauri chooses
/// (`app_local_data_dir()/EBWebView`); Linux: the WebKitGTK data folder (`app_local_data_dir()`).
pub fn tauri_webview_data(os: Os, env: &Env<'_>, identifier: &str) -> Option<PathBuf> {
    match os {
        Os::Mac => Some(join(os, &home(env)?, &["Library", "WebKit", identifier])),
        Os::Windows => Some(join(os, &local_app_data(os, env)?.to_string_lossy(), &[identifier, "EBWebView"])),
        Os::Linux => Some(join(os, &linux_data_home(env)?, &[identifier])),
    }
}

/// The renderer origin of the packaged Electron app (`codebot-app://app`, `src/main/main-window.ts`); localStorage and
/// IndexedDB are kept per origin.
pub const ELECTRON_RENDERER_ORIGIN: &str = "codebot-app://app";

/// The IndexedDB folder name Chromium gives an origin (`<scheme>_<host>_<port>.indexeddb.leveldb`).
pub fn indexeddb_folder(origin: &str) -> Option<String> {
    let (scheme, rest) = origin.split_once("://")?;
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => (host, port),
        _ => (rest, "0"),
    };
    Some(format!("{scheme}_{host}_{port}.indexeddb.leveldb"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(path: Option<PathBuf>) -> String {
        path.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    }

    #[test]
    fn macos_paths() {
        let env = Env::with("/Users/ana", &[]);
        assert_eq!(text(electron_user_data(Os::Mac, &env, None)), "/Users/ana/Library/Application Support/CodeBot");
        assert_eq!(text(electron_updater_cache(Os::Mac, &env)), "/Users/ana/Library/Caches/codebot-updater");
        assert_eq!(text(electron_shipit_cache(Os::Mac, &env)), "/Users/ana/Library/Caches/app.codebot.desktop.ShipIt");
        assert_eq!(text(tauri_app_data(Os::Mac, &env, APP_ID)), "/Users/ana/Library/Application Support/app.codebot.desktop");
        assert_eq!(text(tauri_webview_data(Os::Mac, &env, APP_ID)), "/Users/ana/Library/WebKit/app.codebot.desktop");
        assert_eq!(
            text(electron_provider_runtimes(Os::Mac, &env, None)),
            "/Users/ana/Library/Application Support/CodeBot/provider-runtimes"
        );
    }

    #[test]
    fn windows_paths_use_the_roaming_and_local_folders() {
        let vars = [("APPDATA", "C:\\Users\\Ana\\AppData\\Roaming"), ("LOCALAPPDATA", "C:\\Users\\Ana\\AppData\\Local\\")];
        let env = Env::with("C:\\Users\\Ana", &vars);
        assert_eq!(text(electron_user_data(Os::Windows, &env, None)), "C:\\Users\\Ana\\AppData\\Roaming\\CodeBot");
        assert_eq!(text(electron_updater_cache(Os::Windows, &env)), "C:\\Users\\Ana\\AppData\\Local\\codebot-updater");
        assert_eq!(text(tauri_app_data(Os::Windows, &env, APP_ID)), "C:\\Users\\Ana\\AppData\\Roaming\\app.codebot.desktop");
        assert_eq!(
            text(tauri_webview_data(Os::Windows, &env, APP_ID)),
            "C:\\Users\\Ana\\AppData\\Local\\app.codebot.desktop\\EBWebView"
        );
        assert_eq!(text(electron_shipit_cache(Os::Windows, &env)), "");
        let bare = Env::with("C:\\Users\\Bo", &[]);
        assert_eq!(text(electron_user_data(Os::Windows, &bare, None)), "C:\\Users\\Bo\\AppData\\Roaming\\CodeBot");
        assert_eq!(text(electron_updater_cache(Os::Windows, &bare)), "C:\\Users\\Bo\\AppData\\Local\\codebot-updater");
    }

    #[test]
    fn linux_paths_follow_the_xdg_variables() {
        let env = Env::with("/home/ana", &[]);
        assert_eq!(text(electron_user_data(Os::Linux, &env, None)), "/home/ana/.config/CodeBot");
        assert_eq!(text(electron_updater_cache(Os::Linux, &env)), "/home/ana/.cache/codebot-updater");
        assert_eq!(text(tauri_app_data(Os::Linux, &env, APP_ID)), "/home/ana/.local/share/app.codebot.desktop");
        assert_eq!(text(linux_autostart_entry(&env)), "/home/ana/.config/autostart/codebot.desktop");
        assert_eq!(text(linux_desktop_entry(&env)), "/home/ana/.local/share/applications/codebot.desktop");
        let vars = [("XDG_CONFIG_HOME", "/cfg"), ("XDG_CACHE_HOME", "/cache/"), ("XDG_DATA_HOME", "/data")];
        let xdg = Env::with("/home/ana", &vars);
        assert_eq!(text(electron_user_data(Os::Linux, &xdg, None)), "/cfg/CodeBot");
        assert_eq!(text(electron_updater_cache(Os::Linux, &xdg)), "/cache/codebot-updater");
        assert_eq!(text(tauri_app_data(Os::Linux, &xdg, APP_ID)), "/data/app.codebot.desktop");
        let empty = [("XDG_CONFIG_HOME", "")];
        assert_eq!(text(electron_user_data(Os::Linux, &Env::with("/home/ana", &empty), None)), "/home/ana/.config/CodeBot");
    }

    #[test]
    fn the_user_data_switch_wins_and_keeps_runtimes_beside_it() {
        let env = Env::with("/Users/ana", &[]);
        assert_eq!(text(electron_user_data(Os::Mac, &env, Some("/tmp/profile ü"))), "/tmp/profile ü");
        assert_eq!(text(electron_user_data(Os::Mac, &env, Some("  "))), "/Users/ana/Library/Application Support/CodeBot");
        assert_eq!(text(electron_provider_runtimes(Os::Mac, &env, Some("/tmp/p"))), "/tmp/p/provider-runtimes");
        assert_eq!(electron_user_data(Os::Mac, &Env { home: None, var: Box::new(|_| None) }, None), None);
    }

    #[test]
    fn indexeddb_folder_names() {
        assert_eq!(indexeddb_folder("codebot-app://app").as_deref(), Some("codebot-app_app_0.indexeddb.leveldb"));
        assert_eq!(indexeddb_folder("http://localhost:5173").as_deref(), Some("http_localhost_5173.indexeddb.leveldb"));
        assert_eq!(indexeddb_folder("nonsense"), None);
    }
}
