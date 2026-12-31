//! The windows whose web content process stopped: port of the `render-process-gone` handlers of
//! `src/main/main-window.ts`.
//!
//! - The main window, a chat window and a remote window load their page again, at most 3 times in 60 s
//!   (`RENDERER_RELOAD_MAX`, `RENDERER_RELOAD_WINDOW_MS`), each later time after a longer wait (`RELOAD_DELAYS`). After
//!   that the window shows `stopped.html` with a Reload link, and tries once more after `SCREEN_RETRY`. When that page
//!   stops too, the main window asks (Reload or Quit) and another window closes. Not during the quit.
//! - The Team WebRTC page is lost at once, so the host connection starts again in a new page.
//!
//! The stop comes from the platform: macOS `webViewWebContentProcessDidTerminate:` (the builder's
//! `on_web_content_process_terminate` in `main.rs`, no reason: a crash, a kill or the memory limit), Windows
//! WebView2 `ProcessFailed` (kind "render process exited", with its reason), Linux WebKitGTK `web-process-terminated`
//! (with its reason).
//!
//! The hidden reload of the main window (WS, `ws_groups/hidden_reload.rs`) reads the page's state here:
//! `can_reload_main` (`canReload`), `main_page_busy` (`isLoading() || isCrashed()`), `main_page_navigated_at` (the
//! last navigation) and runs `reload_main_in_new_process` (`reloadInNewRenderer`).
use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, WebviewWindow};

use crate::shell;

use super::{text, window_rebuild};

/// `RENDERER_RELOAD_MAX`.
pub const RELOAD_MAX: usize = 3;
/// `RENDERER_RELOAD_WINDOW_MS`.
pub const RELOAD_WINDOW: Duration = Duration::from_millis(60_000);
/// `RESTARTED_RENDERER_QUERY`.
pub const RESTARTED_QUERY: &str = "restarted";
/// `RENDERER_EXIT_WAIT_MS`: how long `reloadInNewRenderer` waits for the ended process.
pub const EXIT_WAIT: Duration = Duration::from_millis(5_000);
/// The wait before each reload of a page that stops again and again.
pub const RELOAD_DELAYS: [Duration; RELOAD_MAX] = [Duration::ZERO, Duration::from_secs(2), Duration::from_secs(8)];
/// When a page that shows the stop screen is loaded again without a click.
pub const SCREEN_RETRY: Duration = Duration::from_secs(300);
/// The page that a window shows after its page stopped again and again (`web/stopped.html`).
pub const STOPPED_PAGE: &str = "/stopped.html";
pub const START_RETRY: Duration = Duration::from_secs(60);
/// How often the wait looks at the page's state.
const EXIT_POLL: Duration = Duration::from_millis(25);

/// `RenderProcessGoneDetails.reason` of the platform's stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Crashed,
    Oom,
    Killed,
    AbnormalExit,
    LaunchFailed,
    Other,
}

impl Reason {
    pub fn name(self) -> &'static str {
        match self {
            Self::Crashed => "crashed",
            Self::Oom => "oom",
            Self::Killed => "killed",
            Self::AbnormalExit => "abnormal-exit",
            Self::LaunchFailed => "launch-failed",
            Self::Other => "other",
        }
    }

    /// `RELOADABLE_RENDERER_EXITS`.
    pub fn reloadable(self) -> bool {
        matches!(self, Self::Crashed | Self::Oom | Self::Killed | Self::AbnormalExit)
    }
}

/// What a stop of the main page does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Ignore,
    Reload(Duration),
    Screen,
    Ask,
}

/// The state of `createMainWindowController` for the stops.
#[derive(Debug, Default)]
pub struct State {
    reloads: Vec<Instant>,
    first_load_pending: bool,
    crashed: bool,
    dialog_open: bool,
    ask_when_shown: bool,
    loading: bool,
    screen: bool,
    url: Option<url::Url>,
    navigated_at: Option<Instant>,
    expected_exit: bool,
}

impl State {
    /// A main window was made: its first load is pending (`firstLoadPending`).
    pub fn window_made(&mut self) {
        self.first_load_pending = true;
        self.crashed = false;
        self.ask_when_shown = false;
        self.screen = false;
    }

