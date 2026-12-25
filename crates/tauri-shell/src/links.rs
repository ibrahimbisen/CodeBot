//! The app's link opener: port of `src/main/external-link-opener.ts` (`ExternalLinkOpener`) and of the link channels
//! of `src/main/ipc/app-handlers.ts`.
//!
//! - [`Links::open`] (`openLink`): an `http:` or `https:` page opens in the browser of the user's link preference
//!   (`codebot-external-link-preference-v1.json`, kept by the core: `app:set-external-link-preference`) when that is
//!   an app (`{kind: "app", path}`); else, and for every other link, in the system's default handler (a Linux page with
//!   `xdg-open`, which is watched 3 s for a failure). When the chosen browser does not start, the default handler opens
//!   the page and the focused window (else the main window) gets `app:external-link-fallback` `{ name }`.
//! - `app:open-url`: `openHttpLink(url, openLink)` (`native::http_link`, then [`Links::open`]).
//! - `app:list-external-link-browsers`: macOS only, the apps that open `https://example.com` and the default one
//!   (`osascript` JXA, as Electron); other systems and failures: `{ defaultBrowser: null, browsers: [] }`.
//! - `app:choose-external-link-app`: an open dialog on the main window (macOS: in `/Applications`, filter
//!   "Applications" `.app`); the answer is `{ name, path }` or `null`.
//!
//! In the shell's test mode no browser opens and no program starts: [`Links::open`] writes one line
//! `[shell-effect] {"effect":"open-link","target":"default|app","scheme":"https"}` to stderr (never the address).
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::{dialogs, shell};

/// `dialog.chooseExternalLinkApp` (English catalog, `packages/i18n/src/messages/en/dialog.ts`).
pub const CHOOSE_APP_TITLE: &str = "Choose a browser";
/// `dialog.filter.applications`.
pub const APPLICATIONS_FILTER: &str = "Applications";

/// `LINUX_START_FAILURE_WAIT_MS`: a Linux program that stops within this time with an error failed to open the page.
const LINUX_START_FAILURE_WAIT: Duration = Duration::from_secs(3);
/// The limit of the macOS browser list script (`execFile(..., { timeout: 10_000 })`).
const LIST_BROWSERS_LIMIT: Duration = Duration::from_secs(10);

/// The system the opener runs on (`process.platform`), a parameter so that the tests run every branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Windows,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// `webPage`: the normalized `http:`/`https:` address, else `None`.
pub fn web_page(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.to_string())
}

/// `commandWords`: an existing path is one word; else the words of the command line (`/"([^"]*)"|[^\s"]+/g`): a
/// quoted part is one word, and a quote without its closing quote is skipped.
pub fn command_words(command: &str) -> Vec<String> {
    if Path::new(command).exists() {
        return vec![command.to_owned()];
    }
    let mut words = Vec::new();
    let mut rest = command;
    while let Some(next) = rest.chars().next() {
        if next == '"' {
            match rest[1..].find('"') {
                Some(end) => {
                    words.push(rest[1..1 + end].to_owned());
                    rest = &rest[end + 2..];
                }
                None => rest = &rest[1..],
            }
        } else if next.is_whitespace() {
            rest = &rest[next.len_utf8()..];
        } else {
            let end = rest.find(|c: char| c.is_whitespace() || c == '"').unwrap_or(rest.len());
            words.push(rest[..end].to_owned());
            rest = &rest[end..];
        }
    }
    words
}

/// `programOf`.
pub fn program_of(command: &str) -> String {
    command_words(command).into_iter().next().unwrap_or_else(|| command.to_owned())
}

/// `externalLinkAppName` (`packages/contracts/src/ipc-external-links.ts`): the last path part without `.app`/`.exe`
/// (`/\.(app|exe)$/i`).
pub fn app_name(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or(path);
    let cut = name.len().saturating_sub(4);
    match name.get(cut..) {
        Some(ending) if ending.eq_ignore_ascii_case(".app") || ending.eq_ignore_ascii_case(".exe") => {
            name[..cut].to_owned()
        }
        _ => name.to_owned(),
    }
}

/// The `target` of the link preference: `Some(path)` for `{kind: "app", path}` (decoded as
/// `decodeExternalLinkTarget`), `None` for the default (and for `codebot`, which the renderer handles).
pub fn chosen_app(preference: &Value) -> Option<String> {
    let target = codebot_core::app_prefs::external_link_target(preference.get("target"))?;
    (target["kind"] == "app").then(|| target["path"].as_str().map(str::to_owned)).flatten()
}

