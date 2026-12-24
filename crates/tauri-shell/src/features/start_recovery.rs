//! The start recovery: port of `src/main/start-recovery-window.ts` (`openStartRecoveryWindow`, `runRecoveryDialog`),
//! the start recovery parts of `src/main/index.ts` (`recoverFromStartLoop`), `download-url.ts` (`openDownload`),
//! `app-update/installer-download.ts` and `maintenance-service.ts` (`exportStartDiagnostics`).
//!
//! When the start attempts find a start loop (3 starts of this version in a row did not finish, `start_attempts`),
//! the start waits: a window shows "CodeBot did not open" with Try again, Download previous (or latest)
//! version, Export diagnostics, Open data folder and Quit. Try again goes on with the start (the window closes once
//! the start ran); Quit and the window's close quit the app.
//!
//! The window is a page of its own (a `data:` URL; its content security policy allows no script and no request). Its
//! buttons are links to `https://codebot.invalid/recovery/<action>`: the navigation handler cancels every navigation
//! and runs the action of such a link. When the window does not show in 15 s, or its web content process stops, a
//! native dialog with the same buttons takes its place (macOS: `NSAlert`; Linux: a GTK message dialog; Windows: the
//! dialog plugin, which has at most three buttons: Try again, the download and Quit).
//!
//! Differences from Electron: no plush picture (its images come from an npm package that the shell does not
//! bundle; Electron shows the window without it when they are missing). The download links open the page of the
//! release on GitHub (`releasePageUrl`), as the update panel does; for another update server the latest version link
//! opens the update folder (Electron reads the version from `latest*.yml` first; the Tauri releases have no such
//! file). The diagnostics name the Tauri and web view versions in place of Electron, Chromium and Node. In the test mode the
//! window stays hidden and the dialog does not show (it would take the focus): the dialog's place quits.
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use codebot_db::schema::DbError;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use super::start_attempts::{self, Summary};
use super::text;
use crate::shell;

pub const LABEL: &str = "start-recovery";
const ACTION_ORIGIN: &str = "https://codebot.invalid";
const WINDOW_SHOW_TIMEOUT: Duration = Duration::from_secs(15);
/// Test mode only: the actions to take, in order, after the page loaded (comma-separated action names).
const TEST_ACTIONS_ENV: &str = "CODEBOT_SHELL_TEST_RECOVERY_ACTIONS";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Retry,
    PreviousVersion,
    LatestVersion,
    ExportDiagnostics,
    OpenDataFolder,
    Quit,
}

const ACTIONS: [Action; 6] =
    [Action::Retry, Action::PreviousVersion, Action::LatestVersion, Action::ExportDiagnostics, Action::OpenDataFolder, Action::Quit];

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Action::Retry => "retry",
            Action::PreviousVersion => "previous-version",
            Action::LatestVersion => "latest-version",
            Action::ExportDiagnostics => "export-diagnostics",
            Action::OpenDataFolder => "open-data-folder",
            Action::Quit => "quit",
        }
    }

    /// `ACTION_LABELS`.
    fn label(self) -> &'static str {
        match self {
            Action::Retry => text::RECOVERY_RETRY,
            Action::PreviousVersion => text::RECOVERY_PREVIOUS_VERSION,
            Action::LatestVersion => text::RECOVERY_LATEST_VERSION,
            Action::ExportDiagnostics => text::RECOVERY_EXPORT_DIAGNOSTICS,
            Action::OpenDataFolder => text::RECOVERY_OPEN_DATA_FOLDER,
            Action::Quit => text::RECOVERY_QUIT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    DiagnosticsSaved,
    ActionFailed,
}

/// `noticeText`.
fn notice_text(notice: Option<Notice>) -> Option<&'static str> {
    match notice? {
        Notice::DiagnosticsSaved => Some(text::RECOVERY_DIAGNOSTICS_SAVED),
        Notice::ActionFailed => Some(text::RECOVERY_ACTION_FAILED),
    }
}

#[derive(Clone, Debug)]
pub enum Reason {
    StartLoop,
    NewerData,
    Data(String),
}

/// What the recovery shows (`StartRecoveryOptions`).
#[derive(Clone, Debug)]
pub struct Request {
    pub summary: Summary,
    pub previous_release: Option<String>,
    pub reason: Reason,
}

impl Request {
    /// The five buttons: the download is the previous version when one can open the data, else the latest.
    fn actions(&self) -> [Action; 5] {
        let download = if self.previous_release.is_some() { Action::PreviousVersion } else { Action::LatestVersion };
        let (first, second) = if matches!(self.reason, Reason::NewerData) { (download, Action::Retry) } else { (Action::Retry, download) };
        [first, second, Action::ExportDiagnostics, Action::OpenDataFolder, Action::Quit]
    }

    fn title(&self) -> &'static str {
        match self.reason {
            Reason::StartLoop => text::RECOVERY_TITLE,
            Reason::NewerData => text::NEWER_DATA_TITLE,
            Reason::Data(_) => text::START_FAILED_TITLE,
        }
    }

    /// `recoveryText`.
    fn text(&self) -> (String, &'static str) {
        let hint = if self.previous_release.is_some() { text::RECOVERY_HINT } else { text::RECOVERY_HINT_LATEST };
        match &self.reason {
            Reason::StartLoop => (text::recovery_body(&self.summary.app_version, self.summary.consecutive_failures), hint),
            Reason::NewerData => (text::NEWER_DATA_BODY.replace("{version}", &self.summary.app_version), ""),
            Reason::Data(message) => (text::START_FAILED_BODY.replace("{message}", message), hint),
        }
    }
}

/// `actionUrl`.
pub fn action_url(action: Action) -> String {
    format!("{ACTION_ORIGIN}/recovery/{}", action.name())
}

