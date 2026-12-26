//! The viewer's pointer and keys as events on this Mac, with what stays held between them. The login window helper uses
//! this file too.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use codebot_host::remote_screen::play::{Button, Buttons, Carry, Pinch, Track};
use serde_json::Value;

use super::{input, keyboard};

/// A rectangle of the desk in points: left, top, width, height.
pub type Area = (f64, f64, f64, f64);

#[derive(Default)]
pub struct Hands {
    buttons: Mutex<Buttons>,
    track: Mutex<Track>,
    wheel: Mutex<Carry>,
    pinch: Mutex<Pinch>,
    /// The Mac key and flags of each viewer key that is down (`code`), for its release.
    keys: Mutex<HashMap<String, (u16, u64)>>,
}

impl Hands {
    /// A key of the viewer: a character as this Mac's layout types it, a shortcut by its letter, other keys by place.
    pub fn key(
        &self,
        down: bool,
        key: &str,
        code: &str,
        modifiers: u64,
        layout: &HashMap<char, keyboard::LayoutKey>,
    ) {
        // The modifier keys only change the flags of the other events.
        if matches!(
            key,
            "Shift" | "Control" | "Alt" | "Meta" | "AltGraph" | "OS"
        ) {
            return;
        }
        let flags = input::flags(modifiers);
        if !down
            && let Some((keycode, held)) = self
                .keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(code)
        {
            input::key(keycode, false, held);
            return;
        }
        let mut chars = key.chars();
        let single = match (chars.next(), chars.next()) {
            (Some(character), None) if !character.is_control() => Some(character),
            _ => None,
        };
        let command = modifiers & 6 != 0;
        let alt_graph = modifiers & 3 == 3;
        let press = |keycode: u16, flags: u64| {
            if down {
                self.keys
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(code.to_string(), (keycode, flags));
            }
            input::key(keycode, down, flags);
        };
        match single {
            Some(' ') => press(49, flags),
            Some(character) if !command || alt_graph => match layout.get(&character) {
                Some(place) => press(place.code, if place.shift { input::flags(8) } else { 0 }),
                None if down => input::type_text(key),
                None => {}
            },
            Some(character) => {
                let lower = character.to_lowercase().next().unwrap_or(character);
                let found = layout.get(&lower).map(|place| place.code);
                if let Some(keycode) = found
                    .or_else(|| input::key_code(code))
                    .or_else(|| input::key_code_of_key(key))
                {
                    press(keycode, flags);
                }
            }
            None => {
                if let Some(keycode) = input::key_code(code).or_else(|| input::key_code_of_key(key))
                {
                    press(keycode, flags);
                }
            }
        }
    }

    /// A `pointer` input on the display at `bounds`; `desk` is the area of all displays.
    pub fn pointer(&self, bounds: Area, desk: Area, value: &Value, flags: u64) {
        let number = |name: &str| value.get(name).and_then(Value::as_f64).unwrap_or(0.0);
        let action = value
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut buttons = self.buttons.lock().unwrap_or_else(PoisonError::into_inner);
        let mut track = self.track.lock().unwrap_or_else(PoisonError::into_inner);
        let glide = |held: Option<Button>, x: f64, y: f64, delta: (i32, i32)| match held {
            Some(held) => input::mouse(input::Mouse::Drag, held, x, y, 1, flags, delta),
            None => input::mouse(input::Mouse::Move, Button::Left, x, y, 1, flags, delta),
        };
        if action == "moveBy" {
            let ((x, y), delta) = track.move_by(number("deltaX"), number("deltaY"), desk);
            glide(buttons.drag(), x, y, delta);
            return;
        }
        let (left, top, width, height) = bounds;
        let x = left + number("x").clamp(0.0, 1.0) * (width - 1.0).max(0.0);
        let y = top + number("y").clamp(0.0, 1.0) * (height - 1.0).max(0.0);
        let button = value
            .get("button")
            .and_then(Value::as_str)
            .and_then(Button::of)
            .unwrap_or(Button::Left);
        let clicks = value.get("clickCount").and_then(Value::as_i64).unwrap_or(1);
        let delta = track.move_to(x, y);
        match action {
            "down" => {
                buttons.press(button);
                input::mouse(input::Mouse::Down, button, x, y, clicks, flags, (0, 0));
            }
            "up" => {
                buttons.release(button);
                input::mouse(input::Mouse::Up, button, x, y, clicks, flags, (0, 0));
            }
            "move" => glide(buttons.drag(), x, y, delta),
            "wheel" => {
                glide(buttons.drag(), x, y, delta);
                let steps = (number("stepX") as i32, number("stepY") as i32);
                if steps != (0, 0) {
                    self.wheel
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clear();
                    input::scroll(input::LINES, steps.0, steps.1, flags);
                } else {
                    let (pixels_x, pixels_y) = self
                        .wheel
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take(number("deltaX"), number("deltaY"));
                    if (pixels_x, pixels_y) != (0, 0) {
                        input::scroll(input::PIXELS, pixels_x, pixels_y, flags);
                    }
                }
            }
            "pinch" => {
                let phase = value
                    .get("phase")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let scale = value.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
                for step in self
                    .pinch
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .step(phase, scale)
                {
                    input::magnify(step, x, y);
                }
            }
            _ => {}
        }
    }

    /// Lets go of every key and button that is down.
    pub fn release(&self) {
        let (x, y) = self
            .track
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .at()
            .unwrap_or((0.0, 0.0));
        if let Some(end) = self
            .pinch
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .end()
        {
            input::magnify(end, x, y);
        }
        self.wheel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let buttons = self
            .buttons
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .release_all();
        for button in buttons {
            input::mouse(input::Mouse::Up, button, x, y, 1, 0, (0, 0));
        }
        let keys: Vec<(u16, u64)> = self
            .keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|(_, held)| held)
            .collect();
        for (keycode, flags) in keys {
            input::key(keycode, false, flags);
        }
    }
}
