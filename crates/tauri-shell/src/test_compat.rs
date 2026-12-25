//! TAURI-COMPAT's test hooks for the screen walk inside the real shell (`e2e/webkit/run.sh --checks shell`). The
//! commands work only in the rendering test mode (`CODEBOT_SHELL_TEST=1` and `CODEBOT_SHELL_TEST_RENDER=1`), as
//! `test_input.rs`:
//! - `shell_test_drag`: a drag that comes from outside the app, with files or a plain text, given to the calling web
//!   view's drag destination methods with a test `NSDraggingInfo` on a private pasteboard. No drag session starts and
//!   the pointer is not used, so a run never moves anything on the user's screen. A file drop goes the real way (wry's
//!   handler, the `tauri://drag-*` events, the shim and `shell_drop_entries`); a text goes to WebKit.
//! - `shell_test_appearance`: the app's appearance (dark, light or the system's), for the walk's dark screens.
//! - `shell_test_eval`: a script of the test in the calling web view. The page itself makes no code from text
//!   (`page_rule.rs`), so the page scripts of the tests ask the shell. As `SPIKE_EVAL_FILE`, it needs only
//!   `CODEBOT_SHELL_TEST=1`. A page script from before that rule makes code from text: [`page_script`] helps it.
//! - [`pick_answer`]: the answer of `shell_pick_color` in the test mode (`CODEBOT_SHELL_TEST_PICK_COLOR`).
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::{shell, test_render};

/// The colour that `shell_pick_color` answers in the test mode: `#rrggbb`, or `cancel` for no colour.
pub const PICK_COLOR_ENV: &str = "CODEBOT_SHELL_TEST_PICK_COLOR";
/// The most paths of one test drag.
pub const PATH_LIMIT: usize = 64;
/// The most characters of the text of one test drag.
pub const TEXT_LIMIT: usize = 4096;
/// How long the private pasteboard of a finished drag is kept: the web content process reads a drop's data after the
/// drop call has returned.
pub const KEEP_FINISHED: Duration = Duration::from_secs(5);

/// The step of a test drag, as AppKit calls the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DragPhase {
    Enter,
    Over,
    Leave,
    Drop,
}

/// What a test drag carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragData {
    Paths(Vec<PathBuf>),
    Text(String),
}

impl DragData {
    /// The items of the drag, for `numberOfValidItemsForDrop`.
    pub fn items(&self) -> isize {
        match self {
            Self::Paths(paths) => isize::try_from(paths.len()).unwrap_or(isize::MAX),
            Self::Text(_) => 1,
        }
    }
}

/// The data of an `enter` step: absolute paths, or a text; one of the two.
pub fn drag_data(paths: Option<Vec<String>>, text: Option<String>) -> Result<DragData, String> {
    match (paths, text) {
        (Some(paths), None) => {
            if paths.is_empty() || paths.len() > PATH_LIMIT {
                return Err(format!("A test drag takes 1 to {PATH_LIMIT} paths."));
            }
            let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
            if paths.iter().any(|path| !path.is_absolute() || path.as_os_str().to_string_lossy().contains('\0')) {
                return Err("A test drag takes absolute paths only.".into());
            }
            Ok(DragData::Paths(paths))
        }
        (None, Some(text)) => {
            if text.is_empty() || text.chars().count() > TEXT_LIMIT {
                return Err(format!("A test drag takes a text of 1 to {TEXT_LIMIT} characters."));
            }
            Ok(DragData::Text(text))
        }
        _ => Err("The enter step of a test drag takes paths or a text.".into()),
    }
}

/// A point in the web view, in page points from the top left.
pub fn check_point(x: f64, y: f64) -> Result<(), String> {
    if x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0 {
        Ok(())
    } else {
        Err("A test drag needs a point inside the web view.".into())
    }
}

/// The answer of `shell_pick_color` in the test mode.
pub fn pick_answer() -> Result<Option<String>, String> {
    pick_answer_from(std::env::var(PICK_COLOR_ENV).ok().as_deref())
}