/// `readAction`: the action of a link; the download that the page does not show is no action.
pub fn read_action(url: &str, previous_release: Option<&str>) -> Option<Action> {
    let hidden = if previous_release.is_some() { Action::LatestVersion } else { Action::PreviousVersion };
    ACTIONS.into_iter().find(|action| *action != hidden && url == action_url(*action))
}

/// `escapeHtml`.
fn escape_html(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// `recoveryPage` (without the plush, see the module notes). English is the catalog's only language: `lang="en"`,
/// left to right.
pub fn recovery_page(request: &Request, notice: Option<Notice>) -> String {
    let text = |value: &str| escape_html(value).replace('\n', "<br>");
    let link = |action: Action, primary: bool| {
        format!(
            "<a class=\"button{}\" href=\"{}\">{}</a>",
            if primary { " primary" } else { "" },
            escape_html(&action_url(action)),
            text(action.label())
        )
    };
    let (body, hint) = request.text();
    let shown_notice = notice_text(notice).map(|notice| format!("<p class=\"notice\" role=\"status\">{}</p>", text(notice))).unwrap_or_default();
    let actions = request.actions();
    let links = [link(actions[0], true), link(actions[1], false), link(actions[2], false), link(actions[3], false), link(actions[4], false)].join("\n");
    let slot = |name: &str| match name {
        "title" => text(text::RECOVERY_WINDOW_TITLE),
        "body_class" => if notice.is_some() { String::new() } else { " class=\"intro\"".to_owned() },
        "heading" => text(request.title()),
        "body" => text(&body),
        "hint" if hint.is_empty() => String::new(),
        "hint" => format!("<p class=\"muted\">{}</p>", text(hint)),
        "notice" => shown_notice.clone(),
        _ => links.clone(),
    };
    // One pass: a slot's text is never read as a slot.
    PAGE.split("@@").enumerate().map(|(index, part)| if index % 2 == 1 { slot(part) } else { part.to_owned() }).collect()
}

/// The page of `recoveryPage`, with `@@name@@` slots.
const PAGE: &str = r#"<!doctype html>
<html lang="en" dir="ltr">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'">
<title>@@title@@</title>
<style>
:root { color-scheme: light dark; --text: #1d1d1f; --muted: #6e6e73; --surface: #ffffff; --line: #d2d2d7; --button: #f2f2f4; --primary: #1d1d1f; --primary-text: #ffffff; }
@media (prefers-color-scheme: dark) { :root { --text: #f5f5f7; --muted: #a1a1a6; --surface: #1c1c1e; --line: #3a3a3c; --button: #2c2c2e; --primary: #f5f5f7; --primary-text: #1c1c1e; } }
* { box-sizing: border-box; }
html, body { margin: 0; height: 100%; }
body { background: var(--surface); color: var(--text); font: 14px/1.5 system-ui, -apple-system, "Segoe UI", sans-serif; display: flex; flex-direction: column; padding: 24px 32px 32px; gap: 16px; text-align: center; }
h1 { font-size: 20px; line-height: 1.3; margin: 0; font-weight: 600; }
.plush { display: block; width: 132px; height: 120px; margin: 0 auto -4px; overflow: visible; transform-origin: 50% 88%; }
.plush-eyes { transform-box: view-box; transform-origin: 0 0; }
.intro .plush { animation: plush-land 700ms cubic-bezier(0.3, 0, 0.3, 1) both, plush-shake 900ms ease-in-out 900ms, plush-breathe 3600ms ease-in-out 2000ms infinite; }
.intro .plush-eyes { animation: plush-look 900ms ease-in-out 900ms; }
body:not(.intro) .plush { animation: plush-breathe 3600ms ease-in-out infinite; }
@keyframes plush-land { 0% { opacity: 0; transform: translateY(-48px); } 55% { opacity: 1; transform: translateY(0) scale(1.08, 0.88); } 75% { transform: translateY(-4px) scale(0.97, 1.04); } 100% { transform: none; } }
@keyframes plush-shake { 0%, 100% { transform: none; } 20% { transform: rotate(-4deg); } 45% { transform: rotate(3.5deg); } 70% { transform: rotate(-2deg); } 88% { transform: rotate(1deg); } }
@keyframes plush-look { 0%, 100% { transform: none; } 20% { transform: translateX(-9px); } 45% { transform: translateX(8px); } 70% { transform: translateX(-4px); } 88% { transform: translateX(2px); } }
@keyframes plush-breathe { 0%, 100% { transform: none; } 50% { transform: scale(1.015, 0.985); } }
@media (prefers-reduced-motion: reduce) { .plush, .plush-eyes { animation: none !important; } }
p { margin: 0; }
.muted { color: var(--muted); }
.notice { border: 1px solid var(--line); border-radius: 8px; padding: 8px 12px; }
.actions { display: flex; flex-direction: column; gap: 8px; margin-top: auto; }
.button { display: block; text-align: center; text-decoration: none; color: var(--text); background: var(--button); border: 1px solid var(--line); border-radius: 8px; padding: 8px 12px; font-weight: 500; }
.button.primary { background: var(--primary); color: var(--primary-text); border-color: var(--primary); }
.button:focus-visible { outline: 1px solid var(--muted); outline-offset: 2px; }
</style>
</head>
<body@@body_class@@>

<h1>@@heading@@</h1>
<p>@@body@@</p>
@@hint@@
@@notice@@
<div class="actions">
@@links@@
</div>
</body>
</html>"#;

/// The `data:` URL of a page (`encodeURIComponent`).
fn page_url(page: &str) -> String {
    const KEEP: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'!')
        .remove(b'~')
        .remove(b'*')
        .remove(b'\'')
        .remove(b'(')
        .remove(b')');
    format!("data:text/html;charset=utf-8,{}", percent_encoding::utf8_percent_encode(page, KEEP))
}

type GoOn = Box<dyn FnOnce(&AppHandle) -> tauri::Result<()> + Send>;

/// The open recovery (`openStartRecovery`).
struct Open {
    request: Request,
    go_on: Option<GoOn>,
    settled: bool,
    busy: bool,
    shown: bool,
    dialog_shown: bool,
}

static OPEN: Mutex<Option<Open>> = Mutex::new(None);

fn with_open<T>(work: impl FnOnce(&mut Open) -> T) -> Option<T> {
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(work)
}

/// The start gate (`recoverFromStartLoop`): without a start loop, `go_on` runs now; else the recovery shows and
/// Try again runs `go_on` later, on the main thread.
pub fn gate(app: &AppHandle, go_on: impl FnOnce(&AppHandle) -> tauri::Result<()> + Send + 'static) -> tauri::Result<()> {
    let Some(summary) = start_attempts::in_loop() else { return go_on(app) };
    tracing::warn!("CodeBot {} is in a start loop. Showing the recovery window.", summary.app_version);
    wait_for_choice(app, summary, Reason::StartLoop, Box::new(go_on))
}

fn reason_of(error: &DbError) -> Reason {
    match error {
        DbError::Newer { .. } => Reason::NewerData,
        _ if error.is_damaged() => Reason::Data(text::DATA_DAMAGED.replace("{error}", &error.to_string())),
        _ => Reason::Data(error.to_string()),
    }
}

pub fn data_did_not_open(app: &AppHandle, error: &DbError, go_on: impl FnOnce(&AppHandle) -> tauri::Result<()> + Send + 'static) -> tauri::Result<()> {
    tracing::error!(%error, "the app data did not open");
    let reason = reason_of(error);
    if matches!(reason, Reason::Data(_)) {
        start_attempts::failed(start_attempts::Failure::Error);
    }
    let summary = start_attempts::summary().unwrap_or_else(|| Summary::of(&app.package_info().version.to_string()));
    wait_for_choice(app, summary, reason, Box::new(go_on))
}

fn wait_for_choice(app: &AppHandle, summary: Summary, reason: Reason, go_on: GoOn) -> tauri::Result<()> {
    let data = crate::user_data_dir(app);
    let database_schema_version = start_attempts::read_database_schema_version(&data);
    let previous_release = match reason {
        Reason::NewerData => None,
        _ => start_attempts::compatible_previous_release(&summary, database_schema_version, codebot_db::schema::latest_schema_version()),
    };
    tracing::info!(
        "Recovery window: database schema {}, last good version {} (schema {}), offered release: {}.",
        database_schema_version.map_or("unknown".to_owned(), |version| version.to_string()),
        summary.last_good_version.as_deref().unwrap_or("none"),
        summary.last_good_schema_version.map_or("unknown".to_owned(), |version| version.to_string()),
        previous_release.as_deref().unwrap_or("latest")
    );
    let request = Request { summary, previous_release, reason };
    *OPEN.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(Open { request: request.clone(), go_on: Some(go_on), settled: false, busy: false, shown: false, dialog_shown: false });
    if let Err(error) = open_window(app, &request) {
        show_dialog_instead(app, &format!("it did not open: {error}"));
        return Ok(());
    }
    let handle = app.clone();
    std::thread::Builder::new().name("codebot-recovery-deadline".into()).spawn(move || {
        std::thread::sleep(WINDOW_SHOW_TIMEOUT);
        if with_open(|open| !open.shown).unwrap_or(false) {
            show_dialog_instead(&handle, "it did not load in time");
        }
    })?;
    Ok(())
}

/// True while the recovery waits for a choice.
pub fn waiting() -> bool {
    with_open(|open| !open.settled).unwrap_or(false)
}

/// A second launch during the recovery (`openStartRecovery.present()`).
pub fn present(app: &AppHandle) {
    let shown = with_open(|open| !open.settled && open.shown && !open.dialog_shown).unwrap_or(false);
    if !shown || shell::test_mode() {
        return;
    }
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn open_window(app: &AppHandle, request: &Request) -> Result<(), String> {
    let url = url::Url::parse(&page_url(&recovery_page(request, None))).map_err(|error| error.to_string())?;
    if let Some(window) = app.get_webview_window(LABEL) {
        return window.navigate(url).map_err(|error| error.to_string());
    }
    let navigation = app.clone();
    let loads = app.clone();
    let blank = url::Url::parse(shell::BLANK_PAGE).map_err(|error| error.to_string())?;
    let builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External(blank))
        .title(text::RECOVERY_WINDOW_TITLE)
        .inner_size(520.0, 640.0)
        .min_inner_size(420.0, 420.0)
        .center()
        .visible(false)
        .focused(!shell::test_mode())
        .on_navigation(move |url| navigate(&navigation, url))
        .on_page_load(move |_, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Finished && payload.url().scheme() == "data" {
                ready_to_show(&loads);
            }
        });
    let window = crate::web_data::apply(app, builder).build().map_err(|error| error.to_string())?;
    window.navigate(url).map_err(|error| error.to_string())?;
    super::renderer_recovery::window_made(&window);
    let closed = app.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            settle(&closed, Action::Quit);
        }
    });
    Ok(())
}