/// `startProgram`: starts `program` on its own (no window of ours, no input or output). With `watch_exit` it waits
/// up to 3 s: an exit with code 0 or a program that still runs is a success, another exit a failure.
fn start_program(program: &str, args: &[String], watch_exit: bool, env: &[(&str, &str)]) -> Result<(), String> {
    // No console flag: `detach` starts it without a console.
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    codebot_bridge::app_image::leave_out(&mut command);
    for (name, value) in env {
        command.env(name, value);
    }
    detach(&mut command);
    let mut child = command.spawn().map_err(|error| format!("{program} did not start: {error}"))?;
    if !watch_exit {
        // The child runs on; `wait` in a thread reaps it when it ends.
        std::thread::spawn(move || drop(child.wait()));
        return Ok(());
    }
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("{program} stopped with {status}.")),
            Ok(None) if start.elapsed() >= LINUX_START_FAILURE_WAIT => {
                std::thread::spawn(move || drop(child.wait()));
                return Ok(());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// Node's `detached: true`: the program does not end with the app.
fn detach(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
}

/// `launchApp`: macOS `open -a <app> <page>` (waits for `open`); else the command line of the preference with the
/// page as the last word (Linux watches the exit).
fn launch_app(platform: Platform, path: &str, page: &str) -> Result<(), String> {
    if platform == Platform::Mac {
        let status = Command::new("open")
            .args(["-a", path, page])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| error.to_string())?;
        return if status.success() { Ok(()) } else { Err(format!("open stopped with {status}.")) };
    }
    let mut words = command_words(path);
    let program = if words.is_empty() { path.to_owned() } else { words.remove(0) };
    words.push(page.to_owned());
    start_program(&program, &words, platform == Platform::Linux, &[])
}

/// What [`Links::open`] did, for the tests and the test mode line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// The system's default handler opened the link.
    Default,
    /// The chosen browser opened the page.
    App,
    /// The chosen browser did not start; the default handler opened the page (`app:external-link-fallback`).
    Fallback { name: String },
}

/// The ways to open a link, apart so that the tests run the opener's rules without starting programs.
pub trait Launcher: Send + Sync {
    /// `openDefault`: Linux pages with `xdg-open`, else `shell.openExternal`.
    fn open_default(&self, url: &str, page: Option<&str>) -> Result<(), String>;
    fn launch_app(&self, path: &str, page: &str) -> Result<(), String>;
}

/// `ExternalLinkOpener.open` without the side channels: the rules of the preference and the fallback.
pub fn open_with(launcher: &dyn Launcher, preference: &Value, platform: Platform, url: &str) -> Result<Opened, String> {
    let page = web_page(url);
    if let (Some(path), Some(page)) = (chosen_app(preference), page.as_deref()) {
        match launcher.launch_app(&path, page) {
            Ok(()) => return Ok(Opened::App),
            Err(error) => {
                tracing::warn!(%error, "The chosen browser did not start, so the default browser opens the page.");
                launcher.open_default(url, Some(page))?;
                let name = app_name(&if platform == Platform::Mac { path } else { program_of(&path) });
                return Ok(Opened::Fallback { name });
            }
        }
    }
    launcher.open_default(url, page.as_deref())?;
    Ok(Opened::Default)
}

/// The launcher of the running app.
struct SystemLauncher {
    app: AppHandle,
    platform: Platform,
}

impl Launcher for SystemLauncher {
    fn open_default(&self, url: &str, page: Option<&str>) -> Result<(), String> {
        match page {
            Some(page) if self.platform == Platform::Linux => {
                // `XDG_OPEN_ENV`: xdg-open would ask on a terminal otherwise.
                start_program("xdg-open", &[page.to_owned()], true, &[("MM_NOTTTY", "1")])
            }
            _ => self.app.opener().open_url(url, None::<&str>).map_err(|error| error.to_string()),
        }
    }

    fn launch_app(&self, path: &str, page: &str) -> Result<(), String> {
        launch_app(self.platform, path, page)
    }
}

/// The app's link opener (one per app).
pub struct Links {
    app: AppHandle,
    platform: Platform,
}

impl Links {
    pub fn new(app: &AppHandle) -> Arc<Self> {
        Arc::new(Self { app: app.clone(), platform: Platform::current() })
    }

