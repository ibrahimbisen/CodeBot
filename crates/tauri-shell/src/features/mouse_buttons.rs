use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{Message, msg_send, sel};
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSView, NSWindow};
use objc2_foundation::{NSPoint, NSString};
use tauri::{AppHandle, Manager};

use crate::{live_pages, shell};

const BACK_BUTTON: isize = 3;
const FORWARD_BUTTON: isize = 4;
const LEFT_BRACKET_KEY: u16 = 33;
const RIGHT_BRACKET_KEY: u16 = 30;

#[derive(Clone, Copy)]
enum Direction {
    Back,
    Forward,
}

impl Direction {
    fn name(self) -> &'static str {
        match self {
            Self::Back => "back",
            Self::Forward => "forward",
        }
    }
}

struct Target {
    label: String,
    web_view: Retained<NSView>,
    is_live_page: bool,
}

fn app_window(app: &AppHandle, event: &NSEvent) -> Option<(String, Retained<NSWindow>)> {
    let number = event.windowNumber();
    app.windows().into_iter().find_map(|(label, window)| {
        if !shell::zooms(&label) || number == 0 {
            return None;
        }
        let pointer = window.ns_window().ok()?;
        let ns_window = unsafe { pointer.cast::<NSWindow>().as_ref() }?;
        (ns_window.windowNumber() == number).then(|| (label, ns_window.retain()))
    })
}

fn web_view_of(view: Option<Retained<NSView>>) -> Option<Retained<NSView>> {
    let class = AnyClass::get(c"WKWebView")?;
    let mut next = view;
    while let Some(view) = next {
        let is_web_view: bool = unsafe { msg_send![&*view, isKindOfClass: class] };
        if is_web_view {
            return Some(view);
        }
        next = unsafe { view.superview() };
    }
    None
}

fn shows_live_page(web_view: &NSView) -> bool {
    let url: Option<Retained<AnyObject>> = unsafe { msg_send![web_view, URL] };
    let Some(url) = url else { return false };
    let scheme: Option<Retained<NSString>> = unsafe { msg_send![&*url, scheme] };
    scheme.is_some_and(|scheme| scheme.to_string() == live_pages::SCHEME)
}

fn target_under_pointer(app: &AppHandle, event: &NSEvent) -> Option<Target> {
    let (label, window) = app_window(app, event)?;
    let content = window.contentView()?;
    let parent = unsafe { content.superview() }?;
    let point = parent.convertPoint_fromView(event.locationInWindow(), None);
    let web_view = web_view_of(content.hitTest(point))?;
    let is_live_page = shows_live_page(&web_view);
    Some(Target {
        label,
        web_view,
        is_live_page,
    })
}

fn focused_live_page(app: &AppHandle, event: &NSEvent) -> Option<Target> {
    let (label, window) = app_window(app, event)?;
    let responder = window.firstResponder()?;
    let view = responder.downcast::<NSView>().ok()?;
    let web_view = web_view_of(Some(view))?;
    shows_live_page(&web_view).then_some(Target {
        label,
        web_view,
        is_live_page: true,
    })
}

fn css_point(web_view: &NSView, location: NSPoint) -> (f64, f64) {
    let point = web_view.convertPoint_fromView(location, None);
    let y = if web_view.isFlipped() {
        point.y
    } else {
        web_view.bounds().size.height - point.y
    };
    let responds: bool = unsafe { msg_send![web_view, respondsToSelector: sel!(pageZoom)] };
    let zoom: f64 = if responds {
        unsafe { msg_send![web_view, pageZoom] }
    } else {
        1.0
    };
    (point.x / zoom, y / zoom)
}

fn step_page(web_view: &NSView, direction: Direction) {
    unsafe {
        let _: *mut AnyObject = match direction {
            Direction::Back => msg_send![web_view, goBack],
            Direction::Forward => msg_send![web_view, goForward],
        };
    }
}

fn step(app: &AppHandle, target: &Target, direction: Direction, source: &str, location: NSPoint) {
    if target.label.starts_with(shell::PAGE_WINDOW_PREFIX) {
        if target.is_live_page {
            step_page(&target.web_view, direction);
        }
        return;
    }
    let Some(web_view) = app.get_webview(&target.label) else {
        return;
    };
    let (x, y) = css_point(&target.web_view, location);
    let script = format!(
        "window.dispatchEvent(new CustomEvent('codebot:history-button',{{detail:{{direction:'{}',source:'{source}',x:{x},y:{y}}}}}))",
        direction.name()
    );
    if let Err(why) = web_view.eval(script) {
        tracing::warn!(%why, "a back or forward button did not reach the page");
    }
}

fn button(app: &AppHandle, event: &NSEvent) -> bool {
    let direction = match event.buttonNumber() {
        BACK_BUTTON => Direction::Back,
        FORWARD_BUTTON => Direction::Forward,
        _ => return false,
    };
    let Some(target) = target_under_pointer(app, event) else {
        return false;
    };
    if event.r#type() == NSEventType::OtherMouseUp {
        let source = if target.is_live_page { "page" } else { "frame" };
        step(app, &target, direction, source, event.locationInWindow());
    }
    target.is_live_page
}

fn swipe(app: &AppHandle, event: &NSEvent) -> bool {
    let delta = event.deltaX();
    if delta == 0.0 {
        return false;
    }
    let Some(target) = target_under_pointer(app, event) else {
        return false;
    };
    let direction = if delta > 0.0 {
        Direction::Back
    } else {
        Direction::Forward
    };
    step(app, &target, direction, "swipe", event.locationInWindow());
    true
}

fn bracket_key(app: &AppHandle, event: &NSEvent) -> bool {
    let direction = match event.keyCode() {
        LEFT_BRACKET_KEY => Direction::Back,
        RIGHT_BRACKET_KEY => Direction::Forward,
        _ => return false,
    };
    let modifiers = NSEventModifierFlags::Command
        | NSEventModifierFlags::Shift
        | NSEventModifierFlags::Option
        | NSEventModifierFlags::Control;
    if event.modifierFlags() & modifiers != NSEventModifierFlags::Command {
        return false;
    }
    let Some(target) = focused_live_page(app, event) else {
        return false;
    };
    step(app, &target, direction, "page", event.locationInWindow());
    true
}

pub fn install(app: &AppHandle) {
    let handle = app.clone();
    let block = RcBlock::new(move |pointer: NonNull<NSEvent>| -> *mut NSEvent {
        let event = unsafe { pointer.as_ref() };
        let kind = event.r#type();
        let taken = if kind == NSEventType::OtherMouseDown || kind == NSEventType::OtherMouseUp {
            button(&handle, event)
        } else if kind == NSEventType::Swipe {
            swipe(&handle, event)
        } else {
            bracket_key(&handle, event)
        };
        if taken {
            std::ptr::null_mut()
        } else {
            pointer.as_ptr()
        }
    });
    let mask = NSEventMask::OtherMouseDown
        | NSEventMask::OtherMouseUp
        | NSEventMask::Swipe
        | NSEventMask::KeyDown;
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
    std::mem::forget(monitor);
}
