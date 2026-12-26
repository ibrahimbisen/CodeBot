//! The CoreGraphics input events and the Accessibility check. The login window helper uses this file too.
use std::ffi::c_void;

use codebot_host::remote_screen::play::{Button, Magnify};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

#[repr(C)]
#[derive(Clone, Copy)]
struct CgPoint {
    x: f64,
    y: f64,
}

pub const PIXELS: u32 = 0;
pub const LINES: u32 = 1;
const DELTA_X: u32 = 4;
const DELTA_Y: u32 = 5;
const GESTURE_EVENT: u32 = 29;
const GESTURE_KIND: u32 = 110;
const GESTURE_MAGNIFY: i64 = 8;
const GESTURE_AMOUNT: u32 = 113;
const GESTURE_PHASE: u32 = 132;

/// `kCGHIDEventTap`.
const HID_TAP: u32 = 0;
/// `kCGMouseEventClickState`.
const CLICK_STATE: u32 = 1;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        kind: u32,
        position: CgPoint,
        button: u32,
    ) -> *mut c_void;
    fn CGEventCreateKeyboardEvent(source: *const c_void, keycode: u16, down: bool) -> *mut c_void;
    fn CGEventCreateScrollWheelEvent2(
        source: *const c_void,
        units: u32,
        count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> *mut c_void;
    fn CGEventKeyboardSetUnicodeString(event: *mut c_void, length: usize, text: *const u16);
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
    fn CGEventSetDoubleValueField(event: *mut c_void, field: u32, value: f64);
    fn CGEventCreate(source: *const c_void) -> *mut c_void;
    fn CGEventSetType(event: *mut c_void, kind: u32);
    fn CGEventSetLocation(event: *mut c_void, position: CgPoint);
    fn CGEventPost(tap: u32, event: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
}

/// The app may send input (Accessibility).
pub fn trusted() -> bool {
    // SAFETY: a plain call without arguments.
    unsafe { AXIsProcessTrusted() }
}

/// Shows the system question for Accessibility (`kAXTrustedCheckOptionPrompt`).
pub fn ask_trust() {
    let key = NSString::from_str("AXTrustedCheckOptionPrompt");
    let yes = NSNumber::new_bool(true);
    let options = NSDictionary::from_slices(&[&*key], &[&*yes]);
    // SAFETY: the dictionary lives for the call (`NSDictionary` is toll-free bridged to `CFDictionary`).
    let _ = unsafe {
        AXIsProcessTrustedWithOptions((&*options as *const NSDictionary<NSString, NSNumber>).cast())
    };
}

/// The event flags of the viewer's modifiers (Alt 1, Control 2, Meta 4, Shift 8).
pub fn flags(modifiers: u64) -> u64 {
    let mut flags = 0;
    if modifiers & 1 != 0 {
        flags |= 0x0008_0000;
    }
    if modifiers & 2 != 0 {
        flags |= 0x0004_0000;
    }
    if modifiers & 4 != 0 {
        flags |= 0x0010_0000;
    }
    if modifiers & 8 != 0 {
        flags |= 0x0002_0000;
    }
    flags
}

/// Posts an event and releases it.
fn post(event: *mut c_void, flags: Option<u64>) {
    if event.is_null() {
        return;
    }
    // SAFETY: `event` is a new event of a CoreGraphics create call; it is released once after the post.
    unsafe {
        if let Some(flags) = flags {
            CGEventSetFlags(event, flags);
        }
        CGEventPost(HID_TAP, event);
        CFRelease(event);
    }
}

pub enum Mouse {
    Move,
    Down,
    Up,
    Drag,
}

pub fn mouse_kind(action: &Mouse, button: Button) -> u32 {
    match (action, button) {
        (Mouse::Move, _) => 5,
        (Mouse::Down, Button::Left) => 1,
        (Mouse::Up, Button::Left) => 2,
        (Mouse::Drag, Button::Left) => 6,
        (Mouse::Down, Button::Right) => 3,
        (Mouse::Up, Button::Right) => 4,
        (Mouse::Drag, Button::Right) => 7,
        (Mouse::Down, _) => 25,
        (Mouse::Up, _) => 26,
        (Mouse::Drag, _) => 27,
    }
}

pub fn mouse(
    action: Mouse,
    button: Button,
    x: f64,
    y: f64,
    clicks: i64,
    flags: u64,
    delta: (i32, i32),
) {
    let kind = mouse_kind(&action, button);
    // SAFETY: a CoreGraphics create call without a source; `post` releases the event.
    let event = unsafe {
        CGEventCreateMouseEvent(std::ptr::null(), kind, CgPoint { x, y }, button.number())
    };
    if !event.is_null() && matches!(kind, 1 | 2 | 3 | 4 | 25 | 26) {
        // SAFETY: `event` is the new mouse event.
        unsafe { CGEventSetIntegerValueField(event, CLICK_STATE, clicks.clamp(1, 3)) };
    }
    if !event.is_null() && delta != (0, 0) {
        // SAFETY: `event` is the new mouse event.
        unsafe {
            CGEventSetIntegerValueField(event, DELTA_X, i64::from(delta.0));
            CGEventSetIntegerValueField(event, DELTA_Y, i64::from(delta.1));
        }
    }
    post(event, Some(flags));
}

pub fn scroll(units: u32, delta_x: i32, delta_y: i32, flags: u64) {
    let wheel = |delta: i32| (-delta).clamp(-10_000, 10_000);
    // SAFETY: a CoreGraphics create call (two wheels); `post` releases the event.
    let event = unsafe {
        CGEventCreateScrollWheelEvent2(
            std::ptr::null(),
            units,
            2,
            wheel(delta_y),
            wheel(delta_x),
            0,
        )
    };
    post(event, Some(flags));
}

pub fn magnify(step: Magnify, x: f64, y: f64) {
    let (phase, amount) = match step {
        Magnify::Begin => (1, 0.0),
        Magnify::Change(amount) => (2, amount),
        Magnify::End => (4, 0.0),
    };
    // SAFETY: a new event without a source gets the fields of a magnify gesture; `post` releases it.
    let event = unsafe { CGEventCreate(std::ptr::null()) };
    if event.is_null() {
        return;
    }
    // SAFETY: `event` is the new event.
    unsafe {
        CGEventSetType(event, GESTURE_EVENT);
        CGEventSetLocation(event, CgPoint { x, y });
        CGEventSetIntegerValueField(event, GESTURE_KIND, GESTURE_MAGNIFY);
        CGEventSetIntegerValueField(event, GESTURE_PHASE, phase);
        CGEventSetDoubleValueField(event, GESTURE_AMOUNT, amount);
    }
    post(event, None);
}

pub fn key(keycode: u16, down: bool, flags: u64) {
    // SAFETY: a CoreGraphics create call; `post` releases the event.
    let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), keycode, down) };
    post(event, Some(flags));
}

