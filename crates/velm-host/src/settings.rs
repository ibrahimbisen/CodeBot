//! What the host must know before it can start velmd: the flag, the platform, the folders, the renderer origins and
//! the time limits. Plain data. [`Settings::from_env`] reads the process environment once; the app can then correct
//! the folders and origins with [`Settings::apply`] (the `velm:configure` method), because only the app knows its real
//! data folder (Electron development profiles use another folder than the packaged app).
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Turns the feature on. Off by default.
pub const FLAG_ENV: &str = "CODEBOT_VELM";
/// Development override: the velmd binary to run.
pub const VELMD_PATH_ENV: &str = "CODEBOT_VELMD_PATH";
/// Development override: the Velm web bundle (`web/dist` of the Velm clone).
pub const WEB_DIR_ENV: &str = "CODEBOT_VELM_WEB_DIR";
/// Override for the folder that holds the boards and pictures (tests, development).
pub const DATA_DIR_ENV: &str = "CODEBOT_VELM_DATA_DIR";
/// More renderer origins, comma separated (added to the defaults).
pub const APP_ORIGINS_ENV: &str = "CODEBOT_VELM_APP_ORIGINS";
/// The app data folder that the other Rust parts also read.
pub const USER_DATA_ENV: &str = "CODEBOT_USER_DATA";
/// The Electron development renderer URL; its origin is a renderer origin.
pub const ELECTRON_RENDERER_URL_ENV: &str = "ELECTRON_RENDERER_URL";

/// The app's folder inside the OS app data folder (the packaged Electron `userData`, see src/main/index.ts).
pub const APP_FOLDER: &str = "CodeBot";
/// Velm's folder inside the app data folder.
pub const VELM_FOLDER: &str = "velm";

/// Renderer origins of the app: packaged Electron (`codebot-app://app`), Tauri on macOS and Linux
/// (`tauri://localhost`) and Tauri on Windows: `http://tauri.localhost`, or `https://tauri.localhost` when the window
/// sets `useHttpsScheme` (WebView2 has no custom schemes; wry maps them to `http(s)://<scheme>.localhost`). velmd still
/// wants its token on every call, so an origin only lets a page ask.
pub const DEFAULT_APP_ORIGINS: &[&str] = &[
    "codebot-app://app",
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];

/// The same true values as `src/main/rust-bridge/flags.ts`.
pub fn flag_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

/// Velm runs on macOS and Windows. Linux comes later: there the feature reports "unsupported" and starts nothing.
pub fn os_supported(os: &str) -> bool {
    matches!(os, "macos" | "windows")
}

/// Time limits of the supervisor. The defaults suit the app; tests use short ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timing {
    /// From spawn to the ready line.
    pub ready_timeout: Duration,
    /// Between two health checks of a running velmd.
    pub health_interval: Duration,
    /// Time limit of one health check.
    pub health_timeout: Duration,
    /// Failed health checks in a row before velmd counts as hung and is restarted.
    pub health_misses: u32,
    /// First wait before a restart; it doubles up to `backoff_max`.
    pub backoff_initial: Duration,
    pub backoff_max: Duration,
    /// A velmd that stayed up this long resets the count of failures.
    pub stable_after: Duration,
    /// Failed starts in a row before the supervisor gives up (state `failed`, until the next start request).
    pub max_failures: u32,
    /// After stdin is closed (velmd's signal to stop cleanly), the time velmd gets to exit. velmd lets running
    /// requests finish for up to 5 s first, so this is longer than that.
    pub stop_grace: Duration,
    /// Unix: after SIGTERM, the time before the kill.
    pub term_grace: Duration,
    /// How long a call (`velm:connect-info`, `velm:list-boards`, ...) waits for velmd to be ready.
    /// Less than the 30 s request limit of the TypeScript bridge client.
    pub wait_ready: Duration,
    /// Time limit of one call to velmd's HTTP API.
    pub request_timeout: Duration,
    /// Before velmd is stopped or restarted on request, how long the app's Velm page gets to push its pending edits
    /// (`velm:flush-requested` -> `velm:flush-done`). Velm answers within 6 s (docs/embed/protocol.md).
    pub flush_wait: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            ready_timeout: Duration::from_secs(20),
            health_interval: Duration::from_secs(10),
            health_timeout: Duration::from_secs(2),
            health_misses: 3,
            backoff_initial: Duration::from_millis(500),
            backoff_max: Duration::from_secs(30),
            stable_after: Duration::from_secs(60),
            max_failures: 6,
            stop_grace: Duration::from_secs(6),
            term_grace: Duration::from_millis(500),
            wait_ready: Duration::from_secs(25),
            request_timeout: Duration::from_secs(10),
            flush_wait: Duration::from_secs(7),
        }
    }
}