/// `ready-to-show`: the first load shows the window (never in the test mode: it would take the focus).
fn ready_to_show(app: &AppHandle) {
    let first = with_open(|open| {
        let first = !open.shown && !open.dialog_shown && !open.settled;
        if first {
            open.shown = true;
        }
        first
    });
    if first != Some(true) {
        return;
    }
    tracing::info!("the recovery window shows");
    if shell::test_mode() {
        run_test_actions(app);
        return;
    }
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// The navigation handler (`will-navigate`, `will-redirect` and the request filter): only the page's own `data:`
/// URL loads; a recovery link runs its action.
fn navigate(app: &AppHandle, url: &url::Url) -> bool {
    if url.scheme() == "data" || url.as_str() == shell::BLANK_PAGE {
        return true;
    }
    let previous_release = with_open(|open| open.request.previous_release.clone()).flatten();
    if let Some(action) = read_action(url.as_str(), previous_release.as_deref()) {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || choose(&handle, action));
    }
    false
}

/// A choice in the window: Try again and Quit settle; the other actions run (one at a time) and show their notice.
fn choose(app: &AppHandle, action: Action) {
    let start = with_open(|open| {
        if open.busy || open.settled {
            return false;
        }
        if !matches!(action, Action::Retry | Action::Quit) {
            open.busy = true;
        }
        true
    });
    if start != Some(true) {
        return;
    }
    if matches!(action, Action::Retry | Action::Quit) {
        if action == Action::Retry
            && let Some(window) = app.get_webview_window(LABEL)
        {
            let _ = window.hide();
        }
        settle(app, action);
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let notice = run_action(&handle, action).await;
        let request = with_open(|open| {
            open.busy = false;
            open.request.clone()
        });
        if let (Some(notice), Some(request)) = (notice, request)
            && let Some(window) = handle.get_webview_window(LABEL)
            && let Ok(url) = url::Url::parse(&page_url(&recovery_page(&request, Some(notice))))
        {
            let _ = window.navigate(url);
        }
    });
}

