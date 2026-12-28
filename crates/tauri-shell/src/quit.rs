//! The quit of the app: the steps of a quit request from Tauri (`RunEvent::ExitRequested`) and, on macOS, from the
//! system.
//!
//! [`requested`] runs the quit of `features::lifecycle` first (window place saved, windows hidden; on macOS the app
//! keeps running when only its last window closed). Then, while velmd runs, its ordered stop (`velm::ExitGate`): the
//! Velm page pushes its edits, then velmd stops. Then, in the test mode with `CODEBOT_SHELL_TEST_DROP_WEB_DATA=1`, the
//! web data drop (`web_data`): every window closes and the store of the run is removed. The caller holds the exit
//! during these steps; `resume` asks for the exit again after them, and that ends the app. A request that comes while
//! the steps run (the windows that the drop closes ask for an exit too, so can a signal) waits: the end of the steps
//! ends the app for it as well.
//!
//! macOS: the Dock's Quit, log out, restart, shut down and the Apple Event `quit` (AppleScript, `NSRunningApplication
//! terminate`) send `terminate:` to the application. The app delegate of tao 0.38 has no `applicationShouldTerminate:`,
//! so AppKit ends the app at once: Tauri gets `RunEvent::Exit` but no `RunEvent::ExitRequested`, and the steps above do
//! not run. Electron runs `before-quit` for these quits. [`install_system_quit`] adds `applicationShouldTerminate:` to
//! the class of tao's delegate, and the method runs [`requested`]. While velmd stops, the answer is `NSTerminateLater`
//! and `replyToApplicationShouldTerminate:YES` follows; else the answer is `NSTerminateNow`. A quit that goes on never
//! answers `NSTerminateCancel`: that would cancel the user's log out or shut down.
//!
//! Signals ([`quit_on_signals`]): SIGTERM, SIGINT and SIGHUP (Windows: the console events of
//! `codebot_bridge::runtime::StopSignals`) quit the app as in Electron's main process (`quitFor("signal")`): the quit
//! steps run, then the app exits with code 0. A second signal during the quit ends the process at once, as Node's
//! default handler does after `process.once`.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Manager};

use crate::core::Core;
use crate::{features, live_pages, shell, velm, web_data};

/// What happens to a quit request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The app keeps running (macOS: the last window closed).
    Stay,
    /// The app quits now.
    Now,
    /// The app quits after the steps (velmd's stop, the web data drop): `resume` runs then.
    Later,
}

/// True while the steps after a quit request run.
static STEPS_RUN: AtomicBool = AtomicBool::new(false);

static PAGES_STOPPED: AtomicBool = AtomicBool::new(false);

const PAGES_STOP_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The steps of a quit request. `code` is the exit code of Tauri's request (`None`: the last window closed).
pub fn requested(handle: &AppHandle, code: Option<i32>, resume: impl FnOnce(AppHandle) + Send + 'static) -> Answer {
    if STEPS_RUN.load(Ordering::SeqCst) {
        return Answer::Later;
    }
    if features::lifecycle::on_exit_requested(handle, code) {
        return Answer::Stay;
    }
    let velm = match (handle.try_state::<Arc<Core>>(), handle.try_state::<velm::ExitGate>()) {
        (Some(core), Some(gate)) if gate.hold(core.velm_active(), code) => Some(Arc::clone(core.inner())),
        _ => None,
    };
    // Never for a restart: Tauri does not hold it, and the next run keeps the data.
    let drop_web_data = shell::TEST_BUILD && code != Some(tauri::RESTART_EXIT_CODE) && web_data::begin_drop(handle);
    let pages = handle
        .try_state::<Arc<Core>>()
        .filter(|_| code != Some(tauri::RESTART_EXIT_CODE) && live_pages::has_open_pages())
        .filter(|_| !PAGES_STOPPED.swap(true, Ordering::SeqCst))
        .map(|core| Arc::clone(core.inner()));
    if velm.is_none() && !drop_web_data && pages.is_none() {
        return Answer::Now;
    }
    STEPS_RUN.store(true, Ordering::SeqCst);
    let handle = handle.clone();
    // The Velm page answers the flush while its window is there (the quit hides the window; it stays open).
    let flush = handle.get_webview_window(shell::MAIN_LABEL).is_some();
    tauri::async_runtime::spawn(async move {
        if let Some(core) = pages {
            let stop = core.request(codebot_core::channels::live_pages::STOP, serde_json::Value::Null);
            if !matches!(tokio::time::timeout(PAGES_STOP_LIMIT, stop).await, Ok(Ok(_))) {
                tracing::warn!("the open live pages were not saved before the quit");
            }
        }
        if let Some(core) = velm {
            core.stop_velm(flush).await;
        }
        #[cfg(any(debug_assertions, feature = "test-mode"))]
        if drop_web_data {
            web_data::drop_store(&handle).await;
        }
        STEPS_RUN.store(false, Ordering::SeqCst);
        resume(handle);
    });
    Answer::Later
}

