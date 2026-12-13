//! `computer-use:start-permission-app-drag` (`PermissionHelpWindow.startDrag`): the application's bundle as a file drag
//! out of the help window, with the 32x32 bundle icon. The checks are pure ([`plan`]); the drag is AppKit's
//! `beginDraggingSessionWithItems:event:source:` on the macOS main thread (other systems have no permission panes
//! and no application to drag, so they answer the "not available" text).
use super::{HELP_LABEL, app_bundle};
use std::path::{Path, PathBuf};

/// `error.computerUse.noAppToDrag`.
pub const TEXT_NO_APP_TO_DRAG: &str = "This build of CodeBot has no application to drag.";
/// `error.computerUse.helpWindowChanged`.
pub const TEXT_HELP_WINDOW_CHANGED: &str = "The permission help window changed before the drag started.";
/// `new Error("The Computer Use drag must start in the help window.")`.
pub const TEXT_MUST_START_IN_HELP: &str = "The Computer Use drag must start in the help window.";

/// The checks before the icon is read: the sender is the help window, and there is a bundle to drag.
pub fn plan(label: &str, bundle: Option<PathBuf>) -> Result<PathBuf, String> {
    if label != HELP_LABEL {
        return Err(TEXT_MUST_START_IN_HELP.to_owned());
    }
    bundle.ok_or_else(|| TEXT_NO_APP_TO_DRAG.to_owned())
}

/// The generation check after the icon is read: a `close` or a newer `show` changed the help window.
pub fn still_current(started: u64, now: u64, window_present: bool) -> Result<(), String> {
    if started == now && window_present { Ok(()) } else { Err(TEXT_HELP_WINDOW_CHANGED.to_owned()) }
}

/// Starts the drag of `path` with `icon` from the window `window`.
#[cfg(target_os = "macos")]
pub fn start(app: &tauri::AppHandle, window: &tauri::WebviewWindow, path: &Path, icon: &app_bundle::Rgba) -> Result<(), String> {
    use std::sync::mpsc;
    let png = app_bundle::png(icon);
    let path = path.to_path_buf();
    let ns_window = window.ns_window().map_err(|e| e.to_string())? as usize;
    let (sender, receiver) = mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = sender.send(mac::begin(ns_window, &path, &png));
    })
    .map_err(|e| e.to_string())?;
    receiver.recv().map_err(|e| e.to_string())?
}

#[cfg(not(target_os = "macos"))]
pub fn start(_app: &tauri::AppHandle, _window: &tauri::WebviewWindow, _path: &Path, _icon: &app_bundle::Rgba) -> Result<(), String> {
    Err(TEXT_NO_APP_TO_DRAG.to_owned())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::runtime::AnyObject;
    use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{
        NSApplication, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession, NSDraggingSource, NSImage,
        NSPasteboardWriting, NSWindow,
    };
    use objc2_foundation::{NSArray, NSData, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL};
    use std::path::Path;

    define_class!(
        /// The source of the drag: a copy to any place, as Electron's `startDrag`.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "CodebotPermissionAppDragSource"]
        struct Source;

        unsafe impl NSObjectProtocol for Source {}

        unsafe impl NSDraggingSource for Source {
            #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
            fn source_operation_mask(&self, _session: &NSDraggingSession, _context: NSDraggingContext) -> NSDragOperation {
                NSDragOperation::Copy
            }
        }
    );

    /// Begins the drag in the content view of the `NSWindow` at `ns_window`, from the event being handled.
    pub fn begin(ns_window: usize, path: &Path, png: &[u8]) -> Result<(), String> {
        let mtm = MainThreadMarker::new().ok_or("The drag must start on the main thread.")?;
        // SAFETY: the pointer is the live NSWindow of the calling web view, used on the main thread.
        let window: &NSWindow = unsafe { &*(ns_window as *const NSWindow) };
        let view = window.contentView().ok_or("The help window has no view.")?;
        let event = NSApplication::sharedApplication(mtm).currentEvent().ok_or("There is no mouse event to drag from.")?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let data = NSData::with_bytes(png);
        let image = NSImage::initWithData(NSImage::alloc(), &data).ok_or("The application icon could not be read.")?;
        let size = NSSize::new(32.0, 32.0);
        image.setSize(size);
        let writer: Retained<ProtocolObject<dyn NSPasteboardWriting>> = ProtocolObject::from_retained(url);
        let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), &writer);
        let at = view.convertPoint_fromView(event.locationInWindow(), None);
        let frame = NSRect::new(NSPoint::new(at.x - size.width / 2.0, at.y - size.height / 2.0), size);
        unsafe { item.setDraggingFrame_contents(frame, Some(AsRef::<AnyObject>::as_ref(&*image))) };
        let source: Retained<Source> = unsafe { msg_send![Source::alloc(mtm), init] };
        let items = NSArray::from_retained_slice(&[item]);
        let _ = view.beginDraggingSessionWithItems_event_source(&items, &event, ProtocolObject::from_ref(&*source));
        // The session keeps its source for the drag; the class has no state to free.
        std::mem::forget(source);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_help_window_drags_and_only_with_a_bundle() {
        let bundle = Some(PathBuf::from("/Applications/OpenBot Code.app"));
        assert_eq!(plan(HELP_LABEL, bundle.clone()), Ok(PathBuf::from("/Applications/OpenBot Code.app")));
        assert_eq!(plan("main", bundle), Err(TEXT_MUST_START_IN_HELP.to_owned()));
        assert_eq!(plan(HELP_LABEL, None), Err(TEXT_NO_APP_TO_DRAG.to_owned()));
        // The first check wins, as `sender.id !== this.#rendererId` runs before the bundle is read.
        assert_eq!(plan("main", None), Err(TEXT_MUST_START_IN_HELP.to_owned()));
    }

    #[test]
    fn a_closed_or_replaced_help_window_fails_the_drag() {
        assert_eq!(still_current(3, 3, true), Ok(()));
        assert_eq!(still_current(3, 4, true), Err(TEXT_HELP_WINDOW_CHANGED.to_owned()));
        assert_eq!(still_current(3, 3, false), Err(TEXT_HELP_WINDOW_CHANGED.to_owned()));
    }

    #[test]
    fn the_texts_match_the_catalog_and_the_handler() {
        let catalog = include_str!("../../../../../packages/i18n/src/messages/en/error/computerUse.ts");
        assert!(catalog.contains(&format!("\"error.computerUse.noAppToDrag\": \"{TEXT_NO_APP_TO_DRAG}\"")));
        assert!(catalog.contains(&format!("\"error.computerUse.helpWindowChanged\": \"{TEXT_HELP_WINDOW_CHANGED}\"")));
        let window = include_str!("../../../../../src/main/computer-use-permission-help-window.ts");
        assert!(window.contains(TEXT_MUST_START_IN_HELP));
    }
}
