use std::collections::HashMap;

use crate::keys::{self, Key};

pub const ALT: u64 = 1;
pub const CONTROL: u64 = 2;
pub const META: u64 = 4;
pub const SHIFT: u64 = 8;

const TYPED_WITH_ALT: &str = "€£";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stroke {
    Key { key: Key, down: bool },
    Unit { unit: u16, down: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutKey {
    pub key: Key,
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
}

pub trait Layout {
    fn key_of(&self, character: char) -> Option<LayoutKey>;
    fn caps_lock(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modifier {
    Shift,
    Control,
    Alt,
    Windows,
}

impl Modifier {
    fn default_key(self) -> Key {
        match self {
            Self::Shift => keys::SHIFT_LEFT,
            Self::Control => keys::CONTROL_LEFT,
            Self::Alt => keys::ALT_LEFT,
            Self::Windows => keys::WINDOWS_RIGHT,
        }
    }
}

fn modifier_of(code: &str, key: &str) -> Option<(Modifier, Key)> {
    Some(match code {
        "ShiftLeft" => (Modifier::Shift, keys::SHIFT_LEFT),
        "ShiftRight" => (Modifier::Shift, keys::SHIFT_RIGHT),
        "ControlLeft" => (Modifier::Control, keys::CONTROL_LEFT),
        "ControlRight" => (Modifier::Control, keys::CONTROL_RIGHT),
        "AltLeft" => (Modifier::Alt, keys::ALT_LEFT),
        "AltRight" => (Modifier::Alt, keys::ALT_RIGHT),
        "MetaLeft" | "OSLeft" => (Modifier::Control, keys::CONTROL_LEFT),
        "MetaRight" | "OSRight" => (Modifier::Windows, keys::WINDOWS_RIGHT),
        _ => match key {
            "Shift" => (Modifier::Shift, keys::SHIFT_LEFT),
            "Control" => (Modifier::Control, keys::CONTROL_LEFT),
            "Alt" => (Modifier::Alt, keys::ALT_LEFT),
            "AltGraph" => (Modifier::Alt, keys::ALT_RIGHT),
            "Meta" | "OS" => (Modifier::Control, keys::CONTROL_LEFT),
            _ => return None,
        },
    })
}

fn single_character(key: &str) -> Option<char> {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(character), None) if !character.is_control() && character != ' ' => Some(character),
        _ => None,
    }
}

fn typed_as_character(character: char, code: &str, modifiers: u64) -> bool {
    let alt_graph = modifiers & (ALT | CONTROL) == (ALT | CONTROL) && modifiers & META == 0;
    if alt_graph {
        return true;
    }
    if modifiers & (CONTROL | META) != 0 {
        return false;
    }
    if modifiers & ALT != 0 {
        if TYPED_WITH_ALT.contains(character) {
            return true;
        }
        return character.is_ascii() && keys::us_character(code) != Some(character.to_ascii_lowercase());
    }
    true
}

#[derive(Default)]
pub struct Keyboard {
    held: HashMap<String, Key>,
    viewer: HashMap<String, Modifier>,
    host: Vec<(Modifier, Key)>,
    alt_used: bool,
}

impl Keyboard {
    fn viewer_holds(&self, modifier: Modifier) -> bool {
        self.viewer.values().any(|held| *held == modifier)
    }

    fn host_holds(&self, modifier: Modifier) -> bool {
        self.host.iter().any(|(held, _)| *held == modifier)
    }

    fn press_modifier(&mut self, modifier: Modifier, key: Key, out: &mut Vec<Stroke>) {
        if !self.host.contains(&(modifier, key)) {
            self.host.push((modifier, key));
            out.push(Stroke::Key { key, down: true });
        }
    }

    fn release_modifier(&mut self, modifier: Modifier, out: &mut Vec<Stroke>) {
        let mut kept = Vec::with_capacity(self.host.len());
        for (held, key) in std::mem::take(&mut self.host) {
            if held == modifier {
                out.push(Stroke::Key { key, down: false });
            } else {
                kept.push((held, key));
            }
        }
        self.host = kept;
    }

    fn reconcile(&mut self, modifiers: u64, character: bool, out: &mut Vec<Stroke>) {
        let command = modifiers & META != 0 && !self.viewer_holds(Modifier::Windows);
        let wanted = [
            (Modifier::Shift, modifiers & SHIFT != 0, modifiers & SHIFT != 0),
            (Modifier::Control, !character && (modifiers & CONTROL != 0 || command), modifiers & CONTROL != 0 || command),
            (Modifier::Alt, !character && modifiers & ALT != 0, modifiers & ALT != 0),
        ];
        for (modifier, want, in_flags) in wanted {
            if want {
                if !self.host_holds(modifier) {
                    self.press_modifier(modifier, modifier.default_key(), out);
                }
            } else {
                self.release_modifier(modifier, out);
                if !in_flags {
                    self.viewer.retain(|_, held| *held != modifier);
                }
            }
        }
        if modifiers & ALT != 0 {
            self.alt_used = true;
        }
        if modifiers & META == 0 && self.host_holds(Modifier::Windows) {
            self.release_modifier(Modifier::Windows, out);
            self.viewer.retain(|_, held| *held != Modifier::Windows);
        }
    }

    fn settle(&mut self, out: &mut Vec<Stroke>) {
        for modifier in [Modifier::Shift, Modifier::Control, Modifier::Alt] {
            if self.host_holds(modifier) && !self.viewer_holds(modifier) {
                self.release_modifier(modifier, out);
            }
        }
    }

    fn modifier_key(&mut self, down: bool, id: &str, modifier: Modifier, key: Key, out: &mut Vec<Stroke>) {
        if down {
            let first = !self.viewer_holds(modifier);
            self.viewer.insert(id.to_string(), modifier);
            match modifier {
                Modifier::Alt => {
                    if first {
                        self.alt_used = false;
                    }
                }
                _ => self.press_modifier(modifier, key, out),
            }
            return;
        }
        if self.viewer.remove(id).is_none() {
            return;
        }
        match modifier {
            Modifier::Alt => {
                if self.viewer_holds(Modifier::Alt) {
                    return;
                }
                if self.host_holds(Modifier::Alt) {
                    self.release_modifier(Modifier::Alt, out);
                } else if !self.alt_used {
                    out.push(Stroke::Key { key, down: true });
                    out.push(Stroke::Key { key, down: false });
                }
            }
            _ => {
                if let Some(index) = self.host.iter().position(|held| *held == (modifier, key)) {
                    self.host.remove(index);
                    out.push(Stroke::Key { key, down: false });
                }
                if !self.viewer_holds(modifier) {
                    self.release_modifier(modifier, out);
                }
            }
        }
    }

    fn press(&mut self, id: &str, key: Key, out: &mut Vec<Stroke>) {
        if let Some(old) = self.held.insert(id.to_string(), key)
            && old != key
        {
            out.push(Stroke::Key { key: old, down: false });
        }
        out.push(Stroke::Key { key, down: true });
    }

    pub fn key(&mut self, down: bool, key: &str, code: &str, modifiers: u64, layout: &dyn Layout) -> Vec<Stroke> {
        let mut out = Vec::new();
        let id = if code.is_empty() { key } else { code };
        if id.is_empty() {
            return out;
        }
        if let Some((modifier, host_key)) = modifier_of(code, key) {
            self.modifier_key(down, id, modifier, host_key, &mut out);
            return out;
        }
        if !down {
            if let Some(held) = self.held.remove(id) {
                out.push(Stroke::Key { key: held, down: false });
            }
            self.settle(&mut out);
            return out;
        }
        let single = single_character(key);
        if let Some(character) = single.filter(|character| typed_as_character(*character, code, modifiers)) {
            self.reconcile(modifiers, true, &mut out);
            let shift = self.host_holds(Modifier::Shift);
            let caps = character.is_alphabetic() && layout.caps_lock();
            match layout.key_of(character) {
                Some(place) if !place.control && !place.alt && place.shift == shift && !caps => self.press(id, place.key, &mut out),
                _ => type_character(character, &mut out),
            }
            return out;
        }
        self.reconcile(modifiers, false, &mut out);
        let by_letter = single
            .filter(|_| modifiers & ALT == 0)
            .and_then(|character| layout.key_of(character.to_lowercase().next().unwrap_or(character)))
            .filter(|place| !(place.control && place.alt))
            .map(|place| place.key);
        if let Some(found) = by_letter.or_else(|| keys::of_code(code)).or_else(|| keys::of_key(key)) {
            self.press(id, found, &mut out);
        }
        out
    }

    pub fn pointer(&mut self, modifiers: u64) -> Vec<Stroke> {
        let mut out = Vec::new();
        self.reconcile(modifiers, false, &mut out);
        out
    }

    pub fn release_all(&mut self) -> Vec<Stroke> {
        let mut out: Vec<Stroke> = self.held.drain().map(|(_, key)| Stroke::Key { key, down: false }).collect();
        out.extend(self.host.drain(..).rev().map(|(_, key)| Stroke::Key { key, down: false }));
        self.viewer.clear();
        self.alt_used = false;
        out
    }

    pub fn is_idle(&self) -> bool {
        self.held.is_empty() && self.host.is_empty()
    }
}

fn type_character(character: char, out: &mut Vec<Stroke>) {
    let mut units = [0u16; 2];
    for unit in character.encode_utf16(&mut units) {
        out.push(Stroke::Unit { unit: *unit, down: true });
        out.push(Stroke::Unit { unit: *unit, down: false });
    }
}

pub fn text(text: &str) -> Vec<Stroke> {
    let mut out = Vec::new();
    for character in text.chars() {
        match character {
            '\r' => {}
            '\n' => out.extend([Stroke::Key { key: keys::ENTER, down: true }, Stroke::Key { key: keys::ENTER, down: false }]),
            '\t' => out.extend([Stroke::Key { key: keys::TAB, down: true }, Stroke::Key { key: keys::TAB, down: false }]),
            other => type_character(other, &mut out),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Us {
        caps: bool,
    }

    impl Layout for Us {
        fn key_of(&self, character: char) -> Option<LayoutKey> {
            let place = |key: Key, shift: bool| Some(LayoutKey { key, shift, control: false, alt: false });
            if character.is_ascii_alphabetic() {
                return place(keys::of_code(&format!("Key{}", character.to_ascii_uppercase()))?, character.is_ascii_uppercase());
            }
            if character.is_ascii_digit() {
                return place(keys::of_code(&format!("Digit{character}"))?, false);
            }
            match character {
                '/' => place(keys::of_code("Slash")?, false),
                '?' => place(keys::of_code("Slash")?, true),
                '@' => place(keys::of_code("Digit2")?, true),
                _ => None,
            }
        }

        fn caps_lock(&self) -> bool {
            self.caps
        }
    }

    const US: Us = Us { caps: false };

    fn down(key: Key) -> Stroke {
        Stroke::Key { key, down: true }
    }

    fn up(key: Key) -> Stroke {
        Stroke::Key { key, down: false }
    }

    fn code(name: &str) -> Key {
        keys::of_code(name).expect("a key")
    }

    #[test]
    fn a_letter_is_a_real_key_press_and_release() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(true, "s", "KeyS", 0, &US), vec![down(code("KeyS"))]);
        assert_eq!(keyboard.key(true, "s", "KeyS", 0, &US), vec![down(code("KeyS"))], "a repeat presses again");
        assert_eq!(keyboard.key(false, "s", "KeyS", 0, &US), vec![up(code("KeyS"))]);
        assert!(keyboard.is_idle());
    }

    #[test]
    fn shift_and_control_are_real_key_presses() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(true, "Shift", "ShiftLeft", SHIFT, &US), vec![down(keys::SHIFT_LEFT)]);
        assert_eq!(keyboard.key(true, "A", "KeyA", SHIFT, &US), vec![down(code("KeyA"))]);
        assert_eq!(keyboard.key(false, "A", "KeyA", SHIFT, &US), vec![up(code("KeyA"))]);
        assert_eq!(keyboard.key(false, "Shift", "ShiftLeft", 0, &US), vec![up(keys::SHIFT_LEFT)]);
        assert_eq!(keyboard.key(true, "Control", "ControlRight", CONTROL, &US), vec![down(keys::CONTROL_RIGHT)]);
        assert_eq!(keyboard.pointer(CONTROL), vec![], "a drag with Control held needs no new key");
        assert_eq!(keyboard.key(false, "Control", "ControlRight", 0, &US), vec![up(keys::CONTROL_RIGHT)]);
        assert!(keyboard.is_idle());
    }

    #[test]
    fn the_left_command_key_of_a_mac_is_control() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(true, "Meta", "MetaLeft", META, &US), vec![down(keys::CONTROL_LEFT)]);
        assert_eq!(keyboard.key(true, "c", "KeyC", META, &US), vec![down(code("KeyC"))]);
        assert_eq!(keyboard.key(false, "c", "KeyC", META, &US), vec![up(code("KeyC"))]);
        assert_eq!(keyboard.key(false, "Meta", "MetaLeft", 0, &US), vec![up(keys::CONTROL_LEFT)]);
        assert!(keyboard.is_idle());
    }

    #[test]
    fn the_right_command_key_is_the_windows_key() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(true, "Meta", "MetaRight", META, &US), vec![down(keys::WINDOWS_RIGHT)]);
        assert_eq!(keyboard.key(true, "e", "KeyE", META, &US), vec![down(code("KeyE"))]);
        assert_eq!(keyboard.key(false, "e", "KeyE", META, &US), vec![up(code("KeyE"))]);
        assert_eq!(keyboard.key(false, "Meta", "MetaRight", 0, &US), vec![up(keys::WINDOWS_RIGHT)]);
        assert!(keyboard.is_idle());
    }

    #[test]
    fn the_paste_of_the_host_presses_control_v_and_lets_go_of_control() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(true, "v", "KeyV", META, &US), vec![down(keys::CONTROL_LEFT), down(code("KeyV"))]);
        assert_eq!(keyboard.key(false, "v", "KeyV", META, &US), vec![up(code("KeyV")), up(keys::CONTROL_LEFT)]);
        assert!(keyboard.is_idle());
    }

    #[test]
    fn alt_is_pressed_when_it_is_used_and_tapped_when_it_is_not() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(true, "Alt", "AltLeft", ALT, &US), vec![]);
        assert_eq!(keyboard.key(false, "Alt", "AltLeft", 0, &US), vec![down(keys::ALT_LEFT), up(keys::ALT_LEFT)]);
        assert_eq!(keyboard.key(true, "Alt", "AltLeft", ALT, &US), vec![]);
        assert_eq!(keyboard.pointer(ALT), vec![down(keys::ALT_LEFT)], "Alt with a drag");
        assert_eq!(keyboard.key(false, "Alt", "AltLeft", 0, &US), vec![up(keys::ALT_LEFT)]);
        assert_eq!(keyboard.key(true, "Alt", "AltLeft", ALT, &US), vec![]);
        assert_eq!(keyboard.key(true, "F4", "F4", ALT, &US), vec![down(keys::ALT_LEFT), down(code("F4"))]);
        assert_eq!(keyboard.key(false, "F4", "F4", ALT, &US), vec![up(code("F4"))]);
        assert_eq!(keyboard.key(false, "Alt", "AltLeft", 0, &US), vec![up(keys::ALT_LEFT)]);
        assert!(keyboard.is_idle());
    }

    #[test]
    fn the_option_key_of_a_mac_types_a_character_or_is_alt() {
        let mut keyboard = Keyboard::default();
        keyboard.key(true, "Alt", "AltLeft", ALT, &US);
        assert_eq!(keyboard.key(true, "@", "KeyL", ALT, &US), vec![Stroke::Unit { unit: 0x40, down: true }, Stroke::Unit { unit: 0x40, down: false }]);
        assert_eq!(keyboard.key(false, "@", "KeyL", ALT, &US), vec![]);
        assert_eq!(keyboard.key(false, "Alt", "AltLeft", 0, &US), vec![], "no Alt tap after a typed character");
        keyboard.key(true, "Alt", "AltLeft", ALT, &US);
        assert_eq!(keyboard.key(true, "¬", "KeyL", ALT, &US), vec![down(keys::ALT_LEFT), down(code("KeyL"))]);
        assert_eq!(keyboard.key(false, "¬", "KeyL", ALT, &US), vec![up(code("KeyL"))]);
        assert_eq!(keyboard.key(false, "Alt", "AltLeft", 0, &US), vec![up(keys::ALT_LEFT)]);
        assert!(keyboard.is_idle());
    }

    #[test]
    fn a_character_of_another_layout_is_typed_as_text() {
        let mut keyboard = Keyboard::default();
        keyboard.key(true, "Shift", "ShiftLeft", SHIFT, &US);
        let typed = keyboard.key(true, "/", "Digit7", SHIFT, &US);
        assert_eq!(typed, vec![Stroke::Unit { unit: 0x2F, down: true }, Stroke::Unit { unit: 0x2F, down: false }]);
        assert_eq!(keyboard.key(false, "/", "Digit7", SHIFT, &US), vec![]);
        assert_eq!(keyboard.key(true, "é", "KeyE", SHIFT, &US).len(), 2);
        assert_eq!(keyboard.key(true, "A", "KeyA", 0, &Us { caps: true }).len(), 3, "Shift is let go, then the letter is typed as text");
    }

    #[test]
    fn alt_graph_types_the_character_without_control_and_alt() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(true, "Control", "ControlLeft", CONTROL, &US), vec![down(keys::CONTROL_LEFT)]);
        assert_eq!(keyboard.key(true, "AltGraph", "AltRight", CONTROL | ALT, &US), vec![]);
        let typed = keyboard.key(true, "€", "KeyE", CONTROL | ALT, &US);
        assert_eq!(typed[0], up(keys::CONTROL_LEFT));
        assert_eq!(typed.len(), 3);
    }

    #[test]
    fn a_shortcut_uses_the_key_of_its_letter_on_the_layout_of_the_host() {
        let mut keyboard = Keyboard::default();
        keyboard.key(true, "Control", "ControlLeft", CONTROL, &US);
        assert_eq!(keyboard.key(true, "z", "KeyY", CONTROL, &US), vec![down(code("KeyZ"))]);
    }

    #[test]
    fn a_lost_key_release_does_not_leave_a_modifier_down() {
        let mut keyboard = Keyboard::default();
        keyboard.key(true, "Shift", "ShiftLeft", SHIFT, &US);
        assert_eq!(keyboard.pointer(0), vec![up(keys::SHIFT_LEFT)]);
        assert!(keyboard.is_idle());
    }

    #[test]
    fn a_drop_lets_go_of_each_key() {
        let mut keyboard = Keyboard::default();
        keyboard.key(true, "Control", "ControlLeft", CONTROL, &US);
        keyboard.key(true, "Meta", "MetaRight", CONTROL | META, &US);
        keyboard.key(true, "a", "KeyA", CONTROL | META, &US);
        let released = keyboard.release_all();
        assert_eq!(released.len(), 3);
        assert!(released.iter().all(|stroke| matches!(stroke, Stroke::Key { down: false, .. })));
        assert!(keyboard.is_idle());
        assert_eq!(keyboard.release_all(), vec![]);
    }

    #[test]
    fn text_is_typed_as_units_with_real_enter_and_tab_keys() {
        let strokes = text("a\r\n\t😀");
        assert_eq!(strokes.len(), 2 + 2 + 2 + 4);
        assert_eq!(strokes[2], down(keys::ENTER));
        assert_eq!(strokes[4], down(keys::TAB));
    }
}