    /// The main page started a load: it is no longer stopped (`isCrashed()`).
    pub fn load_started(&mut self) {
        self.crashed = false;
        self.ask_when_shown = false;
        self.loading = true;
    }

    pub fn loading_url(&mut self, url: url::Url) {
        if url.path() != STOPPED_PAGE {
            self.screen = false;
            self.url = Some(url);
        }
    }

    pub fn load_finished(&mut self) {
        self.first_load_pending = false;
        self.loading = false;
    }

    /// The `render-process-gone` handler. An expected stop (`isExpectedRendererExit`, the hidden reload's own) marks
    /// the page stopped and nothing else.
    pub fn gone(&mut self, now: Instant, quitting: bool, reason: Reason) -> Step {
        self.crashed = true;
        self.loading = false;
        if self.expected_exit {
            return Step::Ignore;
        }
        self.reloads.retain(|time| now.saturating_duration_since(*time) < RELOAD_WINDOW);
        if quitting || !reason.reloadable() {
            return Step::Ignore;
        }
        if self.screen {
            return Step::Ask;
        }
        let Some(delay) = RELOAD_DELAYS.get(self.reloads.len()) else {
            self.screen = true;
            return Step::Screen;
        };
        self.reloads.push(now);
        Step::Reload(*delay)
    }

    /// The guard of `askAfterRendererStopped`: true when the dialog may open now. A hidden window asks when shown.
    pub fn may_ask(&mut self, visible: bool) -> bool {
        if self.dialog_open || !self.crashed {
            return false;
        }
        if !visible {
            self.ask_when_shown = true;
            return false;
        }
        self.ask_when_shown = false;
        self.dialog_open = true;
        true
    }

    /// The answer of the dialog: true when the page loads again (Reload). Quit keeps the count.
    pub fn answered(&mut self, reload: bool) {
        self.dialog_open = false;
        if reload {
            self.reloads.clear();
        }
    }

    /// The window is shown: true when it must ask now.
    pub fn shown(&mut self) -> bool {
        std::mem::take(&mut self.ask_when_shown)
    }

    /// `canReload` without `isQuitting` and `closeConfirmationOpen` (the lifecycle's flags).
    pub fn can_reload(&self) -> bool {
        !self.first_load_pending && !self.dialog_open
    }

    /// `contents.isLoading() || contents.isCrashed()`.
    pub fn busy(&self) -> bool {
        self.loading || self.crashed
    }
}

/// The app state of this module: the main window's page and the pages of the other app windows.
#[derive(Default)]
pub struct Recovery {
    main: Mutex<State>,
    others: Mutex<HashMap<String, State>>,
}

fn with_state<T>(app: &AppHandle, run: impl FnOnce(&mut State) -> T) -> Option<T> {
    let recovery = app.try_state::<Recovery>()?;
    let mut state = recovery.main.lock().unwrap_or_else(|e| e.into_inner());
    Some(run(&mut state))
}

fn with_page<T>(app: &AppHandle, label: &str, run: impl FnOnce(&mut State) -> T) -> Option<T> {
    if label == shell::MAIN_LABEL {
        return with_state(app, run);
    }
    let recovery = app.try_state::<Recovery>()?;
    let mut others = recovery.others.lock().unwrap_or_else(|e| e.into_inner());
    Some(run(others.entry(label.to_owned()).or_default()))
}

/// The windows whose pages come back by themselves.
pub fn recovers(label: &str) -> bool {
    label == shell::MAIN_LABEL || label.starts_with(shell::CHAT_PREFIX) || label.starts_with(shell::REMOTE_WINDOW_PREFIX)
}

pub fn page_stopped(app: &AppHandle, label: &str) -> bool {
    with_page(app, label, |state| state.crashed).unwrap_or(false)
}

pub fn known_url(app: &AppHandle, label: &str) -> Option<url::Url> {
    with_page(app, label, |state| state.url.clone()).flatten()
}

pub fn page_stopped_or_loading(app: &AppHandle, label: &str) -> bool {
    with_page(app, label, |state| state.busy()).unwrap_or(true)
}

