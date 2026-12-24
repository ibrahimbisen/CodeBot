//! The navigation guard of the main and chat windows: port of
//! `window.webContents.on("will-navigate", (event, targetUrl) => { if (!isTrustedRendererUrl(targetUrl))
//! event.preventDefault(); })` (`src/main/main-window.ts`).
//!
//! As in Electron, the guard is for the main frame only: the main frame stays on the app's own pages
//! (`permissions::trusted_app_url`), and a navigation elsewhere is stopped (Electron stops it; it does not open it in
//! the browser). Frames are not guarded, also as in Electron (`will-navigate` is not sent for frames): the Velm stage
//! (`http://127.0.0.1:<port>`), the remote desktop viewer (`http://127.0.0.1:<port>` of the viewer proxy, or the team
//! server's viewer URL), file previews, visuals (`srcdoc`, `blob:`, the `codebot-*` schemes) load as before. Downloads
//! are not navigations.
//!
//! How each system tells the main frame:
//! - Windows: WebView2 `NavigationStarting` is for the main frame only (frames have `FrameNavigationStarting`), so
//!   Tauri's `on_navigation` is the guard ([`allowed`]).
//! - macOS: wry calls Tauri's `on_navigation` for every frame, without the frame. So the guard wraps the
//!   `webView:decidePolicyForNavigationAction:decisionHandler:` method of wry's navigation delegate class: for a
//!   guarded web view, a main-frame navigation (`targetFrame.isMainFrame`, not a download) to another site gets
//!   `WKNavigationActionPolicyCancel`; everything else goes to wry's method.
//! - Linux: WebKitGTK gives no frame with a navigation policy. The main frame's `load-changed` (started, redirected)
//!   gives its new URI before anything is shown; a URI of another site stops the load (`stop_loading`), so the app
//!   page stays. Difference: the request can already have gone out.
use tauri::WebviewWindow;

use super::permissions::trusted_app_url;

/// `isTrustedRendererUrl` for the main frame.
pub fn allowed(url: &tauri::Url) -> bool {
    let allowed = trusted_app_url(url);
    if !allowed {
        tracing::warn!(scheme = url.scheme(), host = url.host_str().unwrap_or(""), "a navigation of an app window to another site was stopped");
    }
    allowed
}

pub fn in_sub_frame() -> bool {
    #[cfg(target_os = "macos")]
    return platform::SUB_FRAME.get();
    #[cfg(not(target_os = "macos"))]
    false
}

