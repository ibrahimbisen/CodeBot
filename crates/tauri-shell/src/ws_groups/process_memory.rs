//! `shell:process-memory`: the memory of the calling page's content process, as Electron's
//! `process.getProcessMemoryInfo()` gives it to the preload (`{ private }` in KB; the preload's `memoryMb` of the
//! hidden reload answer is `Math.round(private / 1024)`). The shim maps `process.getProcessMemoryInfo` to this channel.
//!
//! macOS: the WKWebView's content process (`_webProcessIdentifier`) and its physical footprint
//! (`proc_pid_rusage(RUSAGE_INFO_V2).ri_phys_footprint`, what Activity Monitor shows as Memory). Windows (WebView2
//! renderer of the frame, `PrivateUsage`) and Linux (WebKitGTK names no process) answer an error for now: the page
//! then gives no memory and the hidden reload keeps it.
use codebot_core::memory_usage::WebSource;
use codebot_core::memory_usage::parts::WebProcesses;
use serde_json::{Value, json};
use std::sync::Arc;
use tauri::{AppHandle, Manager};

pub const CHANNEL: &str = "shell:process-memory";

pub async fn answer(app: &AppHandle, label: &str) -> Result<Value, String> {
    let Some(webview) = app.get_webview(label) else { return Err("The calling page is gone.".to_owned()) };
    let private_kb = private_kb(&webview).await?;
    Ok(json!({ "private": private_kb }))
}

#[cfg(target_os = "macos")]
async fn on_web_view<T: Send + 'static>(
    webview: &tauri::Webview,
    read: impl FnOnce(tauri::webview::PlatformWebview) -> T + Send + 'static,
) -> Result<T, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    webview
        .with_webview(move |platform| {
            let _ = sender.send(read(platform));
        })
        .map_err(|e| e.to_string())?;
    match tokio::time::timeout(std::time::Duration::from_secs(10), receiver).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_)) => Err("The web view gave no answer.".to_owned()),
        Err(_) => Err("The web view took more than 10 s.".to_owned()),
    }
}

#[cfg(target_os = "macos")]
pub async fn web_processes(app: &AppHandle) -> Option<WebProcesses> {
    let mut found = WebProcesses::default();
    for webview in app.webviews().into_values() {
        let Ok(processes) = on_web_view(&webview, |platform| macos::processes(platform.inner())).await else {
            return None;
        };
        found.pages.extend(processes.page.and_then(|pid| u32::try_from(pid).ok()));
        found.graphics = found.graphics.or(processes.graphics.and_then(|pid| u32::try_from(pid).ok()));
        found.network = found.network.or(processes.network.and_then(|pid| u32::try_from(pid).ok()));
    }
    Some(found).filter(|found| !found.pages.is_empty() && found.graphics.is_some() && found.network.is_some())
}

#[cfg(not(target_os = "macos"))]
pub async fn web_processes(_app: &AppHandle) -> Option<WebProcesses> {
    None
}

pub fn track(app: &AppHandle) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>().map(|core| Arc::clone(&core)) else { return };
    let Some(context) = core.context() else { return };
    let app = app.clone();
    let web: WebSource = Arc::new(move || {
        let app = app.clone();
        Box::pin(async move { web_processes(&app).await })
    });
    codebot_core::memory_usage::start(context, &core.runtime_handle(), web);
}

/// The content process of a page (macOS `_webProcessIdentifier`); `None` off macOS for now and when the page has
/// none. Also for SHELL-FEAT's `reload_main_in_new_process` (integration-health.md, WS 2026-12-10 03:15).
#[cfg(target_os = "macos")]
pub async fn content_process_id(webview: &tauri::Webview) -> Result<Option<i32>, String> {
    on_web_view(webview, |platform| macos::content_process(platform.inner())).await
}

#[cfg(not(target_os = "macos"))]
pub async fn content_process_id(_webview: &tauri::Webview) -> Result<Option<i32>, String> {
    Ok(None)
}

#[cfg(target_os = "macos")]
async fn private_kb(webview: &tauri::Webview) -> Result<u64, String> {
    let pid = content_process_id(webview).await?.ok_or("The page has no content process.")?;
    macos::footprint(pid).map(|bytes| bytes / 1_024)
}

#[cfg(not(target_os = "macos"))]
async fn private_kb(webview: &tauri::Webview) -> Result<u64, String> {
    content_process_id(webview).await?;
    Err("The memory of the page is not available on this system yet.".to_owned())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, MessageReceiver, Sel};
    use objc2::{msg_send, sel};
    use std::ffi::c_void;

    pub(super) struct Processes {
        pub(super) page: Option<i32>,
        pub(super) graphics: Option<i32>,
        pub(super) network: Option<i32>,
    }

    fn process_of(object: &AnyObject, selector: Sel) -> Option<i32> {
        // SAFETY: `respondsToSelector:` is an NSObject method; the private selector is sent only when it answers yes.
        let responds: bool = unsafe { msg_send![object, respondsToSelector: selector] };
        if !responds {
            return None;
        }
        // SAFETY: the process identifier getters of WebKit take no argument and return a `pid_t`.
        let pid: i32 = unsafe { object.send_message(selector, ()) };
        (pid > 0).then_some(pid)
    }

    pub(super) fn processes(web_view: *mut c_void) -> Processes {
        // SAFETY: `with_webview` gives the live WKWebView of the page on the main thread.
        let Some(view) = (unsafe { web_view.cast::<AnyObject>().as_ref() }) else {
            return Processes { page: None, graphics: None, network: None };
        };
        // SAFETY: each WKWebView has a configuration, and each configuration has a data store.
        let store: Option<Retained<AnyObject>> = unsafe {
            let configuration: Option<Retained<AnyObject>> = msg_send![view, configuration];
            configuration.and_then(|configuration| msg_send![&*configuration, websiteDataStore])
        };
        Processes {
            page: process_of(view, sel!(_webProcessIdentifier)),
            graphics: process_of(view, sel!(_gpuProcessIdentifier)),
            network: store.and_then(|store| process_of(&store, sel!(_networkProcessIdentifier))),
        }
    }

    /// The content process of a WKWebView (`_webProcessIdentifier`), when it has one. Runs on the main thread
    /// (`with_webview`).
    pub(super) fn content_process(web_view: *mut c_void) -> Option<i32> {
        processes(web_view).page
    }

    /// The physical footprint of process `pid`, in bytes.
    pub(super) fn footprint(pid: i32) -> Result<u64, String> {
        // SAFETY: an all-zero `rusage_info_v2` is valid (plain integers).
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a `rusage_info_v2` that lives for the call, as `RUSAGE_INFO_V2` asks.
        let result =
            unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, (&raw mut info).cast::<libc::rusage_info_t>()) };
        if result == 0 { Ok(info.ri_phys_footprint) } else { Err(std::io::Error::last_os_error().to_string()) }
    }
}