/// A main window was made (and, off macOS, the stops of each app window are followed).
pub fn window_made(window: &WebviewWindow) {
    if recovers(window.label()) {
        with_page(window.app_handle(), window.label(), State::window_made);
    }
    watch(window);
}

/// `Builder::on_page_load` of an app window's page. A started load is the page's navigation (`did-navigate`).
pub fn page_load(app: &AppHandle, label: &str, url: &url::Url, started: bool) {
    if !started && shell::test_mode() {
        report_content_process(app, label, url);
    }
    if !recovers(label) {
        return;
    }
    with_page(app, label, |state| {
        if started {
            state.load_started();
            state.loading_url(url.clone());
            state.navigated_at = Some(Instant::now());
        } else {
            state.load_finished();
        }
    });
}

/// `canReload` of the main window: `!isQuitting() && !firstLoadPending && !rendererStoppedDialogOpen &&
/// !closeConfirmationOpen`.
pub fn can_reload_main(app: &AppHandle) -> bool {
    !super::lifecycle::quitting(app)
        && !super::lifecycle::close_confirmation_open(app)
        && with_state(app, |state| state.can_reload()).unwrap_or(false)
}

/// `contents.isLoading() || contents.isCrashed()` of the main page.
pub fn main_page_busy(app: &AppHandle) -> bool {
    with_state(app, |state| state.busy()).unwrap_or(false)
}

/// The time of the main page's last navigation (`did-navigate`).
pub fn main_page_navigated_at(app: &AppHandle) -> Option<Instant> {
    with_state(app, |state| state.navigated_at).flatten()
}

/// `reloadInNewRenderer`: when the main page has no content process of its own (none, or one it shares with another
/// web view), it loads again in the same process (`loadRenderer(window, { restarted: true })`). Else the stop is
/// expected (`expectRendererExit`: no log, no count, no question), the process ends, the reload waits for the stop
/// (at most `RENDERER_EXIT_WAIT_MS`) and the page loads again with `restarted=1`.
pub fn reload_main_in_new_process(app: &AppHandle) -> impl Future<Output = Result<(), String>> + Send + 'static {
    let app = app.clone();
    async move {
        if app.get_webview(shell::MAIN_LABEL).is_none() {
            return Err("The main window is gone.".to_owned());
        }
        let own = own_content_process(&app, shell::MAIN_LABEL).await;
        let Some(pid) = own else {
            tracing::info!("The main window shares its renderer process, so it loads again in the same process.");
            return load_restarted(&app);
        };
        with_state(&app, |state| {
            state.expected_exit = true;
            state.crashed = false;
        });
        let ended = end_process(pid);
        if ended.is_ok() {
            let deadline = Instant::now() + EXIT_WAIT;
            while Instant::now() < deadline && with_state(&app, |state| !state.crashed).unwrap_or(false) {
                tokio::time::sleep(EXIT_POLL).await;
            }
        }
        with_state(&app, |state| state.expected_exit = false);
        ended?;
        if app.get_webview(shell::MAIN_LABEL).is_none() {
            return Ok(());
        }
        load_restarted(&app)
    }
}

fn report_content_process(app: &AppHandle, label: &str, url: &url::Url) {
    let Some(webview) = app.get_webview(label) else { return };
    let (label, path) = (label.to_owned(), url.path().to_owned());
    tauri::async_runtime::spawn(async move {
        if let Some(pid) = content_process_id(&webview).await {
            tracing::info!(window = %label, pid, path = %path, "The content process of a page.");
        }
    });
}

#[cfg(target_os = "linux")]
pub fn end_stuck_page(app: &AppHandle, label: &str) {
    use webkit2gtk::WebViewExt;
    let Some(window) = app.get_webview_window(label) else { return };
    if let Err(error) = window.with_webview(|platform| platform.inner().terminate_web_process()) {
        tracing::warn!(window = %label, %error, "The page was not ended");
    }
}

