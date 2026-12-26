//! From the key codes of the shared keyboard rules (the scan codes of a PC keyboard) to X11.
use codebot_screen_windows::keys::Key;

/// The keysym of a key that does a thing of its own, so that its keycode is looked up in the map of the display.
/// `None`: a key that types a character; its keycode follows from its place (`scan + 8`).
pub(crate) fn keysym_of(key: Key) -> Option<u32> {
    Some(match (key.scan, key.extended) {
        (0x01, false) => 0xFF1B,
        (0x0E, false) => 0xFF08,
        (0x0F, false) => 0xFF09,
        (0x1C, false) => 0xFF0D,
        (0x1C, true) => 0xFF8D,
        (0x1D, false) => 0xFFE3,
        (0x1D, true) => 0xFFE4,
        (0x2A, false) => 0xFFE1,
        (0x36, false) => 0xFFE2,
        (0x35, true) => 0xFFAF,
        (0x37, true) => 0xFF61,
        (0x38, false) => 0xFFE9,
        (0x38, true) => 0xFFEA,
        (0x39, false) => 0x20,
        (0x3A, false) => 0xFFE5,
        (scan @ 0x3B..=0x44, false) => 0xFFBE + u32::from(scan - 0x3B),
        (0x57, false) => 0xFFC8,
        (0x58, false) => 0xFFC9,
        (0x47, true) => 0xFF50,
        (0x48, true) => 0xFF52,
        (0x49, true) => 0xFF55,
        (0x4B, true) => 0xFF51,
        (0x4D, true) => 0xFF53,
        (0x4F, true) => 0xFF57,
        (0x50, true) => 0xFF54,
        (0x51, true) => 0xFF56,
        (0x52, true) => 0xFF63,
        (0x53, true) => 0xFFFF,
        (0x5B, true) => 0xFFEB,
        (0x5C, true) => 0xFFEC,
        (0x5D, true) => 0xFF67,
        _ => return None,
    })
}

/// The keysym of a character (X11 protocol, appendix A).
pub(crate) fn keysym_of_character(character: char) -> u32 {
    match character {
        '\n' | '\r' => 0xFF0D,
        '\t' => 0xFF09,
        ' '..='~' | '\u{a0}'..='\u{ff}' => u32::from(character),
        other => 0x0100_0000 | u32::from(other),
    }
}

#[cfg(test)]
mod tests {
    use codebot_screen_windows::keys::of_code;

    use super::*;

    #[test]
    fn keys_with_a_task_are_named_and_letters_go_by_place() {
        assert_eq!(of_code("ArrowUp").and_then(keysym_of), Some(0xFF52));
        assert_eq!(of_code("Enter").and_then(keysym_of), Some(0xFF0D));
        assert_eq!(of_code("F5").and_then(keysym_of), Some(0xFFC2));
        assert_eq!(of_code("KeyA").and_then(keysym_of), None);
        assert_eq!(keysym_of_character('a'), 0x61);
        assert_eq!(keysym_of_character('€'), 0x0100_20AC);
    }
}