    /// The link preference now (`ExternalLinkPreferenceStore.get()`), the default when the core has none.
    fn preference(&self) -> Value {
        let core = self.app.try_state::<Arc<crate::core::Core>>();
        let preferences = core.and_then(|core| core.app_preferences());
        preferences.and_then(|preferences| preferences.external_link.get().ok()).unwrap_or(Value::Null)
    }

    /// `openLink(url)`. Blocking (it may wait for the program): call it off the main thread.
    pub fn open(&self, url: &str) -> Result<(), String> {
        let preference = self.preference();
        if shell::test_mode() {
            let target = if chosen_app(&preference).is_some() && web_page(url).is_some() { "app" } else { "default" };
            let scheme = url::Url::parse(url).map(|url| url.scheme().to_owned()).unwrap_or_default();
            eprintln!("[shell-effect] {}", json!({ "effect": "open-link", "target": target, "scheme": scheme }));
            return Ok(());
        }
        let launcher = SystemLauncher { app: self.app.clone(), platform: self.platform };
        if let Opened::Fallback { name } = open_with(&launcher, &preference, self.platform, url)? {
            // `sendToRenderer(BrowserWindow.getFocusedWindow() ?? windows.getMainWindow(), ...)`.
            let focused = self.app.webview_windows().into_values().find(|window| window.is_focused().unwrap_or(false));
            let label = focused.map_or_else(|| shell::MAIN_LABEL.to_owned(), |window| window.label().to_owned());
            let _ = shell::emit_to_window(&self.app, &label, "app:external-link-fallback", json!({ "name": name }));
        }
        Ok(())
    }

    /// `shell.openExternal(url)`: the system's default handler, without the preference.
    pub fn open_external(&self, url: &str) -> Result<(), String> {
        if shell::test_mode() {
            let scheme = url::Url::parse(url).map(|url| url.scheme().to_owned()).unwrap_or_default();
            eprintln!("[shell-effect] {}", json!({ "effect": "open-external", "scheme": scheme }));
            return Ok(());
        }
        self.app.opener().open_url(url, None::<&str>).map_err(|error| error.to_string())
    }

    /// `listBrowsers()`: blocking (up to 10 s).
    pub fn list_browsers(&self) -> Value {
        let none = json!({ "defaultBrowser": null, "browsers": [] });
        if self.platform != Platform::Mac {
            return none;
        }
        match list_mac_browsers() {
            Ok(list) => {
                let apps = list["browsers"].as_array().into_iter().flatten().chain([&list["defaultBrowser"]]);
                for path in apps.filter_map(|app| app["path"].as_str()) {
                    codebot_app_services::path_grants::note_chosen_app(path);
                }
                list
            }
            Err(error) => {
                tracing::warn!(%error, "The list of browsers did not load.");
                none
            }
        }
    }

    /// `chooseExternalLinkApp`.
    pub async fn choose_app(&self) -> Result<Value, String> {
        let mut request = dialogs::FileRequest { title: Some(CHOOSE_APP_TITLE.to_owned()), ..Default::default() };
        if self.platform == Platform::Mac {
            request.directory = Some("/Applications".into());
            request.filters =
                vec![dialogs::Filter { name: APPLICATIONS_FILTER.to_owned(), extensions: vec!["app".to_owned()] }];
        }
        let paths = dialogs::open(&self.app, &request).await?;
        // W-17: the link preference takes an app path only from the dialog or the list of browsers.
        if let Some(path) = paths.first() {
            codebot_app_services::path_grants::note_chosen_app(path);
        }
        Ok(paths.first().map_or(Value::Null, |path| json!({ "name": app_name(path), "path": path })))
    }
}

/// `MAC_BROWSERS_SCRIPT` of `external-link-opener.ts`.
const MAC_BROWSERS_SCRIPT: &str = r#"
ObjC.import("AppKit");
const workspace = $.NSWorkspace.sharedWorkspace;
const page = $.NSURL.URLWithString("https://example.com");
const files = $.NSFileManager.defaultManager;
const browser = (url) => ({ name: files.displayNameAtPath(url.path).js, path: url.path.js });
const found = workspace.URLsForApplicationsToOpenURL(page);
const browsers = [];
for (let index = 0; index < found.count; index += 1) browsers.push(browser(found.objectAtIndex(index)));
const current = workspace.URLForApplicationToOpenURL(page);
JSON.stringify({ defaultBrowser: current.isNil() ? null : browser(current), browsers });
"#;

