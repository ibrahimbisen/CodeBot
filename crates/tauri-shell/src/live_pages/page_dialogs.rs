use tauri_plugin_dialog::MessageDialogKind;

use crate::dialogs::MessageRequest;
use crate::features::text;

pub const ALERT: &str = "codebot-live-page:alert";
pub const CONFIRM: &str = "codebot-live-page:confirm";

pub fn request(kind: &str, message: &str, page: &str) -> Option<MessageRequest> {
    let buttons = match kind {
        ALERT => vec![text::OK.to_owned()],
        CONFIRM => vec![text::OK.to_owned(), text::CANCEL.to_owned()],
        _ => return None,
    };
    Some(MessageRequest {
        kind: MessageDialogKind::Info,
        title: Some(page.trim()).filter(|page| !page.is_empty()).map(str::to_owned),
        text: message.to_owned(),
        cancel_index: buttons.len() - 1,
        buttons,
    })
}

#[cfg(target_os = "macos")]
pub use platform::{allow, forget};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod platform {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

    use block2::{Block, RcBlock};
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{ffi, msg_send, sel};
    use objc2_foundation::NSString;
    use tauri::{AppHandle, Manager, Webview};

    use crate::dialogs::MessageRequest;

    type Answer = Block<dyn Fn(*mut NSString)>;
    type Ask = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut AnyObject,
        *mut NSString,
        *mut NSString,
        *mut AnyObject,
        *mut Answer,
    );

    struct Page {
        view: usize,
        window: String,
        app: AppHandle,
    }

    static PAGES: LazyLock<Mutex<HashMap<String, Page>>> = LazyLock::new(Mutex::default);

    fn pages() -> MutexGuard<'static, HashMap<String, Page>> {
        PAGES.lock().unwrap_or_else(PoisonError::into_inner)
    }

    struct Waiting(RcBlock<dyn Fn(*mut NSString)>);

    unsafe impl Send for Waiting {}

    impl Waiting {
        fn give(self, yes: bool) {
            let text = yes.then(|| NSString::from_str("ok"));
            self.0.call((text.as_deref().map_or(std::ptr::null_mut(), |text| std::ptr::from_ref(text).cast_mut()),));
        }
    }

    pub fn allow(webview: &Webview) {
        let app = webview.app_handle().clone();
        let (label, window) = (webview.label().to_owned(), webview.window().label().to_owned());
        let _ = webview.with_webview(move |platform| {
            let view = platform.inner().cast::<AnyObject>();
            unsafe {
                let delegate: *mut AnyObject = msg_send![view, UIDelegate];
                let Some(class) = delegate.as_ref().map(AnyObject::class) else { return };
                if !add_method(class) {
                    tracing::warn!("the dialogs of live pages are not on");
                    return;
                }
                let _: () = msg_send![view, setUIDelegate: std::ptr::null_mut::<AnyObject>()];
                let _: () = msg_send![view, setUIDelegate: delegate];
            }
            pages().insert(label, Page { view: view as usize, window, app });
        });
    }

    pub fn forget(label: &str) {
        pages().remove(label);
    }

    fn add_method(class: &AnyClass) -> bool {
        let selector =
            sel!(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:);
        if class.instance_method(selector).is_some() {
            return true;
        }
        unsafe {
            ffi::class_addMethod(
                std::ptr::from_ref(class).cast_mut(),
                selector,
                std::mem::transmute::<Ask, Imp>(ask),
                c"v@:@@@@@?".as_ptr(),
            )
            .as_bool()
        }
    }

    unsafe fn question(
        view: *mut AnyObject,
        kind: *mut NSString,
        message: *mut NSString,
        frame: *mut AnyObject,
    ) -> Option<(AppHandle, String, MessageRequest)> {
        let (app, window) = pages()
            .values()
            .find(|page| page.view == view as usize)
            .map(|page| (page.app.clone(), page.window.clone()))?;
        unsafe {
            let main: bool = msg_send![frame.as_ref()?, isMainFrame];
            if !main {
                return None;
            }
            let title: *mut NSString = msg_send![view, title];
            let title = title.as_ref().map(ToString::to_string).unwrap_or_default();
            let message = message.as_ref().map(ToString::to_string).unwrap_or_default();
            super::request(&kind.as_ref()?.to_string(), &message, &title).map(|request| (app, window, request))
        }
    }

    unsafe extern "C-unwind" fn ask(
        _this: *mut AnyObject,
        _cmd: Sel,
        view: *mut AnyObject,
        kind: *mut NSString,
        message: *mut NSString,
        frame: *mut AnyObject,
        answer: *mut Answer,
    ) {
        let Some(waiting) = (unsafe { RcBlock::copy(answer) }).map(Waiting) else { return };
        let asked =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { question(view, kind, message, frame) }));
        let Ok(Some((app, window, request))) = asked else { return waiting.give(false) };
        tauri::async_runtime::spawn(async move {
            let choice = crate::effects::show_message(&app, Some(window.as_str()), &request).await;
            let yes = choice.is_ok_and(|choice| choice == 0 && request.buttons.len() > 1);
            let _ = app.run_on_main_thread(move || waiting.give(yes));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_can_tell_and_ask() {
        let tell = request(ALERT, "Saved", "Plan").unwrap();
        assert_eq!((tell.title.as_deref(), tell.text.as_str()), (Some("Plan"), "Saved"));
        assert_eq!((tell.buttons, tell.cancel_index), (vec!["OK".to_owned()], 0));
        let ask = request(CONFIRM, "Delete?", " ").unwrap();
        assert_eq!(ask.title, None);
        assert_eq!((ask.buttons, ask.cancel_index), (vec!["OK".to_owned(), "Cancel".to_owned()], 1));
        assert!(request("Your name?", "Ada", "Plan").is_none(), "a text question has no dialog");
    }
}
