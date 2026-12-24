//! The hidden page of the team WebRTC transport (Electron: `TeamWebRtcBridge#start` opens a hidden `BrowserWindow`
//! with `team-webrtc.html` and its preload, and hands it a `MessageChannelMain` port). Off unless
//! `CODEBOT_RUST_TEAM_WEBRTC=1` (`codebot_team_webrtc::enabled`).
//!
//! The page (`web/team-webrtc.html`, `web/src/team-webrtc-page.ts`) runs the unchanged `team-webrtc.ts`, which owns
//! every `RTCPeerConnection`. This module is the bridge's [`PageHost`]: it opens the hidden window `team-webrtc` and
//! carries the port's messages as frames (`codebot_team_webrtc::page`):
//!
//! - shell -> page: the Tauri channel that the page opens with [`team_webrtc_port`];
//! - page -> shell: [`team_webrtc_post`] with the frame as the raw body. Frames carry a sequence number and are put
//!   back in order ([`Reorder`]); a page that sends a bad frame or leaves a gap too long is lost.
//!
//! A server on this computer is a process without windows: the shell lends each one a page of its own (the windows
//! `team-webrtc-1`, `team-webrtc-2`, ...; `codebot_team_webrtc::relay`).
//!
//! Trust boundary (as Electron's sandboxed window with only the preload's port): the window has no capability (no
//! Tauri plugin API), no navigation away from its page, no new windows; [`guard`] wraps the app's invoke handler, so
//! the page can call only the two commands, and only the page can call them.
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use codebot_team_webrtc::bridge::Bridge;
use codebot_team_webrtc::messages::IcePolicy;
use codebot_team_webrtc::page::{BoxFuture, Outbox, PageHost, PageInbox, PageMessage, PagePort, Reorder, decode_frame};
use tauri::ipc::{Channel, InvokeBody, InvokeResponseBody, Request, Response};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::oneshot;

/// The label of the hidden window of the app's own connections. Only this page and the lent pages may use the two
/// commands ([`is_page`]).
pub const LABEL: &str = "team-webrtc";
const PAGE: &str = "team-webrtc.html";
const TEXT_CLOSED: &str = "The Team WebRTC page is closed.";
/// How long the page may take to load and open its channel (the bridge then waits 10 s for `bridge-ready`).
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// The numbers of the generations and of the lent pages; no number comes twice.
static NEXT: AtomicU64 = AtomicU64::new(1);

/// `label` is the app's own page or a page for a server on this computer.
pub fn is_page(label: &str) -> bool {
    label.strip_prefix(LABEL).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

/// An open page: its inbox, its channel and the order of its frames. A new page (a new generation) replaces it.
#[derive(Default)]
struct Page {
    generation: u64,
    inbox: Option<PageInbox>,
    reorder: Reorder,
    outbox: Outbox,
    channel: Option<Channel<InvokeResponseBody>>,
    opened: Option<oneshot::Sender<()>>,
}

/// The managed state of the transport's pages (by window label), and the bridge (one per app, as Electron's
/// `TeamWebRtcBridge`).
pub struct TeamWebRtc {
    pages: Mutex<HashMap<String, Page>>,
    bridge: Mutex<Option<Bridge>>,
}

fn state(app: &AppHandle) -> tauri::State<'_, TeamWebRtc> {
    app.state::<TeamWebRtc>()
}