/// Types the text as Unicode key events (a few characters an event).
pub fn type_text(text: &str) {
    let units: Vec<u16> = text.encode_utf16().collect();
    for chunk in units.chunks(16) {
        for down in [true, false] {
            // SAFETY: a CoreGraphics create call; the text is set from a live slice; `post` releases the event.
            let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), 0, down) };
            if event.is_null() {
                continue;
            }
            // SAFETY: `event` is the new keyboard event and `chunk` holds `chunk.len()` UTF-16 units.
            unsafe { CGEventKeyboardSetUnicodeString(event, chunk.len(), chunk.as_ptr()) };
            post(event, Some(0));
        }
    }
}

/// The Mac key code of a `KeyboardEvent.code` (US layout positions).
pub fn key_code(code: &str) -> Option<u16> {
    if let Some(letter) = code.strip_prefix("Key").filter(|rest| rest.len() == 1) {
        const LETTERS: [u16; 26] = [
            0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7,
            16, 6,
        ];
        let index = letter.as_bytes()[0].checked_sub(b'A')?;
        return LETTERS.get(usize::from(index)).copied();
    }
    if let Some(digit) = code.strip_prefix("Digit").filter(|rest| rest.len() == 1) {
        const DIGITS: [u16; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
        let index = digit.as_bytes()[0].checked_sub(b'0')?;
        return DIGITS.get(usize::from(index)).copied();
    }
    Some(match code {
        "Enter" => 36,
        "NumpadEnter" => 76,
        "Tab" => 48,
        "Space" => 49,
        "Backspace" => 51,
        "Escape" => 53,
        "Delete" => 117,
        "Minus" => 27,
        "Equal" => 24,
        "BracketLeft" => 33,
        "BracketRight" => 30,
        "Backslash" => 42,
        "Semicolon" => 41,
        "Quote" => 39,
        "Backquote" => 50,
        "Comma" => 43,
        "Period" => 47,
        "Slash" => 44,
        "IntlBackslash" => 10,
        "CapsLock" => 57,
        "ArrowLeft" => 123,
        "ArrowRight" => 124,
        "ArrowDown" => 125,
        "ArrowUp" => 126,
        "Home" => 115,
        "End" => 119,
        "PageUp" => 116,
        "PageDown" => 121,
        "F1" => 122,
        "F2" => 120,
        "F3" => 99,
        "F4" => 118,
        "F5" => 96,
        "F6" => 97,
        "F7" => 98,
        "F8" => 100,
        "F9" => 101,
        "F10" => 109,
        "F11" => 103,
        "F12" => 111,
        _ => return None,
    })
}

/// The Mac key code of a `KeyboardEvent.key`, for the input without a `code`.
pub fn key_code_of_key(key: &str) -> Option<u16> {
    let mut chars = key.chars();
    if let (Some(single), None) = (chars.next(), chars.next()) {
        if single.is_ascii_alphabetic() {
            return key_code(&format!("Key{}", single.to_ascii_uppercase()));
        }
        if single.is_ascii_digit() {
            return key_code(&format!("Digit{single}"));
        }
        return if single == ' ' { Some(49) } else { None };
    }
    key_code(key)
}
