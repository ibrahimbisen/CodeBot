//! The keyboard layout of this Mac: which key (and Shift) types each character, so the viewer's characters come out
//! the same on any layout of the viewer and of the host.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::c_void;

/// The key codes a layout has (the keys of a full Mac keyboard).
const KEY_CODES: u16 = 128;
/// `kUCKeyActionDisplay`.
const ACTION_DISPLAY: u16 = 3;
/// `kUCKeyTranslateNoDeadKeysMask`.
const NO_DEAD_KEYS: u32 = 1;
/// `shiftKey >> 8`.
const SHIFT_STATE: u32 = 2;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: *const c_void) -> *const c_void;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void,
        key_code: u16,
        action: u16,
        modifier_state: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: usize,
        length: *mut usize,
        text: *mut u16,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
}

/// A character's key on this Mac's layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutKey {
    pub code: u16,
    pub shift: bool,
}

/// The characters of the current layout. Call it on the main thread (Text Input Sources).
pub fn current() -> HashMap<char, LayoutKey> {
    let mut keys = HashMap::new();
    // SAFETY: the input source is a +1 object released below; the layout data belongs to it.
    unsafe {
        let source = TISCopyCurrentKeyboardLayoutInputSource();
        if source.is_null() {
            return keys;
        }
        let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
        if !data.is_null() {
            let layout = CFDataGetBytePtr(data).cast::<c_void>();
            let keyboard = u32::from(LMGetKbdType());
            for shift in [false, true] {
                for code in 0..KEY_CODES {
                    let mut dead = 0u32;
                    let mut length = 0usize;
                    let mut text = [0u16; 4];
                    let state = if shift { SHIFT_STATE } else { 0 };
                    let status = UCKeyTranslate(
                        layout,
                        code,
                        ACTION_DISPLAY,
                        state,
                        keyboard,
                        NO_DEAD_KEYS,
                        &mut dead,
                        text.len(),
                        &mut length,
                        text.as_mut_ptr(),
                    );
                    if status != 0 || length != 1 {
                        continue;
                    }
                    if let Some(Ok(character)) = char::decode_utf16(text[..1].iter().copied()).next()
                        && !character.is_control()
                    {
                        keys.entry(character).or_insert(LayoutKey { code, shift });
                    }
                }
            }
        }
        CFRelease(source);
    }
    keys
}