/// The answer for a value of [`PICK_COLOR_ENV`]: unset gives the refusal of the test mode.
pub fn pick_answer_from(value: Option<&str>) -> Result<Option<String>, String> {
    match value.map(str::trim) {
        None | Some("") => Err("The colour sampler is off in the test mode.".into()),
        Some("cancel") => Ok(None),
        Some(colour) if is_hex_colour(colour) => Ok(Some(colour.to_ascii_lowercase())),
        Some(_) => Err(format!("{PICK_COLOR_ENV} is not #rrggbb or cancel.")),
    }
}

fn is_hex_colour(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn require_render_mode(command: &str) -> Result<(), String> {
    if test_render::render_mode() {
        return Ok(());
    }
    Err(format!("{command} needs {}=1 and {}=1.", shell::TEST_MODE_ENV, test_render::RENDER_ENV))
}

/// `shell_test_drag {phase, x, y, paths?, text?}`: one step of a test drag over the calling web view. `enter` starts
/// a drag with the paths or the text; `over`, `leave` and `drop` use it (their paths and text are not read). Answers
/// `{operation}` (the `NSDragOperation` of the view) for `enter` and `over`, `{prepared, performed}` for `drop`.
#[tauri::command]
pub async fn shell_test_drag(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    phase: DragPhase,
    x: f64,
    y: f64,
    paths: Option<Vec<String>>,
    text: Option<String>,
) -> Result<Value, String> {
    require_render_mode("shell_test_drag")?;
    check_point(x, y)?;
    let data = if phase == DragPhase::Enter { Some(drag_data(paths, text)?) } else { None };
    let answer = drag(&webview, phase, x, y, data).await?;
    if matches!(phase, DragPhase::Drop | DragPhase::Leave) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(KEEP_FINISHED).await;
            let _ = app.run_on_main_thread(release_finished);
        });
    }
    Ok(answer)
}

/// `shell_test_eval {script}`: runs the script in the calling web view.
#[tauri::command]
pub fn shell_test_eval(webview: tauri::Webview, script: String) -> Result<(), String> {
    if !shell::test_mode() {
        return Err(format!("shell_test_eval needs {}=1.", shell::TEST_MODE_ENV));
    }
    webview.eval(script).map_err(|error| error.to_string())
}

/// Makes `new Function("return (…);")` and `eval` of an old page script ask the shell.
const OLD_TEST_SCRIPT: &str = include_str!("old_test_script.js");

/// The text to run for a page script of the tests: a script that does not know `shell_test_eval` is from before the
/// rule of the pages, and gets [`OLD_TEST_SCRIPT`] first. Only in the test mode (`test`).
pub fn page_script(test: bool, code: &str) -> std::borrow::Cow<'_, str> {
    if !test || code.contains("shell_test_eval") {
        return code.into();
    }
    format!("{OLD_TEST_SCRIPT}\n{code}").into()
}

/// `shell_test_appearance {dark}`: the app's appearance; true dark, false light, null the system's. Answers the
/// effective appearance of the app and of the calling window.
#[tauri::command]
pub async fn shell_test_appearance(webview: tauri::Webview, dark: Option<bool>) -> Result<Value, String> {
    require_render_mode("shell_test_appearance")?;
    appearance(&webview, dark).await
}

#[cfg(target_os = "macos")]
async fn on_main<T: Send + 'static>(
    webview: &tauri::Webview,
    run: impl FnOnce(*mut std::ffi::c_void, *mut std::ffi::c_void) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    webview
        .with_webview(move |platform| {
            let _ = sender.send(run(platform.ns_window(), platform.inner()));
        })
        .map_err(|e| e.to_string())?;
    match tokio::time::timeout(Duration::from_secs(10), receiver).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("The web view gave no answer.".into()),
        Err(_) => Err("The web view took more than 10 s.".into()),
    }
}

#[cfg(target_os = "macos")]
async fn drag(
    webview: &tauri::Webview,
    phase: DragPhase,
    x: f64,
    y: f64,
    data: Option<DragData>,
) -> Result<Value, String> {
    on_main(webview, move |window, view| macos::drag(window, view, phase, x, y, data)).await
}

#[cfg(not(target_os = "macos"))]
async fn drag(
    _webview: &tauri::Webview,
    _phase: DragPhase,
    _x: f64,
    _y: f64,
    _data: Option<DragData>,
) -> Result<Value, String> {
    Err("shell_test_drag is not supported on this system yet.".into())
}