impl TeamWebRtc {
    fn pages(&self) -> MutexGuard<'_, HashMap<String, Page>> {
        self.pages.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Setup: makes the state (always, so the commands answer) and, with the flag on, the bridge.
pub fn install(app: &AppHandle) {
    app.manage(TeamWebRtc { pages: Mutex::default(), bridge: Mutex::new(None) });
    if codebot_team_webrtc::enabled() {
        let made = Bridge::new(page_host(app, LABEL.to_owned()), ice_transport_policy());
        // The host's WebRTC gateway (the core's `HostApp`) uses this bridge.
        codebot_team_webrtc::set_app_bridge(made.clone());
        // While the host serves, the app stays out of App Nap and the computer out of idle sleep.
        let handle = app.clone();
        codebot_team_webrtc::set_serving_listener(move |on| crate::features::power::set_serving(&handle, on));
        // The servers on this computer ask for their pages here.
        let handle = app.clone();
        let lend = move || page_host(&handle, format!("{LABEL}-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        codebot_team_webrtc::relay::set_app_pages(tauri::async_runtime::handle().inner().clone(), Arc::new(lend));
        *state(app).bridge.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(made);
    }
}

/// The bridge, with the flag on (the host gateway and the client transport share it).
pub fn bridge(app: &AppHandle) -> Option<Bridge> {
    app.try_state::<TeamWebRtc>()?.bridge.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

/// How long a quit waits for the bridge to stop. The stop waits for the hidden page to answer `Close`; at exit the
/// page is often already gone, and the answer never comes.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(1500);

/// Quit (Electron's teardown `teamWebRtcBridge.stop()`): stops the bridge, at most 1.5 s. The stop runs as a task of
/// the runtime and the quit waits on a thread channel, so the wait ends even when the stop never polls its timer.
pub fn shutdown(app: &AppHandle) {
    let Some(bridge) = bridge(app) else { return };
    let (done, finished) = std::sync::mpsc::channel::<()>();
    tauri::async_runtime::spawn(async move {
        let _ = bridge.stop().await;
        let _ = done.send(());
    });
    if finished.recv_timeout(SHUTDOWN_WAIT).is_err() {
        tracing::warn!("The Team WebRTC bridge did not stop in {} ms. The quit goes on.", SHUTDOWN_WAIT.as_millis());
    }
}

/// Relay only in development with `CODEBOT_DEV_ICE_TRANSPORT_POLICY=relay` (`application-services.ts`).
fn ice_transport_policy() -> IcePolicy {
    let relay = std::env::var("CODEBOT_DEV_ICE_TRANSPORT_POLICY").is_ok_and(|value| value == "relay");
    if tauri::is_dev() && relay { IcePolicy::Relay } else { IcePolicy::All }
}

#[cfg(target_os = "linux")]
fn page_host(_app: &AppHandle, _label: String) -> Arc<dyn PageHost> {
    Arc::new(codebot_team_webrtc_native::NativePageHost)
}

#[cfg(not(target_os = "linux"))]
fn page_host(app: &AppHandle, label: String) -> Arc<dyn PageHost> {
    Arc::new(TauriPageHost { app: app.clone(), label })
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
struct TauriPageHost {
    app: AppHandle,
    label: String,
}

impl PageHost for TauriPageHost {
    fn open(&self, inbox: PageInbox) -> BoxFuture<'_, Result<Arc<dyn PagePort>, String>> {
        Box::pin(async move {
            // A lost page that the bridge did not close yet holds the label.
            if let Some(old) = self.app.get_webview_window(&self.label) {
                let _ = old.destroy();
            }
            let (sender, opened) = oneshot::channel();
            let generation = NEXT.fetch_add(1, Ordering::Relaxed);
            let page = Page { generation, inbox: Some(inbox), opened: Some(sender), ..Page::default() };
            state(&self.app).pages().insert(self.label.clone(), page);
            let window = build_window(&self.app, &self.label)
                .inspect_err(|_| drop(take_page(&self.app, &self.label, generation)))?;
            let (app, label) = (self.app.clone(), self.label.clone());
            window.on_window_event(move |event| {
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    lose(&app, &label, generation, "window closed");
                }
            });
            match tokio::time::timeout(OPEN_TIMEOUT, opened).await {
                Ok(Ok(())) => Ok(Arc::new(TauriPort { app: self.app.clone(), generation, window }) as Arc<dyn PagePort>),
                _ => {
                    let _ = window.destroy();
                    Err("The Team WebRTC page did not load.".to_string())
                }
            }
        })
    }
}

/// `new BrowserWindow({ show: false, webPreferences: { sandbox, contextIsolation, webSecurity } })` and the deny of
/// new windows.
fn build_window(app: &AppHandle, label: &str) -> Result<WebviewWindow, String> {
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(PAGE.into()))
        .title("CodeBot Team WebRTC")
        .visible(false)
        .focused(false)
        // On macOS the window is in the window list ([`keep_running`]): it must not get the keys or a close command.
        .focusable(false)
        .decorations(false)
        .skip_taskbar(true)
        .inner_size(400.0, 300.0)
        // A hidden page must keep its connections, timers and sockets running (Electron's hidden windows are not
        // throttled for these). macOS 14+; older systems may suspend a hidden page after some minutes. This stops the
        // suspend only, not the background priority: see [`keep_running`].
        .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .on_navigation(crate::features::navigation::allowed);
    let builder = crate::web_data::apply(app, builder);
    let window = builder.build().map_err(|error| error.to_string())?;
    crate::features::navigation::guard(&window);
    keep_running(&window);
    Ok(window)
}

/// The page carries every connection of this computer, so it must answer in time also when the computer is busy. On
/// macOS a page in a window that was never shown runs at background priority: other work stops it for seconds, the
/// other computers see a lost path, and the bridge's liveness check gets no answer.
fn keep_running(window: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    if let Err(error) = window
        .with_webview(|webview| crate::overlays::macos::keep_running_unseen(webview.ns_window(), webview.inner()))
    {
        tracing::warn!(%error, "The Team WebRTC page stays at background priority.");
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

/// The web content process of the page in the window `label` ended.
pub fn page_gone(app: &AppHandle, label: &str) {
    let Some(shared) = app.try_state::<TeamWebRtc>() else { return };
    let generation = shared.pages().get(label).map(|page| page.generation);
    if let Some(generation) = generation {
        lose(app, label, generation, "web content process ended");
    }
}

/// The page of `generation` is gone: its inbox hears it once.
fn lose(app: &AppHandle, label: &str, generation: u64, reason: &str) {
    if let Some(inbox) = take_page(app, label, generation).and_then(|page| page.inbox) {
        inbox.lost(reason);
    }
}

fn take_page(app: &AppHandle, label: &str, generation: u64) -> Option<Page> {
    let shared = app.try_state::<TeamWebRtc>()?;
    let mut pages = shared.pages();
    if pages.get(label)?.generation != generation {
        return None;
    }
    pages.remove(label)
}

struct TauriPort {
    app: AppHandle,
    generation: u64,
    window: WebviewWindow,
}

impl PagePort for TauriPort {
    fn post(&self, message: PageMessage) -> Result<(), String> {
        let (channel, now) = {
            let shared = state(&self.app);
            let mut pages = shared.pages();
            let page = pages.get_mut(self.window.label()).filter(|page| page.generation == self.generation);
            let page = page.ok_or(TEXT_CLOSED)?;
            (page.channel.clone().ok_or(TEXT_CLOSED)?, page.outbox.push(&message))
        };
        match now {
            Some(bytes) => channel.send(InvokeResponseBody::Raw(bytes)).map_err(|error| error.to_string()),
            None => Ok(()),
        }
    }

    fn close(&self) {
        drop(take_page(&self.app, self.window.label(), self.generation));
        let _ = self.window.destroy();
    }

    /// Ends the page by closing its window (the window's web content goes with it; no other window shares it).
    fn force_stop(&self) -> bool {
        let _ = self.window.destroy();
        true
    }
}

/// The app's commands for the page: the only ones it may call.
const PAGE_COMMANDS: [&str; 3] = ["team_webrtc_port", "team_webrtc_post", "team_webrtc_read"];

/// Wraps the app's invoke handler: a `team-webrtc` page may call only [`PAGE_COMMANDS`], and no other web view may
/// call them (Electron: the hidden window has no preload API but its port).
pub fn guard<R: tauri::Runtime>(
    handler: impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static,
) -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
    move |invoke| {
        let page = is_page(invoke.message.webview_ref().label());
        if page != PAGE_COMMANDS.contains(&invoke.message.command()) {
            invoke.resolver.reject("This command is not for this page.");
            return true;
        }
        handler(invoke)
    }
}

fn check_label(webview: &tauri::Webview) -> Result<(), String> {
    if is_page(webview.label()) { Ok(()) } else { Err("This command is only for the Team WebRTC page.".to_string()) }
}

/// The page opens its channel (once per page load): the shell's messages come on it.
#[tauri::command]
pub fn team_webrtc_port(app: AppHandle, webview: tauri::Webview, channel: Channel<InvokeResponseBody>) -> Result<(), String> {
    check_label(&webview)?;
    let shared = app.try_state::<TeamWebRtc>().ok_or("The Team WebRTC transport is off.")?;
    let mut pages = shared.pages();
    let page = pages.get_mut(webview.label()).filter(|page| page.channel.is_none());
    let page = page.ok_or("The Team WebRTC page has its channel.")?;
    page.channel = Some(channel);
    if let Some(opened) = page.opened.take() {
        let _ = opened.send(());
    }
    Ok(())
}

#[tauri::command(async)]
pub fn team_webrtc_read(app: AppHandle, webview: tauri::Webview, from: u64) -> Result<Response, String> {
    check_label(&webview)?;
    let shared = app.try_state::<TeamWebRtc>().ok_or("The Team WebRTC transport is off.")?;
    let mut pages = shared.pages();
    let page = pages.get_mut(webview.label()).filter(|page| page.channel.is_some()).ok_or(TEXT_CLOSED)?;
    Ok(Response::new(page.outbox.read(from)))
}

fn frame_bytes(body: &InvokeBody) -> Option<Cow<'_, [u8]>> {
    match body {
        InvokeBody::Raw(bytes) => Some(Cow::Borrowed(bytes)),
        InvokeBody::Json(value) => {
            let numbers = value.as_array()?;
            let bytes = numbers.iter().map(|number| number.as_u64().and_then(|number| u8::try_from(number).ok()));
            bytes.collect::<Option<Vec<u8>>>().map(Cow::Owned)
        }
    }
}

/// One frame from the page (raw body).
#[tauri::command]
pub fn team_webrtc_post(app: AppHandle, webview: tauri::Webview, request: Request<'_>) -> Result<(), String> {
    check_label(&webview)?;
    let shared = app.try_state::<TeamWebRtc>().ok_or("The Team WebRTC transport is off.")?;
    let bytes = frame_bytes(request.body()).ok_or("The frame must be bytes.")?;
    let (generation, inbox, ready) = {
        let mut pages = shared.pages();
        let page = pages.get_mut(webview.label()).ok_or(TEXT_CLOSED)?;
        let ready = match decode_frame(&bytes) {
            Some(frame) => match frame.sequence {
                Some(sequence) => page.reorder.push(sequence, frame.message).ok(),
                None => None,
            },
            None => None,
        };
        (page.generation, page.inbox.clone(), ready)
    };
    let Some(ready) = ready else {
        lose(&app, webview.label(), generation, "bad frame");
        return Err("The frame is not valid.".to_string());
    };
    if let Some(inbox) = inbox {
        for message in ready {
            inbox.message(message);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_calls_exactly_the_guarded_commands() {
        let page = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/web/src/team-webrtc-page.ts")).unwrap();
        for command in PAGE_COMMANDS {
            assert!(page.contains(&format!("invoke(\"{command}\"")), "{command}");
        }
        let main = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs")).unwrap();
        for command in PAGE_COMMANDS {
            assert!(main.contains(&format!("team_webrtc::{command},")), "{command} is in the invoke handler");
        }
        assert!(main.contains("team_webrtc::guard("));
    }

    #[test]
    fn a_frame_also_comes_as_a_list_of_numbers() {
        assert_eq!(frame_bytes(&InvokeBody::Raw(vec![0, 255])).as_deref(), Some(&[0, 255][..]));
        assert_eq!(frame_bytes(&InvokeBody::Json(serde_json::json!([0, 255]))).as_deref(), Some(&[0, 255][..]));
        for other in [serde_json::json!([256]), serde_json::json!([-1]), serde_json::json!({ "0": 1 })] {
            assert_eq!(frame_bytes(&InvokeBody::Json(other)), None);
        }
    }

    #[test]
    fn the_hidden_page_and_the_flag_follow_electron() {
        assert_eq!(LABEL, "team-webrtc");
        assert!(is_page(LABEL) && is_page("team-webrtc-2"));
        assert!(!is_page("main") && !is_page("chat-team-webrtc") && !is_page("team-webrtcs"));
        assert!(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/web/team-webrtc.html")).exists());
        // Off unless CODEBOT_RUST_TEAM_WEBRTC=1 (this test does not set it).
        if std::env::var("CODEBOT_RUST_TEAM_WEBRTC").is_err() {
            assert!(!codebot_team_webrtc::enabled());
        }
    }
}