impl Timing {
    /// The wait before restart number `failures` (1 = first failure): initial, doubled each time, capped.
    pub fn backoff(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(16);
        self.backoff_initial.saturating_mul(1u32 << shift).min(self.backoff_max)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// `CODEBOT_VELM`.
    pub enabled: bool,
    /// `std::env::consts::OS` (tests set others).
    pub os: String,
    /// Boards and pictures live here (`<app data>/velm`). `None` when no app data folder is known.
    pub data_dir: Option<PathBuf>,
    /// `CODEBOT_VELM_DATA_DIR`: wins over every other source of `data_dir`.
    pub data_dir_override: Option<PathBuf>,
    /// The app's resources folder (Electron `process.resourcesPath`, Tauri `resource_dir`), when the app gave one.
    pub resources_dir: Option<PathBuf>,
    /// The folder of the running executable (the core sidecar sits in `<resources>/bin`).
    pub exe_dir: Option<PathBuf>,
    /// The user's home folder, for the development defaults.
    pub home: Option<PathBuf>,
    /// `CODEBOT_VELMD_PATH`.
    pub velmd_override: Option<PathBuf>,
    /// `CODEBOT_VELM_WEB_DIR`.
    pub web_override: Option<PathBuf>,
    /// Renderer origins passed to velmd as `--app-origin`.
    pub app_origins: Vec<String>,
    /// True until the app gives its folders and origins (`velm:configure`), when the environment did not name the
    /// data folder (`CODEBOT_USER_DATA`). Starts wait for the app meanwhile, see [`Settings::waits_for_app`].
    pub awaits_app: bool,
    pub timing: Timing,
}

impl Settings {
    /// From the process environment.
    pub fn from_env() -> Self {
        let mut settings = Self::from_vars(std::env::consts::OS, &|name| std::env::var(name).ok());
        settings.exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        settings
    }

    /// From named variables (`env` returns a variable's value). `exe_dir` stays empty.
    pub fn from_vars(os: &str, env: &dyn Fn(&str) -> Option<String>) -> Self {
        let var = |name: &str| env(name).filter(|v| !v.trim().is_empty());
        let home = match os {
            "windows" => var("USERPROFILE").or_else(|| var("HOME")),
            _ => var("HOME"),
        };
        Self {
            enabled: flag_on(env(FLAG_ENV).as_deref()),
            os: os.to_owned(),
            data_dir: default_data_dir(os, env),
            data_dir_override: var(DATA_DIR_ENV).map(PathBuf::from),
            resources_dir: None,
            exe_dir: None,
            home: home.map(PathBuf::from),
            velmd_override: var(VELMD_PATH_ENV).map(PathBuf::from),
            web_override: var(WEB_DIR_ENV).map(PathBuf::from),
            app_origins: default_app_origins(env),
            awaits_app: var(USER_DATA_ENV).is_none(),
            timing: Timing::default(),
        }
    }

    pub fn supported(&self) -> bool {
        os_supported(&self.os)
    }

    /// True when a start must wait for the app's `velm:configure`: nothing named the data folder (neither
    /// `CODEBOT_USER_DATA` nor `CODEBOT_VELM_DATA_DIR`) and the app has not configured Velm yet. Without the wait an
    /// agent tool could start velmd in a guessed folder (the core gets no `CODEBOT_USER_DATA` from Electron, and a
    /// development profile is another folder) with the default origins, and the app's own configure would then be
    /// refused while velmd runs.
    pub fn waits_for_app(&self) -> bool {
        self.awaits_app && self.data_dir_override.is_none()
    }