#[cfg(target_os = "macos")]
fn release_finished() {
    macos::release_finished();
}

#[cfg(not(target_os = "macos"))]
fn release_finished() {}

#[cfg(target_os = "macos")]
async fn appearance(webview: &tauri::Webview, dark: Option<bool>) -> Result<Value, String> {
    on_main(webview, move |window, _view| macos::appearance(window, dark)).await
}

#[cfg(not(target_os = "macos"))]
async fn appearance(_webview: &tauri::Webview, _dark: Option<bool>) -> Result<Value, String> {
    Err("shell_test_appearance is not supported on this system yet.".into())
}

/// Whether `path` is one of the paths of `data` (for the tests).
#[cfg(test)]
pub fn carries(data: &DragData, path: &std::path::Path) -> bool {
    matches!(data, DragData::Paths(paths) if paths.iter().any(|own| own == path))
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Sel};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
    use objc2_app_kit::{NSApplication, NSPasteboard, NSPasteboardTypeString, NSView, NSWindow};
    use objc2_foundation::{NSArray, NSObject, NSPoint, NSString};
    use serde_json::{Value, json};

    use super::{DragData, DragPhase};
    use crate::test_input::view_point;

    /// `NSDragOperationCopy | Link | Generic | Move`: what a drag from the Finder or a text editor offers.
    const SOURCE_MASK: usize = 1 | 2 | 4 | 16;

    pub struct Ivars {
        pasteboard: Retained<NSPasteboard>,
        window: Retained<NSWindow>,
        location: Cell<NSPoint>,
        sequence: isize,
        valid_items: Cell<isize>,
        formation: Cell<isize>,
        animates: Cell<bool>,
    }

    define_class!(
        /// The `NSDraggingInfo` of a test drag: every method of the protocol, with no source and no dragged image.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "CodebotTestDraggingInfo"]
        #[ivars = Ivars]
        struct TestDraggingInfo;

        impl TestDraggingInfo {
            #[unsafe(method_id(draggingDestinationWindow))]
            fn destination_window(&self) -> Option<Retained<NSWindow>> {
                Some(self.ivars().window.clone())
            }

            #[unsafe(method(draggingSourceOperationMask))]
            fn source_operation_mask(&self) -> usize {
                SOURCE_MASK
            }

            #[unsafe(method(draggingLocation))]
            fn dragging_location(&self) -> NSPoint {
                self.ivars().location.get()
            }

            #[unsafe(method(draggedImageLocation))]
            fn dragged_image_location(&self) -> NSPoint {
                self.ivars().location.get()
            }

            #[unsafe(method_id(draggedImage))]
            fn dragged_image(&self) -> Option<Retained<NSObject>> {
                None
            }

            #[unsafe(method_id(draggingPasteboard))]
            fn dragging_pasteboard(&self) -> Retained<NSPasteboard> {
                self.ivars().pasteboard.clone()
            }

            #[unsafe(method_id(draggingSource))]
            fn dragging_source(&self) -> Option<Retained<NSObject>> {
                None
            }

            #[unsafe(method(draggingSequenceNumber))]
            fn dragging_sequence_number(&self) -> isize {
                self.ivars().sequence
            }

            #[unsafe(method(slideDraggedImageTo:))]
            fn slide_dragged_image_to(&self, _point: NSPoint) {}

            #[unsafe(method_id(namesOfPromisedFilesDroppedAtDestination:))]
            fn names_of_promised_files(&self, _destination: *mut AnyObject) -> Option<Retained<NSObject>> {
                None
            }

            #[unsafe(method(draggingFormation))]
            fn dragging_formation(&self) -> isize {
                self.ivars().formation.get()
            }

            #[unsafe(method(setDraggingFormation:))]
            fn set_dragging_formation(&self, formation: isize) {
                self.ivars().formation.set(formation);
            }

            #[unsafe(method(animatesToDestination))]
            fn animates_to_destination(&self) -> bool {
                self.ivars().animates.get()
            }

            #[unsafe(method(setAnimatesToDestination:))]
            fn set_animates_to_destination(&self, animates: bool) {
                self.ivars().animates.set(animates);
            }

            #[unsafe(method(numberOfValidItemsForDrop))]
            fn number_of_valid_items_for_drop(&self) -> isize {
                self.ivars().valid_items.get()
            }

            #[unsafe(method(setNumberOfValidItemsForDrop:))]
            fn set_number_of_valid_items_for_drop(&self, count: isize) {
                self.ivars().valid_items.set(count);
            }

            #[unsafe(method(enumerateDraggingItemsWithOptions:forView:classes:searchOptions:usingBlock:))]
            fn enumerate_dragging_items(
                &self,
                _options: usize,
                _view: *mut AnyObject,
                _classes: *mut AnyObject,
                _search_options: *mut AnyObject,
                _block: *mut c_void,
            ) {
            }

            #[unsafe(method(springLoadingHighlight))]
            fn spring_loading_highlight(&self) -> isize {
                0
            }

            #[unsafe(method(resetSpringLoading))]
            fn reset_spring_loading(&self) {}
        }
    );

    impl TestDraggingInfo {
        fn new(mtm: MainThreadMarker, ivars: Ivars) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(ivars);
            // SAFETY: `init` of NSObject, the superclass.
            unsafe { msg_send![super(this), init] }
        }
    }

    thread_local! {
        /// The drag between its `enter` and its `drop` or `leave`.
        static CURRENT: RefCell<Option<Retained<TestDraggingInfo>>> = const { RefCell::new(None) };
        /// Finished drags whose pasteboards are released a little later ([`release_finished`]).
        static FINISHED: RefCell<Vec<Retained<NSPasteboard>>> = const { RefCell::new(Vec::new()) };
        static SEQUENCE: Cell<isize> = const { Cell::new(0x0c0d_e000) };
    }

    /// A private pasteboard (not the clipboard) with the file URLs of the paths, or the text.
    pub fn pasteboard_with(data: &DragData) -> Result<Retained<NSPasteboard>, String> {
        let pasteboard = NSPasteboard::pasteboardWithUniqueName();
        pasteboard.clearContents();
        let written = match data {
            DragData::Paths(paths) => {
                let class = AnyClass::get(c"NSURL").ok_or("This macOS has no NSURL.")?;
                let mut urls: Vec<Retained<AnyObject>> = Vec::with_capacity(paths.len());
                for path in paths {
                    let path = NSString::from_str(&path.to_string_lossy());
                    // SAFETY: `+[NSURL fileURLWithPath:]` takes an NSString and returns an NSURL.
                    let url: Option<Retained<AnyObject>> = unsafe { msg_send![class, fileURLWithPath: &*path] };
                    urls.push(url.ok_or("A path gives no file URL.")?);
                }
                let urls = NSArray::from_retained_slice(&urls);
                // SAFETY: NSURL takes the NSPasteboardWriting protocol; `writeObjects:` takes an array of them.
                let written: bool = unsafe { msg_send![&*pasteboard, writeObjects: &*urls] };
                written
            }
            DragData::Text(text) => {
                // SAFETY: a static string of AppKit.
                let kind = unsafe { NSPasteboardTypeString };
                pasteboard.setString_forType(&NSString::from_str(text), kind)
            }
        };
        if written {
            Ok(pasteboard)
        } else {
            release(&pasteboard);
            Err("The test drag's data could not be put on its pasteboard.".into())
        }
    }

    pub fn release(pasteboard: &NSPasteboard) {
        // SAFETY: `releaseGlobally` of NSPasteboard; the pasteboard is a private one of this process.
        let () = unsafe { msg_send![pasteboard, releaseGlobally] };
    }

    /// Releases the pasteboards of the finished drags.
    pub fn release_finished() {
        for pasteboard in FINISHED.with(|finished| std::mem::take(&mut *finished.borrow_mut())) {
            release(&pasteboard);
        }
    }

    fn responds(view: &NSView, selector: Sel) -> bool {
        // SAFETY: `respondsToSelector:` of NSObject.
        unsafe { msg_send![view, respondsToSelector: selector] }
    }

    fn finish(info: Retained<TestDraggingInfo>) {
        FINISHED.with(|finished| finished.borrow_mut().push(info.ivars().pasteboard.clone()));
    }

    fn current() -> Result<Retained<TestDraggingInfo>, String> {
        CURRENT
            .with(|current| current.borrow().clone())
            .ok_or_else(|| "No test drag is on: start one with the enter step.".to_owned())
    }

    /// One step of a test drag, on the main thread, over the web view of `ns_window`.
    pub fn drag(
        ns_window: *mut c_void,
        web_view: *mut c_void,
        phase: DragPhase,
        x: f64,
        y: f64,
        data: Option<DragData>,
    ) -> Result<Value, String> {
        let mtm = MainThreadMarker::new().ok_or("A test drag runs on the main thread.")?;
        // SAFETY: Tauri gives the live window and web view of the calling page, on the main thread.
        let window = unsafe { ns_window.cast::<NSWindow>().as_ref() }.ok_or("The window is gone.")?;
        // SAFETY: as above.
        let view = unsafe { web_view.cast::<NSView>().as_ref() }.ok_or("The web view is gone.")?;
        let (vx, vy) = view_point(x, y, view.bounds().size.height, view.isFlipped());
        let location = view.convertPoint_toView(NSPoint::new(vx, vy), None);
        match phase {
            DragPhase::Enter => {
                let data = data.ok_or("The enter step of a test drag takes paths or a text.")?;
                if let Some(previous) = CURRENT.with(|current| current.borrow_mut().take()) {
                    // SAFETY: `draggingExited:` of the destination, with a dragging info.
                    let () = unsafe { msg_send![view, draggingExited: &*previous] };
                    finish(previous);
                }
                let pasteboard = pasteboard_with(&data)?;
                let sequence = SEQUENCE.with(|sequence| {
                    sequence.set(sequence.get() + 1);
                    sequence.get()
                });
                let info = TestDraggingInfo::new(
                    mtm,
                    Ivars {
                        pasteboard,
                        window: window.retain(),
                        location: Cell::new(location),
                        sequence,
                        valid_items: Cell::new(data.items()),
                        formation: Cell::new(0),
                        animates: Cell::new(true),
                    },
                );
                CURRENT.with(|current| *current.borrow_mut() = Some(info.clone()));
                // SAFETY: `draggingEntered:` of the destination returns an NSDragOperation.
                let operation: usize = unsafe { msg_send![view, draggingEntered: &*info] };
                Ok(json!({ "operation": operation }))
            }
            DragPhase::Over => {
                let info = current()?;
                info.ivars().location.set(location);
                // SAFETY: `draggingUpdated:` of the destination returns an NSDragOperation.
                let operation: usize = unsafe { msg_send![view, draggingUpdated: &*info] };
                Ok(json!({ "operation": operation }))
            }
            DragPhase::Leave => {
                let info = current()?;
                CURRENT.with(|current| current.borrow_mut().take());
                info.ivars().location.set(location);
                // SAFETY: `draggingExited:` of the destination.
                let () = unsafe { msg_send![view, draggingExited: &*info] };
                finish(info);
                Ok(json!({}))
            }
            DragPhase::Drop => {
                let info = current()?;
                CURRENT.with(|current| current.borrow_mut().take());
                info.ivars().location.set(location);
                let prepared = !responds(view, sel!(prepareForDragOperation:))
                    // SAFETY: `prepareForDragOperation:` of the destination returns a BOOL.
                    || unsafe { msg_send![view, prepareForDragOperation: &*info] };
                // SAFETY: `performDragOperation:` of the destination returns a BOOL.
                let performed: bool = prepared && unsafe { msg_send![view, performDragOperation: &*info] };
                if performed && responds(view, sel!(concludeDragOperation:)) {
                    // SAFETY: `concludeDragOperation:` of the destination.
                    let () = unsafe { msg_send![view, concludeDragOperation: &*info] };
                }
                if responds(view, sel!(draggingEnded:)) {
                    // SAFETY: `draggingEnded:` of the destination.
                    let () = unsafe { msg_send![view, draggingEnded: &*info] };
                }
                finish(info);
                Ok(json!({ "prepared": prepared, "performed": performed }))
            }
        }
    }

    /// The appearances that the shell may set: AppKit's light and dark ones.
    const SYSTEM_APPEARANCES: [&str; 2] = ["NSAppearanceNameAqua", "NSAppearanceNameDarkAqua"];

    /// The system appearance of that name. Only [`SYSTEM_APPEARANCES`] are asked: AppKit (macOS 27) answers an
    /// appearance for any name, with that name, so neither nil nor the answer's own name shows a wrong one.
    fn named_appearance(name: &str) -> Result<Retained<AnyObject>, String> {
        if !SYSTEM_APPEARANCES.contains(&name) {
            return Err(format!("{name} is not a system appearance."));
        }
        let class = AnyClass::get(c"NSAppearance").ok_or("This macOS has no NSAppearance.")?;
        let wanted = NSString::from_str(name);
        // SAFETY: `+[NSAppearance appearanceNamed:]` takes an NSString and returns an NSAppearance or nil.
        let appearance: Option<Retained<AnyObject>> = unsafe { msg_send![class, appearanceNamed: &*wanted] };
        appearance
            .filter(|appearance| appearance_name(appearance) == name)
            .ok_or_else(|| format!("This macOS has no appearance {name}."))
    }

    fn appearance_name(appearance: &AnyObject) -> String {
        // SAFETY: `name` of NSAppearance returns an NSString.
        let name: Option<Retained<NSString>> = unsafe { msg_send![appearance, name] };
        name.map(|name| name.to_string()).unwrap_or_default()
    }

    fn effective_name(object: &AnyObject) -> String {
        // SAFETY: `effectiveAppearance` of NSApplication and NSWindow returns an NSAppearance.
        let appearance: Option<Retained<AnyObject>> = unsafe { msg_send![object, effectiveAppearance] };
        appearance.as_deref().map(appearance_name).unwrap_or_default()
    }

    /// Sets `NSApp.appearance` on the main thread and answers the effective appearances.
    pub fn appearance(ns_window: *mut c_void, dark: Option<bool>) -> Result<Value, String> {
        let mtm = MainThreadMarker::new().ok_or("The appearance changes on the main thread.")?;
        let appearance = match dark {
            Some(true) => Some(named_appearance("NSAppearanceNameDarkAqua")?),
            Some(false) => Some(named_appearance("NSAppearanceNameAqua")?),
            None => None,
        };
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: `setAppearance:` of NSApplication takes an NSAppearance or nil.
        let () = unsafe { msg_send![&*app, setAppearance: appearance.as_deref()] };
        // SAFETY: Tauri gives the live window of the calling page, on the main thread.
        let window = unsafe { ns_window.cast::<AnyObject>().as_ref() };
        Ok(json!({
            "app": effective_name(&app),
            "window": window.map(effective_name),
        }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_drag_data_is_on_a_private_pasteboard() {
            let general = NSPasteboard::generalPasteboard().name().to_string();
            let paths = vec![std::env::temp_dir().join("codebot drag ✓"), std::path::PathBuf::from("/tmp/notes.md")];
            let pasteboard = pasteboard_with(&DragData::Paths(paths.clone())).unwrap();
            assert_ne!(pasteboard.name().to_string(), general);
            let url_class: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"NSURL").unwrap(), class] };
            let classes = NSArray::from_retained_slice(&[url_class]);
            let none: Option<&AnyObject> = None;
            let objects: Option<Retained<NSArray<AnyObject>>> =
                unsafe { msg_send![&*pasteboard, readObjectsForClasses: &*classes, options: none] };
            let read: Vec<String> = objects
                .unwrap()
                .iter()
                .filter_map(|url| {
                    let path: Option<Retained<NSString>> = unsafe { msg_send![&*url, path] };
                    path.map(|path| path.to_string())
                })
                .collect();
            let expected: Vec<String> = paths.iter().map(|path| path.to_string_lossy().into_owned()).collect();
            assert_eq!(read, expected);
            release(&pasteboard);

            let pasteboard = pasteboard_with(&DragData::Text("codebot page drag".into())).unwrap();
            let kind = unsafe { NSPasteboardTypeString };
            assert_eq!(pasteboard.stringForType(kind).map(|text| text.to_string()).as_deref(), Some("codebot page drag"));
            release(&pasteboard);
        }

        #[test]
        fn the_light_and_dark_appearances_are_found_by_name() {
            for name in SYSTEM_APPEARANCES {
                assert_eq!(appearance_name(&named_appearance(name).unwrap()), name);
            }
            for name in ["CodebotNoSuchAppearance", "NSAppearanceNameVibrantDark", ""] {
                assert!(named_appearance(name).is_err(), "{name}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn an_enter_step_takes_paths_or_a_text() {
        assert_eq!(
            drag_data(Some(vec!["/tmp/a".into(), "/tmp/b c".into()]), None),
            Ok(DragData::Paths(vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b c")]))
        );
        assert_eq!(drag_data(None, Some("text".into())), Ok(DragData::Text("text".into())));
        assert!(drag_data(None, None).is_err());
        assert!(drag_data(Some(vec!["/tmp/a".into()]), Some("text".into())).is_err());
        assert!(drag_data(Some(vec![]), None).is_err());
        assert!(drag_data(Some(vec!["relative/a".into()]), None).is_err());
        assert!(drag_data(Some(vec!["/tmp/a\0b".into()]), None).is_err());
        assert!(drag_data(Some(vec!["/tmp/a".into(); PATH_LIMIT]), None).is_ok());
        assert!(drag_data(Some(vec!["/tmp/a".into(); PATH_LIMIT + 1]), None).is_err());
        assert!(drag_data(None, Some(String::new())).is_err());
        assert!(drag_data(None, Some("é".repeat(TEXT_LIMIT))).is_ok());
        assert!(drag_data(None, Some("é".repeat(TEXT_LIMIT + 1))).is_err());
    }

    #[test]
    fn a_page_script_from_before_the_rule_of_the_pages_gets_the_helper() {
        let old = "(async () => { new Function(`return (${step.source});`)(); })();";
        let text = page_script(true, old);
        assert!(text.starts_with(OLD_TEST_SCRIPT) && text.ends_with(old));
        assert_eq!(page_script(false, old), old);
        for known in [include_str!("../../../e2e/fixtures/shell-steps.js"), include_str!("../../../e2e/velm/tauri-page.js")] {
            assert_eq!(page_script(true, known), known);
        }
    }

    #[test]
    fn a_drag_counts_its_items() {
        let paths = DragData::Paths(vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]);
        assert_eq!(paths.items(), 2);
        assert!(carries(&paths, Path::new("/tmp/b")));
        assert!(!carries(&paths, Path::new("/tmp/c")));
        assert_eq!(DragData::Text("x".into()).items(), 1);
    }

    #[test]
    fn points_must_be_inside_the_view() {
        assert!(check_point(0.0, 0.0).is_ok());
        assert!(check_point(12.5, 800.0).is_ok());
        for (x, y) in [(-1.0, 0.0), (0.0, -0.5), (f64::NAN, 1.0), (1.0, f64::INFINITY)] {
            assert!(check_point(x, y).is_err(), "{x} {y}");
        }
    }

    #[test]
    fn the_test_colour_comes_from_the_environment_value() {
        assert_eq!(pick_answer_from(None), Err("The colour sampler is off in the test mode.".into()));
        assert_eq!(pick_answer_from(Some(" ")), Err("The colour sampler is off in the test mode.".into()));
        assert_eq!(pick_answer_from(Some("cancel")), Ok(None));
        assert_eq!(pick_answer_from(Some("#336699")), Ok(Some("#336699".into())));
        assert_eq!(pick_answer_from(Some(" #AbCdEf ")), Ok(Some("#abcdef".into())));
        for bad in ["336699", "#33669", "#3366990", "#33669g", "red", "#ééé"] {
            assert!(pick_answer_from(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_drag_phases_read_from_the_page() {
        let phases: Vec<DragPhase> = serde_json::from_value(json!(["enter", "over", "leave", "drop"])).unwrap();
        assert_eq!(phases, vec![DragPhase::Enter, DragPhase::Over, DragPhase::Leave, DragPhase::Drop]);
        assert!(serde_json::from_value::<DragPhase>(json!("move")).is_err());
    }
}