/// The end of the recovery: Try again goes on with the start, then the window closes (`recovery?.close()` after the
/// main window opened); Quit quits (`quitFor("quit")`).
fn settle(app: &AppHandle, choice: Action) {
    let go_on = with_open(|open| {
        if open.settled {
            return None;
        }
        open.settled = true;
        Some(open.go_on.take())
    })
    .flatten();
    let Some(go_on) = go_on else { return };
    tracing::info!("Recovery window choice: {}.", choice.name());
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if choice == Action::Retry
            && let Some(go_on) = go_on
            && let Err(error) = go_on(&handle)
        {
            tracing::error!(%error, "the app did not start");
            handle.exit(1);
        }
        // Quit first: its reason is recorded before the window's close can end a Windows or Linux app.
        if choice == Action::Quit {
            super::lifecycle::quit(&handle, "quit");
        }
        if !waiting()
            && let Some(window) = handle.get_webview_window(LABEL)
        {
            let _ = window.destroy();
        }
    });
}

/// `showDialogInstead`: the native dialog takes the place of the window.
fn show_dialog_instead(app: &AppHandle, reason: &str) {
    let request = with_open(|open| {
        if open.settled || open.dialog_shown {
            return None;
        }
        open.dialog_shown = true;
        Some(open.request.clone())
    })
    .flatten();
    let Some(request) = request else { return };
    tracing::warn!("The recovery window cannot show ({reason}). Showing the recovery dialog.");
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.hide();
    }
    let handle = app.clone();
    let started = std::thread::Builder::new().name("codebot-recovery-dialog".into()).spawn(move || {
        let choice = if shell::test_mode() { Action::Quit } else { run_recovery_dialog(&handle, &request) };
        settle(&handle, choice);
    });
    if let Err(error) = started {
        tracing::error!("The recovery dialog failed: {error}");
        settle(app, Action::Quit);
    }
}

/// The web content process of the window stopped (`render-process-gone`).
pub fn renderer_gone(app: &AppHandle, reason: &str) {
    show_dialog_instead(app, &format!("its renderer stopped: {reason}"));
}

/// `runRecoveryDialog`: the dialog again after each action, with its notice, until Try again or Quit.
fn run_recovery_dialog(app: &AppHandle, request: &Request) -> Action {
    let actions = dialog_actions(request);
    let mut notice = None;
    loop {
        let (body, hint) = request.text();
        let detail = [body.as_str(), hint, notice_text(notice).unwrap_or_default()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n");
        let labels: Vec<&'static str> = actions.iter().map(|action| action.label()).collect();
        let action = match native_dialog::show(app, text::RECOVERY_WINDOW_TITLE, request.title(), &detail, &labels) {
            Ok(index) => actions.get(index).copied().unwrap_or(Action::Quit),
            Err(error) => {
                tracing::error!("The recovery dialog failed: {error}");
                Action::Quit
            }
        };
        if matches!(action, Action::Retry | Action::Quit) {
            return action;
        }
        notice = tauri::async_runtime::block_on(run_action(app, action));
    }
}

/// The buttons of the dialog: the five of the window (Windows: the plugin's three).
fn dialog_actions(request: &Request) -> Vec<Action> {
    let actions = request.actions();
    if cfg!(any(target_os = "macos", target_os = "linux")) { actions.to_vec() } else { vec![actions[0], actions[1], actions[4]] }
}

/// `runAction`.
async fn run_action(app: &AppHandle, action: Action) -> Option<Notice> {
    let data = crate::user_data_dir(app);
    match action {
        Action::PreviousVersion | Action::LatestVersion => {
            let version = with_open(|open| open.request.previous_release.clone()).flatten();
            let url = download_url(&data, version.as_deref());
            let opened = url.is_some_and(|url| {
                use tauri_plugin_opener::OpenerExt as _;
                app.opener().open_url(url, None::<&str>).is_ok()
            });
            (!opened).then_some(Notice::ActionFailed)
        }
        Action::OpenDataFolder => {
            use tauri_plugin_opener::OpenerExt as _;
            if app.opener().open_path(data.to_string_lossy(), None::<&str>).is_ok() {
                return None;
            }
            tracing::warn!("Could not open the user data folder from the recovery window.");
            Some(Notice::ActionFailed)
        }
        Action::ExportDiagnostics => match export_start_diagnostics(app, &data).await {
            Ok(true) => Some(Notice::DiagnosticsSaved),
            Ok(false) => None,
            Err(error) => {
                tracing::error!("The recovery action {} failed: {error}", action.name());
                Some(Notice::ActionFailed)
            }
        },
        Action::Retry | Action::Quit => None,
    }
}

/// `downloadUrl`: the installer of the version in the update folder, or the folder itself.
pub fn download_url(data: &Path, version: Option<&str>) -> Option<String> {
    let feed = super::update_feed::for_app(data, super::packaged()).current().url?;
    Some(installer_download_url(&feed, version, std::env::consts::OS, std::env::consts::ARCH))
}

/// `STABLE_VERSION`.
fn stable(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// `releasePageUrl(feedUrl, version)`: the page of a release on GitHub, `None` for a feed on another server.
fn release_page_url(feed: &str, version: Option<&str>) -> Option<String> {
    let repository = feed.strip_prefix("https://github.com/")?.strip_suffix("/releases/latest/download/")?;
    let (owner, name) = repository.split_once('/')?;
    let plain = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte));
    if !plain(owner) || !plain(name) {
        return None;
    }
    let page = version.filter(|version| stable(version)).map_or_else(|| "latest".to_owned(), |version| format!("tag/v{version}"));
    Some(format!("https://github.com/{repository}/releases/{page}"))
}

