//! Notification clicks (Electron's `Notification` `click`), per platform.
//!
//! - [`Clicks`]: the click callbacks by notification id; a click runs its callback once. Same on every platform.
//! - macOS: [`macos`] posts through `UNUserNotificationCenter` and its delegate reports the click. This needs an app
//!   bundle (the center crashes without one); outside a bundle the caller falls back to `notify-rust` (no click).
//! - Windows: [`windows`] shows a toast with `on_activated`.
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

/// A click callback.
pub type OnClick = Box<dyn FnOnce() + Send>;

/// The pending click callbacks by notification id.
#[derive(Default)]
pub struct Clicks(Mutex<HashMap<String, OnClick>>);

impl Clicks {
    pub fn new() -> Self {
        Self::default()
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, OnClick>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Remembers the callback of a shown notification.
    pub fn add(&self, id: &str, on_click: OnClick) {
        self.map().insert(id.to_owned(), on_click);
    }

    /// The user clicked notification `id`: runs its callback once (outside the lock). False for an unknown id.
    pub fn fire(&self, id: &str) -> bool {
        let callback = self.map().remove(id);
        match callback {
            Some(callback) => {
                callback();
                true
            }
            None => false,
        }
    }

    /// The notification went away without a click (dismissed, failed to show).
    pub fn forget(&self, id: &str) {
        self.map().remove(id);
    }

    pub fn len(&self) -> usize {
        self.map().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The process's click table.
pub fn clicks() -> &'static Clicks {
    static CLICKS: OnceLock<Clicks> = OnceLock::new();
    CLICKS.get_or_init(Clicks::new)
}

pub type OnEarlierClick = Box<dyn Fn(Value) + Send + Sync>;

static ON_EARLIER_CLICK: OnceLock<OnEarlierClick> = OnceLock::new();

pub fn on_earlier_click(open: OnEarlierClick) {
    let _ = ON_EARLIER_CLICK.set(open);
}

pub fn next_id(opens: Option<&Value>) -> String {
    let id = format!("codebot-notification-{:032x}", rand::random::<u128>());
    match opens {
        Some(opens) => format!("{id}|{opens}"),
        None => id,
    }
}

fn opened_by(id: &str) -> Option<Value> {
    serde_json::from_str(id.split_once('|')?.1).ok()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn clicked(clicks: &Clicks, id: &str, open: Option<&OnEarlierClick>) {
    if clicks.fire(id) {
        return;
    }
    if let (Some(open), Some(target)) = (open, opened_by(id)) {
        open(target);
    }
}

/// True when the executable is the one of an app bundle (`*.app/Contents/MacOS/<name>`).
pub fn in_app_bundle(executable: Option<&std::path::Path>) -> bool {
    let Some(folder) = executable.and_then(std::path::Path::parent) else { return false };
    folder.ends_with("Contents/MacOS")
        && folder.parent().and_then(std::path::Path::parent).and_then(|bundle| bundle.extension()).is_some_and(|extension| extension == "app")
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod macos {
    use std::sync::OnceLock;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::{AnyThread, define_class, msg_send};
    use objc2_foundation::{NSError, NSObject, NSObjectProtocol, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions,
        UNNotificationRequest, UNNotificationResponse, UNNotificationSettings, UNNotificationSound, UNUserNotificationCenter,
        UNUserNotificationCenterDelegate,
    };

    use super::{ON_EARLIER_CLICK, OnClick, Value, clicked, clicks, next_id};

    define_class!(
        /// Reports the click of a notification and lets banners show while the app is in front.
        #[unsafe(super(NSObject))]
        #[name = "CodebotNotificationDelegate"]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                completion: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                completion.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::Sound,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(
                &self,
                _center: &UNUserNotificationCenter,
                response: &UNNotificationResponse,
                completion: &block2::DynBlock<dyn Fn()>,
            ) {
                let id = response.notification().request().identifier().to_string();
                clicked(clicks(), &id, ON_EARLIER_CLICK.get());
                completion.call(());
            }
        }
    );

    fn center() -> Retained<UNUserNotificationCenter> {
        static SET: OnceLock<()> = OnceLock::new();
        let center = UNUserNotificationCenter::currentNotificationCenter();
        SET.get_or_init(|| {
            let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
            center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            std::mem::forget(delegate);
        });
        center
    }

    pub fn listen() {
        let _ = center();
    }

    static LAST_FAILURE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

    pub fn take_failure() -> Option<String> {
        LAST_FAILURE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take()
    }

    fn post(id: String, title: &str, body: &str, silent: bool) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        if !silent {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&id), &content, None);
        let done = RcBlock::new(move |error: *mut NSError| {
            if let Some(error) = unsafe { error.as_ref() } {
                clicks().forget(&id);
                *LAST_FAILURE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(error.localizedDescription().to_string());
            }
        });
        center().addNotificationRequest_withCompletionHandler(&request, Some(&done));
    }