    /// The folder velmd gets: the override, else the configured or default one.
    pub fn effective_data_dir(&self) -> Option<&Path> {
        self.data_dir_override.as_deref().or(self.data_dir.as_deref())
    }

    /// Applies what the app knows (`velm:configure`). Fields that are `None` stay as they are.
    pub fn apply(&mut self, update: &Configure) -> Result<(), String> {
        if let Some(user_data) = &update.user_data {
            if !user_data.is_absolute() {
                return Err(format!("userData must be an absolute path: {}", user_data.display()));
            }
            self.data_dir = Some(user_data.join(VELM_FOLDER));
        }
        if let Some(resources) = &update.resources_dir {
            if !resources.is_absolute() {
                return Err(format!(
                    "resourcesPath must be an absolute path: {}",
                    resources.display()
                ));
            }
            self.resources_dir = Some(resources.clone());
        }
        if let Some(origins) = &update.app_origins {
            let mut list = Vec::new();
            for origin in origins {
                let Some(clean) = normalize_origin(origin) else {
                    return Err(format!("not an origin (scheme://host[:port]): {origin:?}"));
                };
                if !list.contains(&clean) {
                    list.push(clean);
                }
            }
            self.app_origins = list;
        }
        Ok(())
    }
}

/// What `velm:configure` may change. Only the main process calls it (never the renderer: it names folders).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Configure {
    /// The app data folder; boards go to `<userData>/velm`.
    pub user_data: Option<PathBuf>,
    /// Where the packaged app keeps its resources (velmd in `bin/`, the web bundle in `velm-web/`).
    pub resources_dir: Option<PathBuf>,
    /// The renderer origins (replace the defaults).
    pub app_origins: Option<Vec<String>>,
}

/// `CODEBOT_USER_DATA/velm`, else the OS app data folder + `CodeBot/velm`. `CODEBOT_VELM_DATA_DIR` is kept apart
/// (see [`Settings::data_dir_override`]).
pub fn default_data_dir(os: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let var = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    let sep = if os == "windows" { '\\' } else { '/' };
    if let Some(user_data) = var(USER_DATA_ENV) {
        return Some(PathBuf::from(format!(
            "{}{sep}{VELM_FOLDER}",
            user_data.trim_end_matches(sep)
        )));
    }
    let base = match os {
        "windows" => var("APPDATA")
            .or_else(|| var("USERPROFILE").map(|home| format!("{}\\AppData\\Roaming", home.trim_end_matches('\\')))),
        "macos" => var("HOME").map(|home| format!("{}/Library/Application Support", home.trim_end_matches('/'))),
        _ => {
            var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|home| format!("{}/.config", home.trim_end_matches('/'))))
        }
    }?;
    Some(PathBuf::from(format!(
        "{}{sep}{APP_FOLDER}{sep}{VELM_FOLDER}",
        base.trim_end_matches(sep)
    )))
}

/// The defaults, the origin of `ELECTRON_RENDERER_URL` (development) and `CODEBOT_VELM_APP_ORIGINS`.
/// Entries that are not origins are left out (with a log line).
pub fn default_app_origins(env: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut origins: Vec<String> = DEFAULT_APP_ORIGINS.iter().map(|o| (*o).to_owned()).collect();
    let mut add = |candidate: &str| match normalize_origin(candidate) {
        Some(origin) if !origins.contains(&origin) => origins.push(origin),
        Some(_) => {}
        None => tracing::warn!(candidate, "velm: not a renderer origin, left out"),
    };
    if let Some(url) = env(ELECTRON_RENDERER_URL_ENV).filter(|v| !v.trim().is_empty()) {
        add(&origin_of_url(url.trim()));
    }
    if let Some(list) = env(APP_ORIGINS_ENV) {
        for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            add(entry);
        }
    }
    origins
}

/// `scheme://authority` of a URL (the part before the first `/`, `?` or `#` after the authority).
fn origin_of_url(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            format!("{scheme}://{}", &rest[..end])
        }
        None => url.to_owned(),
    }
}