/// `installerDownloadUrl` without the read of `latest*.yml` (see the module notes). `os` and `arch` are Rust's names.
/// A feed on GitHub gives the page of the release: the folder has no page, and only the files of the newest version.
pub fn installer_download_url(feed: &str, version: Option<&str>, os: &str, arch: &str) -> String {
    if let Some(page) = release_page_url(feed, version) {
        return page;
    }
    let manifest = matches!(
        (os, arch),
        ("windows", "x86_64") | ("macos", "x86_64" | "aarch64") | ("linux", "x86_64" | "aarch64")
    );
    if !manifest {
        return feed.to_owned();
    }
    let Some(version) = version.filter(|version| stable(version)) else { return feed.to_owned() };
    let file = match (os, arch) {
        ("windows", _) => format!("CodeBot-{version}-x64.exe"),
        ("macos", "x86_64") => format!("CodeBot-{version}-x64.dmg"),
        ("macos", _) => format!("CodeBot-{version}-arm64.dmg"),
        (_, "x86_64") => format!("CodeBot-{version}-x86_64.AppImage"),
        _ => format!("CodeBot-{version}-arm64.AppImage"),
    };
    super::update_feed::file_url(feed, &file).map_or_else(|| feed.to_owned(), |url| url.to_string())
}

/// `exportStartDiagnostics`: true when the file is saved, false when the save dialog was cancelled.
async fn export_start_diagnostics(app: &AppHandle, data: &Path) -> Result<bool, String> {
    let summary = with_open(|open| open.request.summary.clone()).ok_or("no recovery")?;
    let now = SystemTime::now();
    let generated_at = super::logs::iso_time(now);
    let request = crate::dialogs::FileRequest {
        directory: app.path().document_dir().ok(),
        file_name: Some(format!("CodeBot-start-diagnostics-{}.json", &generated_at[..10])),
        filters: vec![crate::dialogs::Filter { name: text::JSON_DOCUMENT_FILTER.into(), extensions: vec!["json".into()] }],
        ..Default::default()
    };
    let Some(destination) = crate::dialogs::save(app, &request).await? else { return Ok(false) };
    let diagnostics = start_diagnostics(app, &summary, &generated_at, &data.join("logs"));
    let mut content = serde_json::to_string_pretty(&diagnostics).map_err(|error| error.to_string())?;
    content.push('\n');
    write_private(Path::new(&destination), content.as_bytes()).map_err(|error| error.to_string())?;
    Ok(true)
}

fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(content)
}

/// The diagnostics file: no conversations, URLs, addresses, tokens, file contents, paths or raw error messages.
fn start_diagnostics(app: &AppHandle, summary: &Summary, generated_at: &str, logs: &Path) -> Value {
    json!({
        "schemaVersion": 1,
        "kind": "start-recovery",
        "generatedAt": generated_at,
        "application": {
            "version": app.package_info().version.to_string(),
            "packaged": super::packaged(),
            "platform": node_platform(),
            "architecture": node_arch(),
            "osRelease": os_release(),
            "tauri": tauri::VERSION,
            "webview": tauri::webview_version().ok(),
        },
        "startAttempts": summary,
        "trace": summarize_trace(logs),
        "privacy": "Contains no conversations, URLs, email addresses, tokens, file contents, file paths, or raw error messages.",
    })
}

/// `process.platform`.
fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// `os.arch()`.
fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

