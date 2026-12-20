use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MapVirtualKeyW, SendInput,
    GetAsyncKeyState, VIRTUAL_KEY,
};

use super::displays::desk;
use super::layout::HostLayout;
use crate::event::Event;
use crate::keyboard::{self, Keyboard, Stroke};
use crate::mouse::{Button, Buttons, Rect, Wheel, absolute, pixel};

const WHEEL_SETTING: &str = "CODEBOT_REMOTE_WHEEL";

fn send(inputs: &[INPUT]) -> bool {
    if inputs.is_empty() {
        return true;
    }
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    sent as usize == inputs.len()
}

fn mouse(flags: MOUSE_EVENT_FLAGS, x: i32, y: i32, data: i32) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: x, dy: y, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn key(stroke: Stroke) -> INPUT {
    let (virtual_key, scan, flags) = match stroke {
        Stroke::Unit { unit, down } => (0, unit, if down { KEYEVENTF_UNICODE } else { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP }),
        Stroke::Key { key, down } => {
            let up = if down { Default::default() } else { KEYEVENTF_KEYUP };
            if key.virtual_key != 0 {
                let scan = unsafe { MapVirtualKeyW(u32::from(key.virtual_key), MAPVK_VK_TO_VSC) } as u16;
                (key.virtual_key, scan, up)
            } else {
                let extended = if key.extended { KEYEVENTF_EXTENDEDKEY } else { Default::default() };
                (0, key.scan, KEYEVENTF_SCANCODE | extended | up)
            }
        }
    };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(virtual_key), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn keys(strokes: &[Stroke]) -> bool {
    let inputs: Vec<INPUT> = strokes.iter().copied().map(key).collect();
    inputs.chunks(64).all(send)
}

fn button_flags(button: Button, down: bool) -> (MOUSE_EVENT_FLAGS, i32) {
    match (button, down) {
        (Button::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (Button::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (Button::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (Button::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (Button::Back, true) => (MOUSEEVENTF_XDOWN, 1),
        (Button::Back, false) => (MOUSEEVENTF_XUP, 1),
        (Button::Forward, true) => (MOUSEEVENTF_XDOWN, 2),
        (Button::Forward, false) => (MOUSEEVENTF_XUP, 2),
    }
}

pub struct Input {
    keyboard: Mutex<Keyboard>,
    buttons: Mutex<Buttons>,
    wheel: Mutex<Wheel>,
    started: Instant,
}

impl Default for Input {
    fn default() -> Self {
        Self::new()
    }
}

impl Input {
    pub fn new() -> Self {
        let steps = std::env::var(WHEEL_SETTING).is_ok_and(|value| value.eq_ignore_ascii_case("steps"));
        Self { keyboard: Mutex::default(), buttons: Mutex::default(), wheel: Mutex::new(Wheel::new(steps)), started: Instant::now() }
    }

    fn modifiers(&self, modifiers: u64) -> bool {
        let strokes = self.keyboard.lock().unwrap_or_else(PoisonError::into_inner).pointer(modifiers);
        keys(&strokes)
    }

    fn place(display: Rect, x: f64, y: f64) -> (i32, i32) {
        absolute(desk().union(display), pixel(display, x, y))
    }

    pub fn pointer_move(&self, display: Rect, x: f64, y: f64, modifiers: u64) -> bool {
        let (x, y) = Self::place(display, x, y);
        self.modifiers(modifiers) && send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, x, y, 0)])
    }

    pub fn pointer_move_by(&self, delta_x: i32, delta_y: i32, modifiers: u64) -> bool {
        self.modifiers(modifiers) && send(&[mouse(MOUSEEVENTF_MOVE, delta_x, delta_y, 0)])
    }

    pub fn button(&self, display: Rect, x: f64, y: f64, button: Button, down: bool, modifiers: u64) -> bool {
        let (x, y) = Self::place(display, x, y);
        let changed = {
            let mut buttons = self.buttons.lock().unwrap_or_else(PoisonError::into_inner);
            if down { buttons.press(button) } else { buttons.release(button) }
        };
        let moved = self.modifiers(modifiers) && send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, x, y, 0)]);
        if !changed {
            return moved;
        }
        let (flags, data) = button_flags(button, down);
        moved && send(&[mouse(flags, 0, 0, data)])
    }

    pub fn wheel(&self, display: Rect, x: f64, y: f64, delta_x: f64, delta_y: f64, modifiers: u64) -> bool {
        self.wheel_with_steps(display, x, y, (delta_x, delta_y), (0, 0), modifiers)
    }

    pub fn wheel_with_steps(&self, display: Rect, x: f64, y: f64, delta: (f64, f64), steps: (i32, i32), modifiers: u64) -> bool {
        let (x, y) = Self::place(display, x, y);
        let now = self.started.elapsed().as_millis() as u64;
        let (horizontal, vertical) = {
            let mut wheel = self.wheel.lock().unwrap_or_else(PoisonError::into_inner);
            if steps == (0, 0) { wheel.turn(delta.0, delta.1, now) } else { wheel.notches(steps.0, steps.1) }
        };
        let mut inputs = vec![mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, x, y, 0)];
        if vertical != 0 {
            inputs.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, vertical));
        }
        if horizontal != 0 {
            inputs.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, horizontal));
        }
        self.modifiers(modifiers) && send(&inputs)
    }

    pub fn key(&self, down: bool, key: &str, code: &str, modifiers: u64) -> bool {
        let layout = HostLayout::current();
        let strokes = self.keyboard.lock().unwrap_or_else(PoisonError::into_inner).key(down, key, code, modifiers, &layout);
        keys(&strokes)
    }

    pub fn text(&self, text: &str) -> bool {
        keys(&keyboard::text(text))
    }

    pub fn play(&self, display: Rect, event: &Event) -> bool {
        match event {
            Event::Move { x, y, modifiers } => self.pointer_move(display, *x, *y, *modifiers),
            Event::MoveBy { delta_x, delta_y, modifiers } => self.pointer_move_by(*delta_x, *delta_y, *modifiers),
            Event::Button { x, y, button, down, modifiers } => self.button(display, *x, *y, *button, *down, *modifiers),
            Event::Wheel { x, y, delta_x, delta_y, step_x, step_y, modifiers } => self.wheel_with_steps(display, *x, *y, (*delta_x, *delta_y), (*step_x, *step_y), *modifiers),
            Event::Key { down, key, code, modifiers } => self.key(*down, key, code, *modifiers),
            Event::Text(text) => self.text(text),
        }
    }

    pub fn release_all(&self) {
        let lifted = self.buttons.lock().unwrap_or_else(PoisonError::into_inner).release_all();
        for button in lifted {
            let (flags, data) = button_flags(button, false);
            send(&[mouse(flags, 0, 0, data)]);
        }
        let strokes = self.keyboard.lock().unwrap_or_else(PoisonError::into_inner).release_all();
        keys(&strokes);
    }
}

const FIRST_KEY: u16 = 8;
const LAST_KEY: u16 = 254;

pub fn key_held(code: i32) -> bool {
    unsafe { GetAsyncKeyState(code) as u16 & 0x8000 != 0 }
}

pub fn lift_held_keys() {
    let mut inputs: Vec<INPUT> = [(1, Button::Left), (2, Button::Right), (4, Button::Middle), (5, Button::Back), (6, Button::Forward)]
        .into_iter()
        .filter(|(code, _)| key_held(*code))
        .map(|(_, button)| {
            let (flags, data) = button_flags(button, false);
            mouse(flags, 0, 0, data)
        })
        .collect();
    inputs.extend((FIRST_KEY..=LAST_KEY).filter(|code| key_held(i32::from(*code))).map(|code| {
        let scan = unsafe { MapVirtualKeyW(u32::from(code), MAPVK_VK_TO_VSC) } as u16;
        INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(code), wScan: scan, dwFlags: KEYEVENTF_KEYUP, time: 0, dwExtraInfo: 0 } } }
    }));
    send(&inputs);
}
