#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub scan: u16,
    pub extended: bool,
    pub virtual_key: u16,
}

pub const fn plain(scan: u16) -> Key {
    Key { scan, extended: false, virtual_key: 0 }
}

pub const fn extended(scan: u16) -> Key {
    Key { scan, extended: true, virtual_key: 0 }
}

const fn by_virtual_key(virtual_key: u16) -> Key {
    Key { scan: 0, extended: false, virtual_key }
}

pub const SHIFT_LEFT: Key = plain(0x2A);
pub const SHIFT_RIGHT: Key = plain(0x36);
pub const CONTROL_LEFT: Key = plain(0x1D);
pub const CONTROL_RIGHT: Key = extended(0x1D);
pub const ALT_LEFT: Key = plain(0x38);
pub const ALT_RIGHT: Key = extended(0x38);
pub const WINDOWS_LEFT: Key = extended(0x5B);
pub const WINDOWS_RIGHT: Key = extended(0x5C);
pub const ENTER: Key = plain(0x1C);
pub const TAB: Key = plain(0x0F);
pub const SPACE: Key = plain(0x39);

const LETTERS: [u16; 26] = [
    0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F, 0x14,
    0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
];

const DIGITS: [u16; 10] = [0x0B, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A];

const NAMED: &[(&str, Key)] = &[
    ("Escape", plain(0x01)),
    ("Minus", plain(0x0C)),
    ("Equal", plain(0x0D)),
    ("Backspace", plain(0x0E)),
    ("Tab", TAB),
    ("BracketLeft", plain(0x1A)),
    ("BracketRight", plain(0x1B)),
    ("Enter", ENTER),
    ("ControlLeft", CONTROL_LEFT),
    ("Semicolon", plain(0x27)),
    ("Quote", plain(0x28)),
    ("Backquote", plain(0x29)),
    ("ShiftLeft", SHIFT_LEFT),
    ("Backslash", plain(0x2B)),
    ("Comma", plain(0x33)),
    ("Period", plain(0x34)),
    ("Slash", plain(0x35)),
    ("ShiftRight", SHIFT_RIGHT),
    ("NumpadMultiply", plain(0x37)),
    ("AltLeft", ALT_LEFT),
    ("Space", SPACE),
    ("CapsLock", plain(0x3A)),
    ("F1", plain(0x3B)),
    ("F2", plain(0x3C)),
    ("F3", plain(0x3D)),
    ("F4", plain(0x3E)),
    ("F5", plain(0x3F)),
    ("F6", plain(0x40)),
    ("F7", plain(0x41)),
    ("F8", plain(0x42)),
    ("F9", plain(0x43)),
    ("F10", plain(0x44)),
    ("Pause", by_virtual_key(0x13)),
    ("NumLock", plain(0x45)),
    ("ScrollLock", plain(0x46)),
    ("Numpad7", plain(0x47)),
    ("Numpad8", plain(0x48)),
    ("Numpad9", plain(0x49)),
    ("NumpadSubtract", plain(0x4A)),
    ("Numpad4", plain(0x4B)),
    ("Numpad5", plain(0x4C)),
    ("Numpad6", plain(0x4D)),
    ("NumpadAdd", plain(0x4E)),
    ("Numpad1", plain(0x4F)),
    ("Numpad2", plain(0x50)),
    ("Numpad3", plain(0x51)),
    ("Numpad0", plain(0x52)),
    ("NumpadDecimal", plain(0x53)),
    ("IntlBackslash", plain(0x56)),
    ("F11", plain(0x57)),
    ("F12", plain(0x58)),
    ("NumpadEqual", plain(0x59)),
    ("F13", plain(0x64)),
    ("F14", plain(0x65)),
    ("F15", plain(0x66)),
    ("F16", plain(0x67)),
    ("F17", plain(0x68)),
    ("F18", plain(0x69)),
    ("F19", plain(0x6A)),
    ("F20", plain(0x6B)),
    ("F21", plain(0x6C)),
    ("F22", plain(0x6D)),
    ("F23", plain(0x6E)),
    ("F24", plain(0x76)),
    ("KanaMode", plain(0x70)),
    ("Lang2", plain(0x71)),
    ("Lang1", plain(0x72)),
    ("IntlRo", plain(0x73)),
    ("Convert", plain(0x79)),
    ("NonConvert", plain(0x7B)),
    ("IntlYen", plain(0x7D)),
    ("NumpadComma", plain(0x7E)),
    ("NumpadEnter", extended(0x1C)),
    ("ControlRight", CONTROL_RIGHT),
    ("NumpadDivide", extended(0x35)),
    ("PrintScreen", extended(0x37)),
    ("AltRight", ALT_RIGHT),
    ("Home", extended(0x47)),
    ("ArrowUp", extended(0x48)),
    ("PageUp", extended(0x49)),
    ("ArrowLeft", extended(0x4B)),
    ("ArrowRight", extended(0x4D)),
    ("End", extended(0x4F)),
    ("ArrowDown", extended(0x50)),
    ("PageDown", extended(0x51)),
    ("Insert", extended(0x52)),
    ("Help", extended(0x52)),
    ("Delete", extended(0x53)),
    ("MetaLeft", WINDOWS_LEFT),
    ("OSLeft", WINDOWS_LEFT),
    ("MetaRight", WINDOWS_RIGHT),
    ("OSRight", WINDOWS_RIGHT),
    ("ContextMenu", extended(0x5D)),
    ("MediaTrackPrevious", extended(0x10)),
    ("MediaTrackNext", extended(0x19)),
    ("AudioVolumeMute", extended(0x20)),
    ("MediaPlayPause", extended(0x22)),
    ("MediaStop", extended(0x24)),
    ("AudioVolumeDown", extended(0x2E)),
    ("AudioVolumeUp", extended(0x30)),
    ("BrowserHome", extended(0x32)),
    ("BrowserSearch", extended(0x65)),
    ("BrowserFavorites", extended(0x66)),
    ("BrowserRefresh", extended(0x67)),
    ("BrowserStop", extended(0x68)),
    ("BrowserForward", extended(0x69)),
    ("BrowserBack", extended(0x6A)),
    ("LaunchApp1", extended(0x6B)),
    ("LaunchMail", extended(0x6C)),
    ("MediaSelect", extended(0x6D)),
];