/// `os.release()`: the kernel release (Windows: major.minor.build).
#[cfg(unix)]
#[allow(unsafe_code)]
fn os_release() -> Option<String> {
    // SAFETY: `uname` fills the zeroed struct; its fields are NUL-terminated C strings.
    unsafe {
        let mut name: libc::utsname = std::mem::zeroed();
        if libc::uname(&raw mut name) != 0 {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(name.release.as_ptr()).to_string_lossy().into_owned())
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn os_release() -> Option<String> {
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    let mut info = OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    // SAFETY: the struct is sized as the call asks.
    let status = unsafe { windows::Wdk::System::SystemServices::RtlGetVersion(&raw mut info) };
    status.is_ok().then(|| format!("{}.{}.{}", info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber))
}

#[cfg(not(any(unix, windows)))]
fn os_release() -> Option<String> {
    None
}

/// One group of trace spans: kind, name, the durations and the count per outcome.
type TraceGroup = (String, String, Vec<f64>, serde_json::Map<String, Value>);

/// `TraceFile.summarize` of `<data>/logs/trace.ndjson` (and its `.1`): per kind and name, the count, the outcomes,
/// the 95th percentile and the longest time.
pub fn summarize_trace(logs: &Path) -> Value {
    let text: String = ["trace.ndjson.1", "trace.ndjson"].iter().map(|name| std::fs::read_to_string(logs.join(name)).unwrap_or_default()).collect();
    let mut groups: Vec<TraceGroup> = Vec::new();
    for line in text.split('\n') {
        let Ok(Value::Object(span)) = serde_json::from_str::<Value>(line) else { continue };
        let (Some(kind), Some(name), Some(duration), Some(outcome)) = (
            span.get("kind").and_then(Value::as_str),
            span.get("name").and_then(Value::as_str),
            span.get("durationMs").and_then(Value::as_f64),
            span.get("outcome").and_then(Value::as_str),
        ) else {
            continue;
        };
        if !["ipc", "turn", "crash", "connect", "exit"].contains(&kind) {
            continue;
        }
        let index = match groups.iter().position(|group| group.0 == kind && group.1 == name) {
            Some(index) => index,
            None => {
                groups.push((kind.to_owned(), name.to_owned(), Vec::new(), serde_json::Map::new()));
                groups.len() - 1
            }
        };
        let group = &mut groups[index];
        group.2.push(duration);
        let count = group.3.get(outcome).and_then(Value::as_u64).unwrap_or(0) + 1;
        group.3.insert(outcome.to_owned(), count.into());
    }
    // `localeCompare` order: letters without case first, then lower case before upper case.
    let order = |left: &str, right: &str| left.to_lowercase().cmp(&right.to_lowercase()).then_with(|| right.cmp(left));
    groups.sort_by(|left, right| order(&left.0, &right.0).then_with(|| order(&left.1, &right.1)));
    Value::Array(
        groups
            .into_iter()
            .map(|(kind, name, mut durations, outcomes)| {
                durations.sort_by(f64::total_cmp);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
                let p95 = durations[(durations.len() - 1).min((durations.len() as f64 * 0.95).floor() as usize)];
                json!({
                    "kind": kind,
                    "name": name,
                    "count": durations.len(),
                    "outcomes": outcomes,
                    "p95Ms": number(p95),
                    "maxMs": number(durations[durations.len() - 1]),
                })
            })
            .collect(),
    )
}

/// A number as JavaScript writes it: whole numbers without a fraction.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        #[allow(clippy::cast_possible_truncation)]
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// Test mode: the actions of `CODEBOT_SHELL_TEST_RECOVERY_ACTIONS`, through the navigation handler as a click would
/// go, one each second.
fn run_test_actions(app: &AppHandle) {
    let Ok(names) = std::env::var(TEST_ACTIONS_ENV) else { return };
    let handle = app.clone();
    std::thread::spawn(move || {
        for name in names.split(',').map(str::trim).filter(|name| !name.is_empty()) {
            std::thread::sleep(Duration::from_secs(1));
            let Some(window) = handle.get_webview_window(LABEL) else { return };
            let Ok(url) = url::Url::parse(&format!("{ACTION_ORIGIN}/recovery/{name}")) else { continue };
            tracing::info!(action = name, "test mode: the recovery window takes an action");
            let _ = window.navigate(url);
        }
    });
}

/// The native message box with any number of buttons (`dialog.showMessageBox` with `noLink`, the first button the
/// default, the last one the cancel). Returns the index of the button.
mod native_dialog {
    use tauri::AppHandle;

    /// Runs the dialog on the main thread and waits for the answer (call it from another thread).
    pub fn show(app: &AppHandle, title: &str, message: &str, detail: &str, buttons: &[&'static str]) -> Result<usize, String> {
        let (send, answer) = std::sync::mpsc::channel();
        let (title, message, detail, buttons) = (title.to_owned(), message.to_owned(), detail.to_owned(), buttons.to_vec());
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let handle = app.clone();
            std::thread::spawn(move || drop(send.send(plugin(&handle, &title, &message, &detail, &buttons))));
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        app.run_on_main_thread(move || drop(send.send(native(&title, &message, &detail, &buttons)))).map_err(|error| error.to_string())?;
        answer.recv().map_err(|_| "The dialog closed without an answer.".to_owned())?
    }

    #[cfg(target_os = "macos")]
    fn native(title: &str, message: &str, detail: &str, buttons: &[&str]) -> Result<usize, String> {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSAlertStyle};
        use objc2_foundation::NSString;
        let _ = title;
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(message));
        alert.setInformativeText(&NSString::from_str(detail));
        for (index, label) in buttons.iter().enumerate() {
            let button = alert.addButtonWithTitle(&NSString::from_str(label));
            if index + 1 == buttons.len() && index > 0 {
                button.setKeyEquivalent(&NSString::from_str("\u{1b}"));
            }
        }
        let response = alert.runModal();
        usize::try_from(response - NSAlertFirstButtonReturn).map_err(|_| "no button".to_owned())
    }

    #[cfg(target_os = "linux")]
    fn native(title: &str, message: &str, detail: &str, buttons: &[&str]) -> Result<usize, String> {
        use gtk::prelude::*;
        let dialog = gtk::MessageDialog::new(None::<&gtk::Window>, gtk::DialogFlags::MODAL, gtk::MessageType::Warning, gtk::ButtonsType::None, message);
        dialog.set_title(title);
        dialog.set_secondary_text(Some(detail));
        for (index, label) in buttons.iter().enumerate() {
            dialog.add_button(label, gtk::ResponseType::Other(u16::try_from(index).unwrap_or(0)));
        }
        dialog.set_default_response(gtk::ResponseType::Other(0));
        let response = dialog.run();
        dialog.close();
        Ok(match response {
            gtk::ResponseType::Other(index) => usize::from(index),
            _ => buttons.len().saturating_sub(1),
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn plugin(app: &AppHandle, title: &str, message: &str, detail: &str, buttons: &[&str]) -> Result<usize, String> {
        let request = crate::dialogs::MessageRequest {
            kind: tauri_plugin_dialog::MessageDialogKind::Warning,
            title: Some(title.to_owned()),
            text: format!("{message}\n\n{detail}"),
            buttons: buttons.iter().map(|label| (*label).to_owned()).collect(),
            cancel_index: buttons.len().saturating_sub(1),
        };
        tauri::async_runtime::block_on(crate::dialogs::message(app, &request))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::start_attempts::{Failure, Outcome};

    fn request(previous_release: Option<&str>, failures: u64) -> Request {
        Request {
            summary: Summary {
                app_version: "0.80.0".into(),
                consecutive_failures: failures,
                last_failure: Some(Failure::Error),
                last_good_version: Some("0.79.0".into()),
                last_good_schema_version: Some(70),
                loop_version: Some("0.80.0".into()),
                previous_outcome: Outcome::Failed,
            },
            previous_release: previous_release.map(str::to_owned),
            reason: Reason::StartLoop,
        }
    }

    #[test]
    fn the_links_and_their_actions() {
        assert_eq!(action_url(Action::OpenDataFolder), "https://codebot.invalid/recovery/open-data-folder");
        assert_eq!(read_action("https://codebot.invalid/recovery/retry", None), Some(Action::Retry));
        assert_eq!(read_action("https://codebot.invalid/recovery/latest-version", None), Some(Action::LatestVersion));
        // The download that the page does not show is no action.
        assert_eq!(read_action("https://codebot.invalid/recovery/previous-version", None), None);
        assert_eq!(read_action("https://codebot.invalid/recovery/previous-version", Some("0.79.0")), Some(Action::PreviousVersion));
        assert_eq!(read_action("https://codebot.invalid/recovery/latest-version", Some("0.79.0")), None);
        for url in ["https://codebot.invalid/recovery/retry?x", "https://codebot.invalid/recovery/other", "https://example.com/recovery/quit"] {
            assert_eq!(read_action(url, None), None, "{url}");
        }
        assert_eq!(request(None, 3).actions(), [Action::Retry, Action::LatestVersion, Action::ExportDiagnostics, Action::OpenDataFolder, Action::Quit]);
        assert_eq!(request(Some("0.79.0"), 3).actions()[1], Action::PreviousVersion);
    }

    #[test]
    fn the_page_is_that_of_electron() {
        let page = recovery_page(&request(Some("0.79.0"), 3), None);
        assert!(page.contains("<body class=\"intro\">"));
        assert!(page.contains("<title>CodeBot recovery</title>"));
        assert!(page.contains("<h1>CodeBot did not open</h1>"));
        assert!(page.contains("<p>CodeBot 0.80.0 stopped before it opened, 3 times in a row. Your local data was not reset or overwritten.</p>"));
        assert!(page.contains(&format!("<p class=\"muted\">{}</p>", text::RECOVERY_HINT)));
        assert!(page.contains(
            "<div class=\"actions\">\n<a class=\"button primary\" href=\"https://codebot.invalid/recovery/retry\">Try again</a>\n<a class=\"button\" href=\"https://codebot.invalid/recovery/previous-version\">Download previous version</a>\n<a class=\"button\" href=\"https://codebot.invalid/recovery/export-diagnostics\">Export diagnostics</a>\n<a class=\"button\" href=\"https://codebot.invalid/recovery/open-data-folder\">Open data folder</a>\n<a class=\"button\" href=\"https://codebot.invalid/recovery/quit\">Quit</a>\n</div>"
        ));
        let page = recovery_page(&request(None, 1), Some(Notice::DiagnosticsSaved));
        assert!(page.contains("<body>"));
        assert!(page.contains("1 time in a row"));
        assert!(page.contains(&format!("<p class=\"muted\">{}</p>", text::RECOVERY_HINT_LATEST)));
        assert!(page.contains("<p class=\"notice\" role=\"status\">The diagnostics file is saved.</p>"));
        assert!(page.contains("recovery/latest-version\">Download latest version</a>"));
        assert_eq!(escape_html("<a href=\"x\">'&'</a>"), "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;");
        // The style and the policy are those of the TypeScript page.
        let source = std::fs::read_to_string(format!("{}/../../src/main/start-recovery-window.ts", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let style = |text: &str| text.split("<style>").nth(1).and_then(|rest| rest.split("</style>").next()).unwrap().to_owned();
        assert_eq!(style(PAGE), style(&source));
        assert!(source.contains(r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'">"#));
        assert!(PAGE.contains(r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'">"#));
        for line in ["const ACTION_ORIGIN = \"https://codebot.invalid\";", "const WINDOW_SHOW_TIMEOUT_MS = 15_000;", "width: 520,", "height: 640,", "minWidth: 420,", "minHeight: 420,"] {
            assert!(source.contains(line), "{line}");
        }
    }

    #[test]
    fn data_that_does_not_open_has_its_own_page() {
        let newer = Request { reason: Reason::NewerData, ..request(None, 0) };
        let page = recovery_page(&newer, None);
        assert!(page.contains("<h1>Install the latest CodeBot</h1>"));
        assert!(page.contains("this version (0.80.0) cannot open it"));
        assert!(!page.contains("<p class=\"muted\">"));
        assert_eq!(newer.actions()[..2], [Action::LatestVersion, Action::Retry]);
        let damaged = Request { reason: Reason::Data("The <data> is damaged.".into()), ..request(Some("0.79.0"), 1) };
        let page = recovery_page(&damaged, None);
        assert!(page.contains("<h1>CodeBot couldn’t start</h1>"));
        assert!(page.contains("<p>The &lt;data&gt; is damaged.<br><br>Your local data was not reset or overwritten."));
        assert!(page.contains(text::RECOVERY_HINT));
        assert_eq!(damaged.actions()[..2], [Action::Retry, Action::PreviousVersion]);
    }

    #[test]
    fn a_damaged_data_file_is_named_as_damaged() {
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join("codebot.db"), "no database".repeat(400)).unwrap();
        let Err(error) = codebot_db::store::CodeBotDb::open_for_app(data.path(), "0.80.0") else { panic!("damaged data opened") };
        assert!(error.is_damaged());
        let Reason::Data(message) = reason_of(&error) else { panic!("damaged data counts as newer data") };
        assert_eq!(message, "The file with your data is damaged (file is not a database).");
        assert!(matches!(reason_of(&DbError::Newer { database: 9, supported: 8, project: false }), Reason::NewerData));
        let Reason::Data(message) = reason_of(&DbError::Message("No space.".into())) else { panic!("no reason") };
        assert_eq!(message, "No space.");
    }

    #[test]
    fn the_page_url_is_encoded_as_encode_uri_component() {
        assert_eq!(page_url("a b<'(x)!*~._-é"), "data:text/html;charset=utf-8,a%20b%3C'(x)!*~._-%C3%A9");
        assert!(url::Url::parse(&page_url(&recovery_page(&request(None, 3), None))).is_ok());
    }

    #[test]
    fn a_download_from_github_opens_the_page_of_the_release() {
        let feed = super::super::update_feed::RELEASE_FEED_URL;
        let page = feed.strip_suffix("latest/download/").unwrap();
        for (os, arch) in [("macos", "aarch64"), ("windows", "x86_64"), ("windows", "aarch64"), ("linux", "x86_64")] {
            assert_eq!(installer_download_url(feed, Some("0.79.0"), os, arch), format!("{page}tag/v0.79.0"));
            assert_eq!(installer_download_url(feed, None, os, arch), format!("{page}latest"));
        }
        let other = "https://github.com/a/b/c/releases/latest/download/";
        assert_eq!(installer_download_url(other, None, "macos", "aarch64"), other);
    }

    #[test]
    fn the_installer_urls_follow_electron() {
        let feed = "https://example.com/releases/download/latest/?token=1";
        assert_eq!(installer_download_url(feed, Some("0.79.0"), "macos", "aarch64"), "https://example.com/releases/download/latest/CodeBot-0.79.0-arm64.dmg?token=1");
        assert_eq!(installer_download_url(feed, Some("0.79.0"), "macos", "x86_64"), "https://example.com/releases/download/latest/CodeBot-0.79.0-x64.dmg?token=1");
        assert_eq!(installer_download_url(feed, Some("0.79.0"), "windows", "x86_64"), "https://example.com/releases/download/latest/CodeBot-0.79.0-x64.exe?token=1");
        assert_eq!(installer_download_url(feed, Some("0.79.0"), "linux", "x86_64"), "https://example.com/releases/download/latest/CodeBot-0.79.0-x86_64.AppImage?token=1");
        assert_eq!(installer_download_url(feed, Some("0.79.0"), "linux", "aarch64"), "https://example.com/releases/download/latest/CodeBot-0.79.0-arm64.AppImage?token=1");
        assert_eq!(installer_download_url(feed, Some("0.79.0"), "windows", "aarch64"), feed);
        assert_eq!(installer_download_url(feed, Some("0.79.0-beta.1"), "macos", "aarch64"), feed);
        assert_eq!(installer_download_url(feed, None, "macos", "aarch64"), feed);
        let source = std::fs::read_to_string(format!("{}/../../src/main/app-update/installer-download.ts", env!("CARGO_MANIFEST_DIR"))).unwrap();
        for line in [
            "if (platform === \"win32\") return `CodeBot-${version}-x64.exe`;",
            "if (platform === \"darwin\") return `CodeBot-${version}-${arch}.dmg`;",
            "return `CodeBot-${version}-${arch === \"x64\" ? \"x86_64\" : \"arm64\"}.AppImage`;",
        ] {
            assert!(source.contains(line), "{line}");
        }
    }

    #[test]
    fn the_trace_summary_groups_the_spans() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(summarize_trace(dir.path()), json!([]));
        std::fs::write(
            dir.path().join("trace.ndjson.1"),
            "{\"kind\":\"ipc\",\"name\":\"b\",\"durationMs\":5,\"outcome\":\"ok\"}\nnot json\n",
        )
        .unwrap();
        let mut lines = String::new();
        for duration in 1..=20 {
            lines.push_str(&format!("{{\"kind\":\"ipc\",\"name\":\"b\",\"durationMs\":{duration},\"outcome\":\"ok\"}}\n"));
        }
        lines.push_str("{\"kind\":\"ipc\",\"name\":\"b\",\"durationMs\":2.5,\"outcome\":\"error\"}\n");
        lines.push_str("{\"kind\":\"exit\",\"name\":\"quit\",\"durationMs\":0,\"outcome\":\"requested\"}\n");
        lines.push_str("{\"kind\":\"other\",\"name\":\"x\",\"durationMs\":0,\"outcome\":\"ok\"}\n");
        lines.push_str("{\"kind\":\"ipc\",\"name\":\"a\",\"durationMs\":\"1\",\"outcome\":\"ok\"}\n");
        lines.push_str("{\"kind\":\"ipc\",\"name\":\"B\",\"durationMs\":1,\"outcome\":\"ok\"}\n");
        std::fs::write(dir.path().join("trace.ndjson"), lines).unwrap();
        assert_eq!(
            summarize_trace(dir.path()),
            json!([
                {"kind": "exit", "name": "quit", "count": 1, "outcomes": {"requested": 1}, "p95Ms": 0, "maxMs": 0},
                {"kind": "ipc", "name": "b", "count": 22, "outcomes": {"ok": 21, "error": 1}, "p95Ms": 19, "maxMs": 20},
                {"kind": "ipc", "name": "B", "count": 1, "outcomes": {"ok": 1}, "p95Ms": 1, "maxMs": 1},
            ])
        );
    }
}