/// Ends the content process of a page that does not answer. The stop then loads the page again.
#[cfg(not(target_os = "linux"))]
pub fn end_stuck_page(app: &AppHandle, label: &str) {
    let (app, label) = (app.clone(), label.to_owned());
    tauri::async_runtime::spawn(async move {
        if app.get_webview(&label).is_none() {
            return;
        }
        match own_content_process(&app, &label).await.map(end_process) {
            Some(Ok(())) => {}
            Some(Err(error)) => tracing::warn!(window = %label, %error, "The page was not ended"),
            None => reload(&app, &label),
        }
    });
}

pub async fn page_process(app: &AppHandle, label: &str) -> Option<i32> {
    own_content_process(app, label).await
}

/// The content process of a page when no other web view uses it.
async fn own_content_process(app: &AppHandle, label: &str) -> Option<i32> {
    let main = app.get_webview(label)?;
    let pid = content_process_id(&main).await?;
    for other in app.webviews().into_values() {
        if other.label() != main.label() && content_process_id(&other).await == Some(pid) {
            return None;
        }
    }
    Some(pid)
}

/// The content process of a page (`getOSProcessId`): macOS `_webProcessIdentifier`. Windows (WebView2 shares one
/// renderer between pages of a profile) and Linux (WebKitGTK names no process) give none, so the page loads again in
/// its process.
async fn content_process_id(webview: &tauri::Webview) -> Option<i32> {
    #[cfg(target_os = "macos")]
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        webview.with_webview(move |platform| {
            let _ = sender.send(mac::content_process(platform.inner()));
        }).ok()?;
        tokio::time::timeout(Duration::from_secs(10), receiver).await.ok()?.ok()?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = webview;
        None
    }
}

/// `contents.forcefullyCrashRenderer()`.
#[cfg(unix)]
#[allow(unsafe_code)]
fn end_process(pid: i32) -> Result<(), String> {
    if pid <= 0 || pid == std::process::id() as i32 {
        return Err("The page has no content process of its own.".to_owned());
    }
    // SAFETY: `kill` only sends a signal to the given process id.
    if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
        Ok(())
    } else {
        Err(format!("The renderer process could not be ended: {}", std::io::Error::last_os_error()))
    }
}

#[cfg(not(unix))]
fn end_process(_pid: i32) -> Result<(), String> {
    Err("The renderer process cannot be ended on this system.".to_owned())
}

/// `loadRenderer(window, { restarted: true })` on the main thread.
fn load_restarted(app: &AppHandle) -> Result<(), String> {
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let Some(window) = handle.get_webview(shell::MAIN_LABEL) else { return };
        let loaded = window.url().map(|url| restarted_url(url, &shell::render_mode())).and_then(|url| window.navigate(url));
        if let Err(error) = loaded.or_else(|_| window.reload()) {
            tracing::error!(%error, "Could not load the main window again");
        }
    })
    .map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use objc2::runtime::{AnyObject, MessageReceiver};
    use objc2::{msg_send, sel};
    use std::ffi::c_void;

    /// `-[WKWebView _webProcessIdentifier]` (as WS's `ws_groups/process_memory.rs`), when the page has a process.
    pub fn content_process(web_view: *mut c_void) -> Option<i32> {
        // SAFETY: `with_webview` gives the live WKWebView of the page on the main thread.
        let view = unsafe { web_view.cast::<AnyObject>().as_ref() }?;
        let selector = sel!(_webProcessIdentifier);
        // SAFETY: `respondsToSelector:` is an NSObject method; the private selector is sent only when it answers yes.
        let responds: bool = unsafe { msg_send![view, respondsToSelector: selector] };
        if !responds {
            return None;
        }
        // SAFETY: `_webProcessIdentifier` takes no argument and returns a `pid_t`.
        let pid: i32 = unsafe { view.send_message(selector, ()) };
        (pid > 0).then_some(pid)
    }
}

/// The main window was shown or got the focus (the `show` event).
pub fn shown(app: &AppHandle) {
    if with_state(app, State::shown) == Some(true) {
        ask(app);
    }
}