    pub fn show(title: &str, body: &str, silent: bool, opens: Option<&Value>, on_click: OnClick) -> Result<(), String> {
        static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let id = next_id(opens);
        clicks().add(&id, on_click);
        if ASKED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            post(id, title, body, silent);
            return Ok(());
        }
        let (title, body) = (title.to_owned(), body.to_owned());
        let id = std::sync::Mutex::new(Some(id));
        let asked = RcBlock::new(move |_granted: objc2::runtime::Bool, _error: *mut NSError| {
            if let Some(id) = id.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
                post(id, &title, &body, silent);
            }
        });
        center().requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &asked);
        Ok(())
    }

    pub fn permission() -> &'static str {
        let (sender, receiver) = std::sync::mpsc::channel();
        let read = RcBlock::new(move |settings: std::ptr::NonNull<UNNotificationSettings>| {
            let _ = sender.send(unsafe { settings.as_ref() }.authorizationStatus());
        });
        center().getNotificationSettingsWithCompletionHandler(&read);
        match receiver.recv_timeout(std::time::Duration::from_secs(2)) {
            Ok(UNAuthorizationStatus::Denied) => "denied",
            Ok(UNAuthorizationStatus::NotDetermined) => "not-determined",
            Ok(_) => "granted",
            Err(_) => "unknown",
        }
    }
}

#[cfg(windows)]
pub mod windows {
    use super::{OnClick, clicks, next_id};

    /// Shows a toast; `on_click` runs when the user activates it.
    pub fn show(app_id: &str, title: &str, body: &str, silent: bool, on_click: OnClick) -> Result<(), String> {
        let id = next_id(None);
        clicks().add(&id, on_click);
        let fired = id.clone();
        let mut toast = tauri_winrt_notification::Toast::new(app_id).title(title).text1(body).on_activated(move |_| {
            clicks().fire(&fired);
            Ok(())
        });
        if silent {
            toast = toast.sound(None);
        }
        toast.show().map_err(|error| {
            clicks().forget(&id);
            error.to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn a_click_runs_its_callback_once() {
        let clicks = Clicks::new();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        clicks.add("a", Box::new(move || { seen.fetch_add(1, Ordering::SeqCst); }));
        clicks.add("b", Box::new(|| {}));
        assert!(!clicks.fire("missing"));
        assert!(clicks.fire("a"));
        assert!(!clicks.fire("a"));
        assert_eq!(count.load(Ordering::SeqCst), 1);
        clicks.forget("b");
        assert!(clicks.is_empty());
    }

    #[test]
    fn ids_are_unique() {
        assert_ne!(next_id(None), next_id(None));
        assert_ne!(next_id(None), "codebot-notification-1", "an id of an earlier run must not come back");
    }

    #[test]
    fn a_click_on_a_notification_of_an_earlier_run_tells_what_it_opens() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let seen = opened.clone();
        let open: OnEarlierClick = Box::new(move |target| seen.lock().unwrap().push(target));
        let target = serde_json::json!({ "serverId": "local", "agentId": "a|1", "threadId": null });
        let id = next_id(Some(&target));
        let clicks = Clicks::new();
        clicked(&clicks, &id, Some(&open));
        assert_eq!(*opened.lock().unwrap(), std::slice::from_ref(&target));
        clicked(&clicks, &next_id(None), Some(&open));
        clicks.add(&id, Box::new(|| {}));
        clicked(&clicks, &id, Some(&open));
        assert_eq!(opened.lock().unwrap().len(), 1, "a click of this run uses its own callback");
    }

    #[test]
    fn only_an_app_bundle_can_use_the_center() {
        assert!(in_app_bundle(Some(Path::new("/Applications/OpenBot Code.app/Contents/MacOS/codebot"))));
        assert!(!in_app_bundle(Some(Path::new("/Users/x/target/debug/codebot"))));
        assert!(!in_app_bundle(None));
    }
}