/// An origin as `scheme://host[:port]`, lower case, or `None`. No path, user info, query, spaces or commas, so it is
/// safe as one command-line argument and as a browser origin.
pub fn normalize_origin(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (scheme, authority) = raw.split_once("://")?;
    let scheme_ok = scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_ok {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let host_ok = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    let port_ok = port.is_none_or(|p| {
        !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()) && p.parse::<u16>().is_ok()
    });
    if !host_ok || !port_ok {
        return None;
    }
    Some(format!(
        "{}://{}",
        scheme.to_ascii_lowercase(),
        authority.to_ascii_lowercase()
    ))
}

/// Refuses a folder that must never hold velmd's data: a relative path, or (a folder in) the native Velm app's own
/// data folder. The native app keeps its boards in `<base>/Vellum` (vellum-app `editor.rs::data_directory`): macOS
/// `~/Library/Application Support/Vellum`, Windows `%APPDATA%\Vellum` (`...\AppData\Roaming\Vellum`), Linux
/// `~/.local/share/Vellum`. Two writers on one folder would lose edits; this check fails before anything starts.
pub fn check_data_dir(dir: &Path) -> Result<(), String> {
    check_data_dir_with(dir, std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).as_deref())
}

/// [`check_data_dir`] with the native app's Linux base given: when `XDG_DATA_HOME` is set, the native app keeps its
/// boards in `$XDG_DATA_HOME/Vellum` instead of `~/.local/share/Vellum` (vellum-app `data_directory`). Refused on every
/// OS, which only errs on the safe side.
pub fn check_data_dir_with(dir: &Path, xdg_data_home: Option<&Path>) -> Result<(), String> {
    if !dir.is_absolute() {
        return Err(format!(
            "the Velm data folder must be an absolute path: {}",
            dir.display()
        ));
    }
    let real = dir.canonicalize().ok();
    let moved = xdg_data_home.filter(|base| base.is_absolute()).map(|base| base.join("Vellum"));
    let moved_real = moved.as_deref().and_then(|folder| folder.canonicalize().ok());
    for path in std::iter::once(dir).chain(real.as_deref()) {
        let in_moved = [moved.as_deref(), moved_real.as_deref()]
            .into_iter()
            .flatten()
            .any(|folder| is_inside(path, folder));
        if in_moved || is_native_app_folder(path) {
            return Err(format!(
                "{} is the native Velm app's own data folder. CodeBot keeps its own boards in its app data folder.",
                path.display()
            ));
        }
    }
    Ok(())
}

/// True when `path` is `folder` or inside it, compared as text the way [`is_native_app_folder`] does (both
/// separators, any case).
fn is_inside(path: &Path, folder: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().to_lowercase().replace('\\', "/").trim_end_matches('/').to_owned();
    let (path, folder) = (norm(path), norm(folder));
    !folder.is_empty() && (path == folder || path.starts_with(&format!("{folder}/")))
}