/// The web content process of the window `label` stopped.
pub fn gone(app: &AppHandle, label: &str, reason: Reason) {
    if label == super::start_recovery::LABEL {
        super::start_recovery::renderer_gone(app, reason.name());
        return;
    }
    if crate::team_webrtc::is_page(label) {
        tracing::warn!(window = label, reason = reason.name(), "The page of the host connection stopped. It starts again.");
        crate::team_webrtc::page_gone(app, label);
        return;
    }
    if !recovers(label) {
        return;
    }
    let quitting = super::lifecycle::quitting(app);
    let step = with_page(app, label, |state| state.gone(Instant::now(), quitting, reason));
    tracing::warn!(window = label, reason = reason.name(), step = ?step, "The window renderer stopped.");
    match step {
        Some(Step::Reload(delay)) => reload_after(app, label, delay),
        Some(Step::Screen) => show_stopped(app, label),
        Some(Step::Ask) if label == shell::MAIN_LABEL => ask(app),
        Some(Step::Ask) => {
            if let Some(window) = app.get_window(label) {
                let _ = window.destroy();
            }
        }
        Some(Step::Ignore) if cfg!(windows) && reason == Reason::LaunchFailed && !quitting => {
            window_rebuild::start_later(app, label, START_RETRY);
        }
        Some(Step::Ignore) | None => {}
    }
}

fn reload_after(app: &AppHandle, label: &str, delay: Duration) {
    let (app, label) = (app.clone(), label.to_owned());
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        reload(&app, &label);
    });
}

/// `reloadStoppedRenderer`: the page again (the main window's with `restarted=1`, as `loadRenderer(window, {
/// restarted: true })`), after the current event.
fn reload(app: &AppHandle, label: &str) {
    let (handle, label) = (app.clone(), label.to_owned());
    let _ = app.run_on_main_thread(move || {
        let Some(window) = handle.get_webview(&label) else { return };
        let known = with_page(&handle, &label, |state| state.url.clone()).flatten().map_or_else(|| window.url(), Ok);
        let main = label == shell::MAIN_LABEL;
        let loaded =
            known.and_then(|url| window.navigate(if main { restarted_url(url, &shell::render_mode()) } else { url }));
        if let Err(error) = loaded.or_else(|_| window.reload()) {
            tracing::error!(window = %label, %error, "Could not reload a window after its renderer stopped");
        }
    });
}

fn show_stopped(app: &AppHandle, label: &str) {
    let (handle, label) = (app.clone(), label.to_owned());
    let _ = app.run_on_main_thread({
        let label = label.clone();
        move || {
            let Some(window) = handle.get_webview(&label) else { return };
            let known = with_page(&handle, &label, |state| state.url.clone()).flatten().map_or_else(|| window.url(), Ok);
            let shown = known.and_then(|url| window.navigate(stopped_url(url)));
            if let Err(error) = shown {
                tracing::error!(window = %label, %error, "Could not show the stop screen");
            }
        }
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(SCREEN_RETRY).await;
        if with_page(&app, &label, |state| state.screen) == Some(true) && !super::lifecycle::quitting(&app) {
            reload(&app, &label);
        }
    });
}

pub fn stopped_url(mut url: url::Url) -> url::Url {
    url.set_path(STOPPED_PAGE);
    url.set_fragment(None);
    url
}

/// `appRendererUrl` with `restarted=1`: the app page of the window's origin, no route.
pub fn restarted_url(mut url: url::Url, mode: &str) -> url::Url {
    url.set_path("/index.html");
    url.set_fragment(None);
    url.query_pairs_mut().clear().append_pair("mode", mode).append_pair(RESTARTED_QUERY, "1");
    url
}