/// Guards the main frame of `window` (macOS and Linux; Windows has the builder's `on_navigation`).
pub fn guard(window: &WebviewWindow) {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    platform::guard(window);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = window;
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod platform {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{ffi, msg_send, sel};
    use objc2_foundation::NSString;
    use tauri::WebviewWindow;

    type Decide = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut block2::Block<dyn Fn(isize)>);

    /// wry's method, called for every navigation that the guard lets through.
    static ORIGINAL: OnceLock<Imp> = OnceLock::new();
    /// The guarded web views (`WKWebView` addresses) by window label.
    static GUARDED: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

    thread_local! {
        pub(super) static SUB_FRAME: Cell<bool> = const { Cell::new(false) };
    }

    pub fn guard(window: &WebviewWindow) {
        let label = window.label().to_owned();
        let added = label.clone();
        let result = window.with_webview(move |platform| {
            let webview = platform.inner().cast::<AnyObject>();
            // SAFETY: `inner` is the window's live WKWebView, on the main thread (`with_webview`).
            let delegate: *mut AnyObject = unsafe { msg_send![webview, navigationDelegate] };
            if delegate.is_null() {
                return;
            }
            // SAFETY: a non-null delegate is a live object.
            let class = unsafe { (*delegate).class() };
            if let Err(why) = install(class) {
                tracing::warn!(%why, "the navigation guard is not on");
                return;
            }
            GUARDED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(added, webview as usize);
        });
        if result.is_ok() {
            window.on_window_event(move |event| {
                if matches!(event, tauri::WindowEvent::Destroyed)
                    && let Some(guarded) = GUARDED.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                {
                    guarded.remove(&label);
                }
            });
        }
    }

    /// Wraps the method of wry's delegate class (once).
    fn install(class: &AnyClass) -> Result<(), String> {
        if ORIGINAL.get().is_some() {
            return Ok(());
        }
        let selector = sel!(webView:decidePolicyForNavigationAction:decisionHandler:);
        if class.instance_method(selector).is_none() {
            return Err(format!("{} has no navigation policy method", class.name().to_string_lossy()));
        }
        // SAFETY: `decide` has the C ABI of the method (`v@:@@@?`: self, _cmd, the web view, the action, the decision
        // block); the method exists, so the runtime keeps its type encoding and gives back the old implementation.
        let previous = unsafe {
            ffi::class_replaceMethod(
                (class as *const AnyClass).cast_mut(),
                selector,
                std::mem::transmute::<Decide, Imp>(decide),
                c"v@:@@@?".as_ptr(),
            )
        };
        let previous = previous.ok_or("the runtime gave no implementation back")?;
        let _ = ORIGINAL.set(previous);
        Ok(())
    }

    fn guarded(webview: *mut AnyObject) -> bool {
        GUARDED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|guarded| guarded.values().any(|address| *address == webview as usize))
    }

    /// The URL of a main-frame navigation that is not a download.
    ///
    /// SAFETY: `action` is a live `WKNavigationAction`.
    unsafe fn main_frame_url(action: *mut AnyObject) -> Option<tauri::Url> {
        unsafe {
            let downloads: bool = msg_send![action, respondsToSelector: sel!(shouldPerformDownload)];
            if downloads {
                let download: bool = msg_send![action, shouldPerformDownload];
                if download {
                    return None;
                }
            }
            let frame: *mut AnyObject = msg_send![action, targetFrame];
            if frame.is_null() {
                return None;
            }
            let main: bool = msg_send![frame, isMainFrame];
            if !main {
                return None;
            }
            let request: *mut AnyObject = msg_send![action, request];
            let url: *mut AnyObject = if request.is_null() { std::ptr::null_mut() } else { msg_send![request, URL] };
            if url.is_null() {
                return None;
            }
            let text: *mut NSString = msg_send![url, absoluteString];
            text.as_ref().and_then(|text| tauri::Url::parse(&text.to_string()).ok())
        }
    }

    unsafe fn for_sub_frame(action: *mut AnyObject) -> bool {
        unsafe {
            let frame: *mut AnyObject = msg_send![action, targetFrame];
            if frame.is_null() {
                return false;
            }
            let main: bool = msg_send![frame, isMainFrame];
            !main
        }
    }

    unsafe extern "C-unwind" fn decide(
        this: *mut AnyObject,
        cmd: Sel,
        webview: *mut AnyObject,
        action: *mut AnyObject,
        handler: *mut block2::Block<dyn Fn(isize)>,
    ) {
        let stop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: WebKit calls the method with a live action.
            guarded(webview) && unsafe { main_frame_url(action) }.is_some_and(|url| !super::allowed(&url))
        }))
        .unwrap_or(false);
        if stop {
            // SAFETY: the decision block of WebKit takes a `WKNavigationActionPolicy` (an `NSInteger`); 0 is Cancel.
            unsafe { (*handler).call((0,)) };
            return;
        }
        if let Some(original) = ORIGINAL.get() {
            SUB_FRAME.set(unsafe { for_sub_frame(action) });
            // SAFETY: the old implementation of the same method, with the same arguments.
            unsafe { std::mem::transmute::<Imp, Decide>(*original)(this, cmd, webview, action, handler) };
            SUB_FRAME.set(false);
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use tauri::WebviewWindow;

    pub fn guard(window: &WebviewWindow) {
        let _ = window.with_webview(|platform| {
            use webkit2gtk::{LoadEvent, WebViewExt};
            platform.inner().connect_load_changed(|webview, event| {
                if !matches!(event, LoadEvent::Started | LoadEvent::Redirected) {
                    return;
                }
                let Some(url) = webview.uri().and_then(|uri| tauri::Url::parse(&uri).ok()) else { return };
                if !super::allowed(&url) {
                    webview.stop_loading();
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_main_frame_stays_on_the_app() {
        for url in ["tauri://localhost/index.html?mode=real", "http://tauri.localhost/index.html", "https://tauri.localhost/"] {
            assert!(allowed(&url.parse().unwrap()), "{url}");
        }
        for url in [
            "https://example.com/",
            "http://tauri.localhost.evil.test/",
            "codebot-visual://visual/1",
            "blob:tauri://localhost/1",
            "about:blank",
            "file:///etc/passwd",
        ] {
            assert!(!allowed(&url.parse().unwrap()), "{url}");
        }
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/main-window.ts")).unwrap();
        assert!(source.contains("if (!isTrustedRendererUrl(targetUrl)) event.preventDefault();"));
    }
}