/// True when `path` is, or is inside, a `Vellum` folder in one of the bases the native app uses. Both separators
/// count, so a Windows path is recognised on every OS (tests) and case does not matter (macOS and Windows).
fn is_native_app_folder(path: &Path) -> bool {
    const BASES: &[&[&str]] = &[&["application support"], &["appdata", "roaming"], &[".local", "share"]];
    let text = path.to_string_lossy().to_lowercase().replace('\\', "/");
    let parts: Vec<&str> = text.split('/').filter(|part| !part.is_empty()).collect();
    parts.iter().enumerate().any(|(at, part)| {
        *part == "vellum"
            && BASES
                .iter()
                .any(|base| at >= base.len() && parts[at - base.len()..at] == **base)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
    }

    #[test]
    fn the_flag_is_off_unless_set_to_a_true_value() {
        assert!(!flag_on(None));
        assert!(!flag_on(Some("")));
        assert!(!flag_on(Some("0")));
        assert!(!flag_on(Some("off")));
        assert!(flag_on(Some("1")));
        assert!(flag_on(Some(" ON ")));
        assert!(flag_on(Some("true")));
        assert!(flag_on(Some("yes")));
        assert!(!Settings::from_vars("macos", &env(&[])).enabled);
        assert!(Settings::from_vars("macos", &env(&[(FLAG_ENV, "1")])).enabled);
    }

    #[test]
    fn only_macos_and_windows_are_supported() {
        assert!(os_supported("macos"));
        assert!(os_supported("windows"));
        assert!(!os_supported("linux"));
        assert!(!os_supported("freebsd"));
    }

    #[test]
    fn the_data_folder_is_inside_the_app_data_folder_of_each_os() {
        let mac = default_data_dir("macos", &env(&[("HOME", "/Users/a")])).unwrap();
        assert_eq!(mac, PathBuf::from("/Users/a/Library/Application Support/CodeBot/velm"));
        let win = default_data_dir("windows", &env(&[("APPDATA", r"C:\Users\a\AppData\Roaming")])).unwrap();
        assert_eq!(win.to_string_lossy(), r"C:\Users\a\AppData\Roaming\CodeBot\velm");
        let win_profile = default_data_dir("windows", &env(&[("USERPROFILE", r"C:\Users\b")])).unwrap();
        assert_eq!(
            win_profile.to_string_lossy(),
            r"C:\Users\b\AppData\Roaming\CodeBot\velm"
        );
        let linux = default_data_dir("linux", &env(&[("HOME", "/home/a")])).unwrap();
        assert_eq!(linux, PathBuf::from("/home/a/.config/CodeBot/velm"));
        assert_eq!(default_data_dir("macos", &env(&[])), None);
    }

    #[test]
    fn the_app_data_variable_wins_and_the_velm_override_is_kept_apart() {
        let vars = env(&[
            ("HOME", "/Users/a"),
            (USER_DATA_ENV, "/tmp/profile/"),
            (DATA_DIR_ENV, "/tmp/velm-test"),
        ]);
        let settings = Settings::from_vars("macos", &vars);
        assert_eq!(settings.data_dir, Some(PathBuf::from("/tmp/profile/velm")));
        assert_eq!(settings.effective_data_dir(), Some(Path::new("/tmp/velm-test")));
    }

    #[test]
    fn starts_wait_for_the_app_unless_the_environment_names_the_folder() {
        let guessed = Settings::from_vars("macos", &env(&[("HOME", "/Users/a")]));
        assert!(guessed.waits_for_app(), "a guessed folder waits for velm:configure");
        let named = Settings::from_vars("macos", &env(&[("HOME", "/Users/a"), (USER_DATA_ENV, "/tmp/profile")]));
        assert!(!named.waits_for_app(), "CODEBOT_USER_DATA names the folder");
        let overridden = Settings::from_vars("macos", &env(&[("HOME", "/Users/a"), (DATA_DIR_ENV, "/tmp/velm-test")]));
        assert!(!overridden.waits_for_app(), "CODEBOT_VELM_DATA_DIR names the folder");
        // `apply` alone does not end the wait: the supervisor does, once a configure is taken.
        let mut applied = guessed.clone();
        applied.apply(&Configure::default()).unwrap();
        assert_eq!(applied, guessed);
    }

    #[test]
    fn configure_sets_the_folders_and_replaces_the_origins() {
        let base = std::env::temp_dir();
        let mut settings = Settings::from_vars("macos", &env(&[("HOME", "/Users/a")]));
        settings
            .apply(&Configure {
                user_data: Some(base.join("CodeBot Dev")),
                resources_dir: Some(base.join("Resources")),
                app_origins: Some(vec![
                    "HTTP://LOCALHOST:5173".into(),
                    "codebot-app://app".into(),
                    "http://localhost:5173".into(),
                ]),
            })
            .unwrap();
        assert_eq!(
            settings.effective_data_dir(),
            Some(base.join("CodeBot Dev").join("velm").as_path())
        );
        assert_eq!(settings.resources_dir, Some(base.join("Resources")));
        assert_eq!(
            settings.app_origins,
            vec!["http://localhost:5173".to_owned(), "codebot-app://app".to_owned()]
        );
        // Nothing changes when a field is bad.
        let before = settings.clone();
        assert!(
            settings
                .apply(&Configure {
                    user_data: Some(PathBuf::from("relative")),
                    ..Configure::default()
                })
                .is_err()
        );
        assert!(
            settings
                .apply(&Configure {
                    resources_dir: Some(PathBuf::from("rel")),
                    ..Configure::default()
                })
                .is_err()
        );
        assert!(
            settings
                .apply(&Configure {
                    app_origins: Some(vec!["http://a b".into()]),
                    ..Configure::default()
                })
                .is_err()
        );
        assert_eq!(settings, before);
    }

    #[test]
    fn origins_are_checked_and_normalized() {
        assert_eq!(normalize_origin("tauri://localhost"), Some("tauri://localhost".into()));
        assert_eq!(
            normalize_origin(" http://Tauri.LocalHost "),
            Some("http://tauri.localhost".into())
        );
        assert_eq!(
            normalize_origin("http://localhost:5173"),
            Some("http://localhost:5173".into())
        );
        assert_eq!(normalize_origin("codebot-app://app"), Some("codebot-app://app".into()));
        for bad in [
            "localhost",
            "http://",
            "http://a/b",
            "http://a?b",
            "http://a b",
            "http://a,b",
            "http://u@a",
            "http://a:",
            "http://a:99999",
            "1http://a",
            "http://a:12x",
        ] {
            assert_eq!(normalize_origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_default_origins_add_the_dev_renderer_and_the_extra_list() {
        let vars = env(&[
            (ELECTRON_RENDERER_URL_ENV, "http://localhost:5173/index.html"),
            (APP_ORIGINS_ENV, "http://localhost:1420, bad origin ,tauri://localhost"),
        ]);
        let origins = default_app_origins(&vars);
        assert_eq!(
            origins,
            vec![
                "codebot-app://app",
                "tauri://localhost",
                "http://tauri.localhost",
                "https://tauri.localhost",
                "http://localhost:5173",
                "http://localhost:1420"
            ]
        );
    }

    #[test]
    fn the_native_apps_folder_and_relative_paths_are_refused() {
        let base = std::env::temp_dir();
        assert!(check_data_dir(Path::new("relative/velm")).is_err());
        assert!(check_data_dir(&base.join("Application Support").join("Vellum").join("boards")).is_err());
        assert!(check_data_dir(&base.join("application support").join("vellum")).is_err());
        assert!(check_data_dir(&base.join("Application Support").join("CodeBot").join("velm")).is_ok());
        assert!(check_data_dir(&base.join("AppData").join("Roaming").join("Vellum")).is_err());
        assert!(check_data_dir(&base.join(".local").join("share").join("Vellum").join("boards")).is_err());
        assert!(check_data_dir(&base.join("AppData").join("Roaming").join("CodeBot").join("velm")).is_ok());
        assert!(
            check_data_dir_with(&base.join("Vellum"), None).is_ok(),
            "only the native app's own bases are refused"
        );
        // Linux with XDG_DATA_HOME set: the native app's folder moves there, and so does the refusal.
        let xdg = base.join("xdg-data");
        assert!(check_data_dir_with(&xdg.join("Vellum"), Some(&xdg)).is_err());
        assert!(check_data_dir_with(&xdg.join("vellum").join("boards"), Some(&xdg)).is_err());
        assert!(check_data_dir_with(&xdg.join("Vellum2"), Some(&xdg)).is_ok());
        assert!(check_data_dir_with(&xdg.join("CodeBot").join("velm"), Some(&xdg)).is_ok());
        assert!(
            check_data_dir_with(&base.join("Vellum"), Some(Path::new("relative"))).is_ok(),
            "a relative XDG_DATA_HOME is ignored, as the XDG spec says"
        );
        assert!(is_native_app_folder(Path::new(
            r"C:\Users\me\AppData\Roaming\Vellum\boards"
        )));
        assert!(is_native_app_folder(Path::new(
            "/Users/me/Library/Application Support/vellum"
        )));
        assert!(!is_native_app_folder(Path::new(
            r"C:\Users\me\AppData\Roaming\CodeBot\velm"
        )));
        assert!(!is_native_app_folder(Path::new(
            "/Users/me/Library/Application Support/Vellum Notes"
        )));
    }

    #[test]
    fn backoff_doubles_and_stops_at_the_cap() {
        let timing = Timing::default();
        assert_eq!(timing.backoff(1), Duration::from_millis(500));
        assert_eq!(timing.backoff(2), Duration::from_secs(1));
        assert_eq!(timing.backoff(4), Duration::from_secs(4));
        assert_eq!(timing.backoff(7), Duration::from_secs(30));
        assert_eq!(timing.backoff(1000), Duration::from_secs(30));
    }
}