fn list_mac_browsers() -> Result<Value, String> {
    use std::io::Read;
    let mut child = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", MAC_BROWSERS_SCRIPT])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    // Read while the script runs, so that a long answer never fills the pipe.
    let mut stdout = child.stdout.take().ok_or("osascript has no output.")?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let start = Instant::now();
    loop {
        match child.try_wait().map_err(|error| error.to_string())? {
            Some(_) => break,
            None if start.elapsed() >= LIST_BROWSERS_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("osascript took too long.".to_owned());
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("osascript stopped with {status}."));
    }
    let own_bundle = std::env::current_exe().ok().and_then(|exe| {
        let text = exe.to_string_lossy().into_owned();
        text.find(".app/").map(|end| text[..end + 4].to_owned())
    });
    let parsed: Value = serde_json::from_slice(&out).map_err(|error| error.to_string())?;
    decode_mac_browsers(&parsed, own_bundle.as_deref())
}

/// `decodeMacBrowsers`: names without `.app`, only installed apps (not on `/Volumes/`, not hidden, not this app), one
/// per name, sorted by name.
pub fn decode_mac_browsers(value: &Value, own_bundle: Option<&str>) -> Result<Value, String> {
    let list = value.get("browsers").and_then(Value::as_array).ok_or("Invalid browser list.")?;
    let decode = |item: &Value| -> Option<(String, String)> {
        let name = item.get("name")?.as_str()?;
        let path = item.get("path")?.as_str()?;
        Some((name.strip_suffix(".app").unwrap_or(name).to_owned(), path.to_owned()))
    };
    let installed = |path: &str| !path.starts_with("/Volumes/") && !path.contains("/.") && Some(path) != own_bundle;
    let mut browsers: Vec<(String, String)> = Vec::new();
    for (name, path) in list.iter().filter_map(decode) {
        if installed(&path) && !browsers.iter().any(|(known, _)| *known == name) {
            browsers.push((name, path));
        }
    }
    // `localeCompare`: the case of a letter counts only between names that are the same without it.
    browsers.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then_with(|| a.0.cmp(&b.0)));
    let default_browser = value
        .get("defaultBrowser")
        .and_then(decode)
        .map_or(Value::Null, |(name, path)| json!({ "name": name, "path": path }));
    Ok(json!({
        "defaultBrowser": default_browser,
        "browsers": browsers.into_iter().map(|(name, path)| json!({ "name": name, "path": path })).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<String>>,
        app_fails: bool,
    }

    impl Launcher for Recorder {
        fn open_default(&self, url: &str, page: Option<&str>) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("default {url} {page:?}"));
            Ok(())
        }
        fn launch_app(&self, path: &str, page: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("app {path} {page}"));
            if self.app_fails { Err("no such program".to_owned()) } else { Ok(()) }
        }
    }

    #[test]
    fn a_page_opens_in_the_chosen_browser_and_other_links_in_the_default_one() {
        let chosen = json!({ "target": { "kind": "app", "path": "/Applications/Firefox.app" } });
        let recorder = Recorder::default();
        assert_eq!(open_with(&recorder, &chosen, Platform::Mac, "https://example.com"), Ok(Opened::App));
        assert_eq!(open_with(&recorder, &chosen, Platform::Mac, "mailto:a@example.com"), Ok(Opened::Default));
        let default = json!({ "target": { "kind": "default" } });
        assert_eq!(open_with(&recorder, &default, Platform::Mac, "https://example.com/a"), Ok(Opened::Default));
        // `codebot` and a broken file are the default here (the renderer opens `codebot` links itself).
        assert_eq!(
            open_with(&recorder, &json!({ "target": { "kind": "codebot" } }), Platform::Mac, "https://x.dev"),
            Ok(Opened::Default)
        );
        assert_eq!(open_with(&recorder, &Value::Null, Platform::Mac, "https://x.dev"), Ok(Opened::Default));
        assert_eq!(
            *recorder.calls.lock().unwrap(),
            [
                // `new URL(...).toString()` adds the path of a bare origin.
                "app /Applications/Firefox.app https://example.com/",
                "default mailto:a@example.com None",
                "default https://example.com/a Some(\"https://example.com/a\")",
                "default https://x.dev Some(\"https://x.dev/\")",
                "default https://x.dev Some(\"https://x.dev/\")",
            ]
        );
    }

    #[test]
    fn a_browser_that_does_not_start_falls_back_to_the_default_with_its_name() {
        let recorder = Recorder { app_fails: true, ..Recorder::default() };
        let mac = json!({ "target": { "kind": "app", "path": "/Applications/Arc.app" } });
        assert_eq!(
            open_with(&recorder, &mac, Platform::Mac, "https://example.com"),
            Ok(Opened::Fallback { name: "Arc".to_owned() })
        );
        let windows =
            json!({ "target": { "kind": "app", "path": "\"C:\\Program Files\\Vivaldi\\vivaldi.exe\" --new-window" } });
        assert_eq!(
            open_with(&recorder, &windows, Platform::Windows, "https://example.com"),
            Ok(Opened::Fallback { name: "vivaldi".to_owned() })
        );
        assert_eq!(recorder.calls.lock().unwrap().iter().filter(|call| call.starts_with("default")).count(), 2);
    }

    #[test]
    fn command_lines_split_as_in_electron() {
        assert_eq!(command_words("firefox --new-window"), ["firefox", "--new-window"]);
        assert_eq!(command_words("\"C:\\Program Files\\B\\b.exe\" -x  y"), ["C:\\Program Files\\B\\b.exe", "-x", "y"]);
        assert_eq!(command_words("a\"b c\"d"), ["a", "b c", "d"]);
        // A quote without its closing quote is skipped, as the regular expression of Electron does.
        assert_eq!(command_words("a \"b c"), ["a", "b", "c"]);
        let existing = std::env::temp_dir();
        let existing = existing.to_str().unwrap();
        assert_eq!(command_words(existing), [existing]);
        assert_eq!(program_of(""), "");
    }

    #[test]
    fn app_names_drop_the_folder_and_the_app_or_exe_ending() {
        assert_eq!(app_name("/Applications/Google Chrome.app"), "Google Chrome");
        assert_eq!(app_name("/Applications/Safari.app/"), "Safari");
        assert_eq!(app_name("C:\\Tools\\BRAVE.EXE"), "BRAVE");
        assert_eq!(app_name("firefox"), "firefox");
        assert_eq!(app_name(".app"), "");
        assert_eq!(app_name("/"), "/");
        assert_eq!(app_name("é"), "é");
    }

    #[test]
    fn the_mac_browser_list_keeps_installed_apps_once_and_sorted() {
        let listed = json!({
            "defaultBrowser": { "name": "Safari.app", "path": "/Applications/Safari.app" },
            "browsers": [
                { "name": "safari.app", "path": "/Applications/Safari.app" },
                { "name": "Firefox.app", "path": "/Applications/Firefox.app" },
                { "name": "Firefox.app", "path": "/Users/a/Applications/Firefox.app" },
                { "name": "Old.app", "path": "/Volumes/Disk/Old.app" },
                { "name": "Hidden.app", "path": "/Users/a/.cache/Hidden.app" },
                { "name": "OpenBot Code.app", "path": "/Applications/OpenBot Code.app" },
                { "name": 3, "path": "/x" },
            ],
        });
        let decoded = decode_mac_browsers(&listed, Some("/Applications/OpenBot Code.app")).unwrap();
        assert_eq!(
            decoded,
            json!({
                "defaultBrowser": { "name": "Safari", "path": "/Applications/Safari.app" },
                "browsers": [
                    { "name": "Firefox", "path": "/Applications/Firefox.app" },
                    { "name": "safari", "path": "/Applications/Safari.app" },
                ],
            })
        );
        assert!(decode_mac_browsers(&json!({}), None).is_err());
    }

    #[test]
    fn the_script_and_texts_are_the_electron_ones() {
        let read = |path: &str| std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap();
        let opener = read("../../src/main/external-link-opener.ts");
        assert!(opener.contains(&format!("const MAC_BROWSERS_SCRIPT = `{MAC_BROWSERS_SCRIPT}`;")));
        assert!(opener.contains("const LINUX_START_FAILURE_WAIT_MS = 3_000;"));
        assert!(opener.contains("{ timeout: 10_000 }"));
        let catalog = read("../../packages/i18n/src/messages/en/dialog.ts");
        assert!(catalog.contains(&format!("\"dialog.chooseExternalLinkApp\": \"{CHOOSE_APP_TITLE}\",")));
        assert!(catalog.contains(&format!("\"dialog.filter.applications\": \"{APPLICATIONS_FILTER}\",")));
    }
}