pub fn of_code(code: &str) -> Option<Key> {
    if let Some(letter) = code.strip_prefix("Key").filter(|rest| rest.len() == 1) {
        let index = letter.as_bytes()[0].checked_sub(b'A')?;
        return LETTERS.get(usize::from(index)).copied().map(plain);
    }
    if let Some(digit) = code.strip_prefix("Digit").filter(|rest| rest.len() == 1) {
        let index = digit.as_bytes()[0].checked_sub(b'0')?;
        return DIGITS.get(usize::from(index)).copied().map(plain);
    }
    NAMED.iter().find(|(name, _)| *name == code).map(|(_, key)| *key)
}

pub fn of_key(key: &str) -> Option<Key> {
    let mut chars = key.chars();
    if let (Some(single), None) = (chars.next(), chars.next()) {
        if single.is_ascii_alphabetic() {
            return of_code(&format!("Key{}", single.to_ascii_uppercase()));
        }
        if single.is_ascii_digit() {
            return of_code(&format!("Digit{single}"));
        }
        return (single == ' ').then_some(SPACE);
    }
    match key {
        "Shift" => Some(SHIFT_LEFT),
        "Control" => Some(CONTROL_LEFT),
        "Alt" => Some(ALT_LEFT),
        "AltGraph" => Some(ALT_RIGHT),
        "Meta" | "OS" => Some(WINDOWS_LEFT),
        "Clear" => of_code("NumLock"),
        _ => of_code(key),
    }
}

pub fn us_character(code: &str) -> Option<char> {
    if let Some(letter) = code.strip_prefix("Key").filter(|rest| rest.len() == 1) {
        return letter.chars().next().map(|letter| letter.to_ascii_lowercase());
    }
    if let Some(digit) = code.strip_prefix("Digit").filter(|rest| rest.len() == 1) {
        return digit.chars().next();
    }
    Some(match code {
        "Minus" => '-',
        "Equal" => '=',
        "BracketLeft" => '[',
        "BracketRight" => ']',
        "Backslash" => '\\',
        "Semicolon" => ';',
        "Quote" => '\'',
        "Backquote" => '`',
        "Comma" => ',',
        "Period" => '.',
        "Slash" => '/',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_code_has_one_scan_code() {
        assert_eq!(of_code("KeyA"), Some(plain(0x1E)));
        assert_eq!(of_code("KeyZ"), Some(plain(0x2C)));
        assert_eq!(of_code("Digit0"), Some(plain(0x0B)));
        assert_eq!(of_code("Digit1"), Some(plain(0x02)));
        assert_eq!(of_code("ArrowLeft"), Some(extended(0x4B)));
        assert_eq!(of_code("Numpad4"), Some(plain(0x4B)));
        assert_eq!(of_code("NumpadEnter"), Some(extended(0x1C)));
        assert_eq!(of_code("Delete"), Some(extended(0x53)));
        assert_eq!(of_code("Insert"), Some(extended(0x52)));
        assert_eq!(of_code("PrintScreen"), Some(extended(0x37)));
        assert_eq!(of_code("F12"), Some(plain(0x58)));
        assert_eq!(of_code("F24"), Some(plain(0x76)));
        assert_eq!(of_code("ContextMenu"), Some(extended(0x5D)));
        assert_eq!(of_code("Pause").map(|key| key.virtual_key), Some(0x13));
        assert_eq!(of_code("Keyboard"), None);
        assert_eq!(of_code(""), None);
    }

    #[test]
    fn the_letter_and_digit_keys_have_26_and_10_different_scan_codes() {
        let mut seen = std::collections::HashSet::new();
        for letter in 'A'..='Z' {
            assert!(seen.insert(of_code(&format!("Key{letter}")).expect("a letter key")));
        }
        for digit in 0..10 {
            assert!(seen.insert(of_code(&format!("Digit{digit}")).expect("a digit key")));
        }
        assert_eq!(seen.len(), 36);
    }

    #[test]
    fn a_key_name_gives_a_key_when_the_code_is_missing() {
        assert_eq!(of_key("c"), of_code("KeyC"));
        assert_eq!(of_key("7"), of_code("Digit7"));
        assert_eq!(of_key("Enter"), Some(ENTER));
        assert_eq!(of_key("Meta"), Some(WINDOWS_LEFT));
        assert_eq!(of_key("é"), None);
    }
}