/// Catches the stop signals from now on (see the module notes). Call it once, after `tauri::Builder::build` (in the
/// async runtime of Tauri) and before `App::run`.
pub fn quit_on_signals(handle: &AppHandle) {
    let signals = tauri::async_runtime::block_on(async { codebot_bridge::runtime::StopSignals::listen() });
    let mut signals = match signals {
        Ok(signals) => signals,
        Err(error) => {
            tracing::warn!(%error, "the stop signals are not caught: they end the app at once");
            return;
        }
    };
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        let signal = signals.recv().await;
        tracing::info!(reason = "signal", signal, "quit");
        features::lifecycle::record_exit("signal");
        handle.exit(0);
        let again = signals.recv().await;
        tracing::warn!(signal = again, "a second stop signal during the quit: the app ends now");
        std::process::exit(1);
    });
}

/// macOS: adds `applicationShouldTerminate:` to the class of tao's app delegate (see the module notes). Call it once,
/// on the main thread, after `tauri::Builder::build` (tao sets its delegate there) and before `App::run`.
#[cfg(target_os = "macos")]
pub fn install_system_quit(handle: &AppHandle) {
    match macos::install(handle) {
        Ok(class) => tracing::debug!(class, "the system quit runs the quit steps"),
        Err(error) => tracing::warn!(%error, "the system quit does not run the quit steps"),
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::ffi::CStr;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::OnceLock;

    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{MainThreadMarker, ffi, sel};
    use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};
    use objc2_foundation::NSString;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use tauri::AppHandle;

    use super::Answer;
    use crate::features;
    use crate::features::background::SystemQuit;

    /// The types of the method: the reply (`NSUInteger`), `self`, `_cmd`, the sender.
    pub(super) const TYPES: &CStr = c"Q@:@";

    /// The app for the method; set once by [`install`].
    static APP: OnceLock<AppHandle> = OnceLock::new();

    /// Adds the method, then sets the delegate again: AppKit can keep what a delegate answers from `setDelegate:`.
    /// Answers the name of the class.
    pub fn install(handle: &AppHandle) -> Result<String, String> {
        let main_thread = MainThreadMarker::new().ok_or("not on the main thread")?;
        let app = NSApplication::sharedApplication(main_thread);
        let delegate = app.delegate().ok_or("the application has no delegate")?;
        let object: &AnyObject = (*delegate).as_ref();
        let class = object.class();
        APP.set(handle.clone()).map_err(|_| "installed twice")?;
        add_should_terminate(class)?;
        app.setDelegate(None);
        app.setDelegate(Some(&delegate));
        Ok(class.name().to_string_lossy().into_owned())
    }

    /// Adds `applicationShouldTerminate:` to `class`. Refused when the class answers it already: a later tao can have
    /// its own method, and then this module must be checked again.
    pub(super) fn add_should_terminate(class: &AnyClass) -> Result<(), String> {
        let selector = sel!(applicationShouldTerminate:);
        if class.responds_to(selector) {
            return Err(format!("{} answers applicationShouldTerminate: already", class.name().to_string_lossy()));
        }
        let method: unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> NSApplicationTerminateReply =
            should_terminate;
        // SAFETY: `method` has the C ABI of a method with TYPES (an `NSUInteger` result, the receiver, the selector,
        // one object), as every `Imp` is called; the runtime copies TYPES; the class is a real class.
        let added = unsafe {
            ffi::class_addMethod(
                (class as *const AnyClass).cast_mut(),
                selector,
                std::mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> NSApplicationTerminateReply,
                    Imp,
                >(method),
                TYPES.as_ptr(),
            )
        };
        if added.as_bool() {
            Ok(())
        } else {
            Err(format!("the runtime did not add applicationShouldTerminate: to {}", class.name().to_string_lossy()))
        }
    }

    /// `-applicationShouldTerminate:`. AppKit calls it on the main thread for every `terminate:`. A panic does not
    /// cross into AppKit: the quit then goes on at once.
    unsafe extern "C-unwind" fn should_terminate(
        _this: *mut AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) -> NSApplicationTerminateReply {
        let Some(handle) = APP.get() else {
            return NSApplicationTerminateReply::TerminateNow;
        };
        let answer = catch_unwind(AssertUnwindSafe(|| {
            if features::background::refuse_quit(handle, quit_source()) {
                return Answer::Stay;
            }
            tracing::info!(reason = "system", "quit");
            super::requested(handle, Some(0), |_| reply_on_main_queue())
        }));
        reply(answer.unwrap_or(Answer::Now))
    }

    fn quit_source() -> SystemQuit {
        const QUIT_REASON: u32 = u32::from_be_bytes(*b"why?");
        let Some(class) = AnyClass::get(c"NSAppleEventManager") else { return SystemQuit::Program };
        let manager: Option<Retained<AnyObject>> = unsafe { msg_send![class, sharedAppleEventManager] };
        let Some(manager) = manager else { return SystemQuit::Program };
        let event: Option<Retained<AnyObject>> = unsafe { msg_send![&*manager, currentAppleEvent] };
        let Some(event) = event else { return SystemQuit::Program };
        let attribute: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*event, attributeDescriptorForKeyword: QUIT_REASON] };
        let parameter: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*event, paramDescriptorForKeyword: QUIT_REASON] };
        let sender = sender_of(&event);
        features::background::system_quit(attribute.is_some() || parameter.is_some(), sender.as_deref())
    }

    fn sender_of(event: &AnyObject) -> Option<String> {
        const SENDER_PID: u32 = u32::from_be_bytes(*b"spid");
        let attribute: Option<Retained<AnyObject>> = unsafe { msg_send![event, attributeDescriptorForKeyword: SENDER_PID] };
        let pid: i32 = unsafe { msg_send![&*attribute?, int32Value] };
        tracing::info!(sender = pid, "a quit request from the system");
        let class = AnyClass::get(c"NSRunningApplication")?;
        let app: Option<Retained<AnyObject>> = unsafe { msg_send![class, runningApplicationWithProcessIdentifier: pid] };
        let identifier: Option<Retained<NSString>> = unsafe { msg_send![&*app?, bundleIdentifier] };
        identifier.map(|identifier| identifier.to_string())
    }

    /// The reply for an answer of [`super::requested`].
    pub(super) fn reply(answer: Answer) -> NSApplicationTerminateReply {
        match answer {
            Answer::Stay => NSApplicationTerminateReply::TerminateCancel,
            Answer::Now => NSApplicationTerminateReply::TerminateNow,
            Answer::Later => NSApplicationTerminateReply::TerminateLater,
        }
    }

    /// `replyToApplicationShouldTerminate:YES` from the main queue. Not from a task of tao's event loop
    /// (`AppHandle::run_on_main_thread`): AppKit ends the app inside the reply, and its `applicationWillTerminate:`
    /// takes the event handler of tao, which such a task holds. The main queue runs in the modal mode in which AppKit
    /// waits for the reply.
    fn reply_on_main_queue() {
        dispatch2::DispatchQueue::main().exec_async(|| {
            let Some(main_thread) = MainThreadMarker::new() else { return };
            tracing::info!("the quit steps are done; the system quit goes on");
            NSApplication::sharedApplication(main_thread).replyToApplicationShouldTerminate(true);
        });
    }

    #[cfg(test)]
    mod tests {
        use objc2::Encode;
        use objc2::ClassType;
        use objc2::runtime::ClassBuilder;
        use objc2_foundation::NSObject;

        use super::*;

        #[test]
        fn the_types_are_those_of_the_appkit_method() {
            assert!(
                NSApplicationTerminateReply::ENCODING.equivalent_to_str("Q"),
                "{}",
                NSApplicationTerminateReply::ENCODING
            );
            assert_eq!(TYPES, c"Q@:@");
        }

        #[test]
        fn the_method_is_added_once_and_answers_now_without_an_app() {
            let class =
                ClassBuilder::new(c"CodebotQuitTestDelegate", NSObject::class()).expect("a new class").register();
            assert!(!class.responds_to(sel!(applicationShouldTerminate:)));
            add_should_terminate(class).expect("added");
            assert!(class.responds_to(sel!(applicationShouldTerminate:)));
            let method = class.instance_method(sel!(applicationShouldTerminate:)).expect("the method");
            assert_eq!(&*method.return_type(), c"Q");
            assert_eq!(method.arguments_count(), 3);
            assert_eq!(method.argument_type(2).as_deref(), Some(c"@"));
            // A class that answers it already (a later tao): refused, nothing replaced.
            let refused = add_should_terminate(class).unwrap_err();
            assert!(refused.contains("already"), "{refused}");
            // No app (`install` did not run): the quit goes on at once, as before.
            let delegate: Retained<AnyObject> = unsafe { msg_send![class, new] };
            let reply: NSApplicationTerminateReply =
                unsafe { msg_send![&*delegate, applicationShouldTerminate: std::ptr::null_mut::<AnyObject>()] };
            assert_eq!(reply, NSApplicationTerminateReply::TerminateNow);
        }

        #[test]
        fn a_quit_that_goes_on_never_cancels() {
            assert_eq!(reply(Answer::Now), NSApplicationTerminateReply::TerminateNow);
            assert_eq!(reply(Answer::Later), NSApplicationTerminateReply::TerminateLater);
            // Only a quit that does not happen (the app keeps running) cancels.
            assert_eq!(reply(Answer::Stay), NSApplicationTerminateReply::TerminateCancel);
        }
    }
}