/// `askAfterRendererStopped`: a warning with Reload (default, and the answer of Escape) and Quit.
fn ask(app: &AppHandle) {
    let Some(window) = app.get_window(shell::MAIN_LABEL) else { return };
    let visible = window.is_visible().unwrap_or(false);
    if with_state(app, |state| state.may_ask(visible)) != Some(true) {
        return;
    }
    let handle = app.clone();
    let buttons = [text::RENDERER_STOPPED_RELOAD, text::QUIT_CONFIRM];
    super::lifecycle::ask(
        app,
        tauri_plugin_dialog::MessageDialogKind::Warning,
        app.get_webview_window(shell::MAIN_LABEL).as_ref(),
        text::RENDERER_STOPPED_TITLE,
        text::RENDERER_STOPPED_BODY,
        &buttons,
        0,
        move |response| {
            let quit = response == 1;
            with_state(&handle, |state| state.answered(!quit));
            if handle.get_webview(shell::MAIN_LABEL).is_none() || super::lifecycle::quitting(&handle) {
                return;
            }
            if quit {
                super::lifecycle::quit(&handle, "renderer_stopped");
            } else {
                reload(&handle, shell::MAIN_LABEL);
            }
        },
    );
}

/// macOS: the builder's `on_web_content_process_terminate` brings the stops (`main.rs`).
#[cfg(target_os = "macos")]
fn watch(_window: &WebviewWindow) {}

/// Windows: WebView2 `ProcessFailed` of the main frame's process.
#[cfg(windows)]
#[allow(unsafe_code)]
fn watch(window: &WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_REASON, ICoreWebView2ProcessFailedEventArgs2,
    };
    use windows_core::Interface;
    let (app, label) = (window.app_handle().clone(), window.label().to_owned());
    let _ = window.with_webview(move |platform| unsafe {
        let Ok(core) = platform.controller().CoreWebView2() else { return };
        let handler = webview2_com::ProcessFailedEventHandler::create(Box::new(move |_sender, args| {
            let Some(args) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            args.ProcessFailedKind(&mut kind)?;
            if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                window_rebuild::start(&app, window_rebuild::Why::BrowserEnded);
                return Ok(());
            }
            if kind != COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                return Ok(());
            }
            let reason = args.cast::<ICoreWebView2ProcessFailedEventArgs2>().ok().and_then(|args| {
                let mut reason = COREWEBVIEW2_PROCESS_FAILED_REASON::default();
                args.Reason(&mut reason).ok().map(|()| reason.0)
            });
            gone(&app, &label, windows_reason(reason));
            Ok(())
        }));
        let mut token = 0i64;
        if let Err(error) = core.add_ProcessFailed(&handler, &mut token) {
            tracing::warn!(%error, "the stops of the web content process are not followed");
        }
    });
}

/// `COREWEBVIEW2_PROCESS_FAILED_REASON` (no reason on an old WebView2: a crash).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_reason(reason: Option<i32>) -> Reason {
    match reason {
        // UNEXPECTED
        Some(0) => Reason::AbnormalExit,
        // UNRESPONSIVE, TERMINATED
        Some(1 | 2) => Reason::Killed,
        // CRASHED
        Some(3) | None => Reason::Crashed,
        // LAUNCH_FAILED
        Some(4) => Reason::LaunchFailed,
        // OUT_OF_MEMORY
        Some(5) => Reason::Oom,
        // PROFILE_DELETED and later ones
        Some(_) => Reason::Other,
    }
}

/// Linux: WebKitGTK `web-process-terminated`.
#[cfg(target_os = "linux")]
fn watch(window: &WebviewWindow) {
    use webkit2gtk::{WebProcessTerminationReason, WebViewExt};
    let (app, label) = (window.app_handle().clone(), window.label().to_owned());
    let _ = window.with_webview(move |platform| {
        platform.inner().connect_web_process_terminated(move |_, reason| {
            let reason = match reason {
                WebProcessTerminationReason::Crashed => Reason::Crashed,
                WebProcessTerminationReason::ExceededMemoryLimit => Reason::Oom,
                WebProcessTerminationReason::TerminatedByApi => Reason::Killed,
                _ => Reason::Other,
            };
            gone(&app, &label, reason);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_reloads_three_times_a_minute_then_shows_the_stop_screen() {
        let mut state = State::default();
        let start = Instant::now();
        state.window_made();
        for (second, delay) in (0..).zip(RELOAD_DELAYS) {
            assert_eq!(state.gone(start + Duration::from_secs(second), false, Reason::Oom), Step::Reload(delay));
        }
        assert_eq!(state.gone(start + Duration::from_secs(10), false, Reason::Crashed), Step::Screen);
        state.loading_url(stopped_url(url::Url::parse("tauri://localhost/index.html?mode=app").unwrap()));
        assert_eq!(state.gone(start + Duration::from_secs(10), false, Reason::Crashed), Step::Ask);
        assert!(!state.may_ask(false), "hidden: later");
        assert!(state.shown());
        assert!(!state.shown());
        assert!(state.may_ask(true));
        assert!(!state.may_ask(true), "one dialog");
        state.answered(true);
        state.loading_url(url::Url::parse("tauri://localhost/index.html?mode=app").unwrap());
        assert_eq!(state.gone(start + Duration::from_secs(11), false, Reason::Killed), Step::Reload(Duration::ZERO));
        assert_eq!(state.gone(start + Duration::from_secs(70), true, Reason::Crashed), Step::Ignore, "quitting");
        assert_eq!(state.gone(start + Duration::from_secs(70), false, Reason::LaunchFailed), Step::Ignore);
        state.load_started();
        assert!(!state.may_ask(true), "no longer stopped");
        // Old reloads leave the 60 s window.
        let mut state = State::default();
        for (second, delay) in (0..).zip(RELOAD_DELAYS) {
            assert_eq!(state.gone(start + Duration::from_secs(second), false, Reason::Crashed), Step::Reload(delay));
        }
        assert_eq!(state.gone(start + Duration::from_secs(60), false, Reason::Crashed), Step::Reload(RELOAD_DELAYS[2]));
    }

    #[test]
    fn the_hidden_reload_reads_the_page_state_and_its_own_stop_is_quiet() {
        let mut state = State::default();
        state.window_made();
        assert!(!state.can_reload(), "first load pending");
        state.load_started();
        assert!(state.busy(), "loading");
        state.load_finished();
        assert!(state.can_reload() && !state.busy());
        // The hidden reload ends the process itself: marked stopped, not counted, no question.
        state.expected_exit = true;
        let now = Instant::now();
        assert_eq!(state.gone(now, false, Reason::Killed), Step::Ignore);
        assert!(state.busy() && state.reloads.is_empty());
        state.expected_exit = false;
        state.load_started();
        state.load_finished();
        assert_eq!(state.gone(now, false, Reason::Crashed), Step::Reload(Duration::ZERO), "a real stop still counts");
        assert!(state.may_ask(true));
        assert!(!state.can_reload(), "the stop dialog is open");
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/main-window.ts")).unwrap();
        assert!(source.contains("const RENDERER_EXIT_WAIT_MS = 5_000;"));
        assert!(source.contains(
            "canReload: () => !isQuitting() && !firstLoadPending && !rendererStoppedDialogOpen && !closeConfirmationOpen,"
        ));
        assert!(source.contains("if (isExpectedRendererExit(window.webContents)) return;"));
        assert_eq!(EXIT_WAIT, Duration::from_millis(5_000));
    }

    #[test]
    fn the_reasons_and_the_url_follow_electron() {
        assert_eq!(windows_reason(Some(3)), Reason::Crashed);
        assert_eq!(windows_reason(Some(5)), Reason::Oom);
        assert_eq!(windows_reason(Some(4)), Reason::LaunchFailed);
        assert!(!windows_reason(Some(6)).reloadable());
        assert!(windows_reason(None).reloadable());
        let url = url::Url::parse("tauri://localhost/threads/7?mode=real&x=1#top").unwrap();
        assert_eq!(restarted_url(url, "real").as_str(), "tauri://localhost/index.html?mode=real&restarted=1");
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/main-window.ts")).unwrap();
        assert!(source.contains("const RENDERER_RELOAD_MAX = 3;"));
        assert!(source.contains("const RENDERER_RELOAD_WINDOW_MS = 60_000;"));
        assert!(source.contains("const RESTARTED_RENDERER_QUERY = \"restarted\";"));
        assert!(source.contains("  \"crashed\",\n  \"oom\",\n  \"killed\",\n  \"abnormal-exit\",\n]);"));
        assert!(source.contains("buttons: [translate(\"window.rendererStoppedReload\"), translate(\"menu.quitConfirm\")],"));
    }
}
