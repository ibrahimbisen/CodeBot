//! The picture and the input of one display.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_screen_windows::event::Event;
use codebot_screen_windows::keyboard::{self, Keyboard, Layout, LayoutKey, Stroke};
use codebot_screen_windows::keys::plain;
use codebot_screen_windows::mouse::{Button, Buttons, Rect, WHEEL_STEP, Wheel, pixel};
use codebot_screen_windows::picture::{jpeg, scaled_bgra, scaled_size};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, ImageFormat, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyButMask, MOTION_NOTIFY_EVENT};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::keys::{keysym_of, keysym_of_character};

const JPEG_QUALITY: u8 = 70;
/// The highest scan code of the keys whose keycode follows from their place.
const LAST_PLACE: u32 = 0x58;
/// A program needs a moment to read a changed key map.
const MAP_PAUSE: Duration = Duration::from_millis(20);

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

struct Keymap {
    first: u8,
    per_key: usize,
    syms: Vec<u32>,
    /// Keycodes with no key, to type characters that the layout does not have.
    spare: Vec<u8>,
    /// The spare keycode of each such character.
    bound: HashMap<u32, u8>,
    next: usize,
}

impl Keymap {
    fn read(connection: &RustConnection) -> Result<Self, String> {
        let setup = connection.setup();
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let reply = connection.get_keyboard_mapping(first, last - first + 1).map_err(said)?.reply().map_err(said)?;
        let per_key = usize::from(reply.keysyms_per_keycode).max(1);
        let spare = reply.keysyms.chunks(per_key).enumerate().filter(|(_, syms)| syms.iter().all(|sym| *sym == 0)).map(|(index, _)| first + index as u8).collect();
        Ok(Self { first, per_key, syms: reply.keysyms, spare, bound: HashMap::new(), next: 0 })
    }

    /// The keycode that gives `sym` without Shift (`false`) or with it (`true`).
    fn find(&self, sym: u32) -> Option<(u8, bool)> {
        [false, true].into_iter().find_map(|shift| {
            let level = usize::from(shift);
            let index = self.syms.chunks(self.per_key).position(|syms| syms.get(level) == Some(&sym))?;
            Some((self.first + index as u8, shift))
        })
    }
}

impl Layout for Mapped<'_> {
    fn key_of(&self, character: char) -> Option<LayoutKey> {
        let (code, shift) = self.keymap.find(keysym_of_character(character))?;
        let scan = u32::from(code).checked_sub(8).filter(|scan| (1..=LAST_PLACE).contains(scan))?;
        let key = plain(scan as u16);
        keysym_of(key).is_none().then_some(LayoutKey { key, shift, control: false, alt: false })
    }

    fn caps_lock(&self) -> bool {
        self.caps
    }
}

struct Mapped<'a> {
    keymap: &'a Keymap,
    caps: bool,
}

struct State {
    keymap: Keymap,
    keyboard: Keyboard,
    buttons: Buttons,
    wheel: Wheel,
    /// Wheel turns that did not make a full notch yet.
    turned: (i32, i32),
    /// The first half of a character that does not fit in one unit.
    high: Option<u16>,
    /// The keycode of each character key that is down.
    typed: HashMap<u32, (u8, bool)>,
}

pub struct Screen {
    connection: RustConnection,
    root: u32,
    started: Instant,
    state: Mutex<State>,
}

fn said(error: impl std::fmt::Display) -> String {
    format!("The display did not answer: {error}")
}

impl Screen {
    /// The display of `DISPLAY`, or `display`.
    pub fn open(display: Option<&str>) -> Result<Self, String> {
        let (connection, number) = x11rb::connect(display).map_err(said)?;
        let root = connection.setup().roots.get(number).ok_or("The display has no screen.")?.root;
        connection.xtest_get_version(2, 2).map_err(said)?.reply().map_err(|_| "The display takes no input (XTEST is missing).".to_string())?;
        let keymap = Keymap::read(&connection)?;
        let state = State { keymap, keyboard: Keyboard::default(), buttons: Buttons::default(), wheel: Wheel::new(true), turned: (0, 0), high: None, typed: HashMap::new() };
        Ok(Self { connection, root, started: Instant::now(), state: Mutex::new(state) })
    }

    pub fn size(&self) -> Result<(u32, u32), String> {
        let geometry = self.connection.get_geometry(self.root).map_err(said)?.reply().map_err(said)?;
        Ok((u32::from(geometry.width), u32::from(geometry.height)))
    }

    /// The pixels of the whole screen, four bytes each (blue, green, red, unused).
    pub fn pixels(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let (width, height) = self.size()?;
        let image = self.connection.get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, width as u16, height as u16, !0).map_err(said)?.reply().map_err(said)?;
        if image.data.len() != width as usize * height as usize * 4 {
            return Err("The display has a colour depth that is not supported; use 24 bits.".to_string());
        }
        Ok((width, height, image.data))
    }

    fn encode((width, height, data): &(u32, u32, Vec<u8>), max_width: u32) -> Result<Frame, String> {
        let (to_width, to_height) = scaled_size(*width, *height, max_width);
        let scaled = scaled_bgra(data, *width as usize * 4, (*width, *height), (to_width, to_height)).ok_or("The picture was not scaled.")?;
        let jpeg = jpeg(&scaled, to_width, to_height, JPEG_QUALITY).ok_or("The picture was not encoded.")?;
        Ok(Frame { width: to_width, height: to_height, jpeg })
    }

    pub fn capture_jpeg(&self, max_width: u32) -> Result<Frame, String> {
        Self::encode(&self.pixels()?, max_width)
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.connection.xtest_fake_input(kind, detail, 0, self.root, x, y, 0).map_err(said)?;
        Ok(())
    }

    fn move_to(&self, x: f64, y: f64) -> Result<(), String> {
        let (width, height) = self.size()?;
        let (x, y) = pixel(Rect { x: 0, y: 0, width: width as i32, height: height as i32 }, x, y);
        self.fake(MOTION_NOTIFY_EVENT, 0, x as i16, y as i16)
    }

    fn key_event(&self, code: u8, down: bool) -> Result<(), String> {
        self.fake(if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT }, code, 0, 0)
    }

    /// The keycode of `sym`; a spare keycode gets it when the layout does not have it.
    fn code_of(&self, keymap: &mut Keymap, sym: u32) -> Result<(u8, bool), String> {
        if let Some(found) = keymap.find(sym) {
            return Ok(found);
        }
        if let Some(code) = keymap.bound.get(&sym) {
            return Ok((*code, false));
        }
        let code = *keymap.spare.get(keymap.next % keymap.spare.len().max(1)).ok_or("The keyboard map has no free key.")?;
        keymap.next += 1;
        keymap.bound.retain(|_, bound| *bound != code);
        self.connection.change_keyboard_mapping(1, code, 2, &[sym, sym]).map_err(said)?;
        self.connection.get_input_focus().map_err(said)?.reply().map_err(said)?;
        std::thread::sleep(MAP_PAUSE);
        keymap.bound.insert(sym, code);
        Ok((code, false))
    }

    fn strokes(&self, state: &mut State, strokes: &[Stroke]) -> Result<(), String> {
        for stroke in strokes {
            match *stroke {
                Stroke::Key { key, down } => {
                    let code = match keysym_of(key) {
                        Some(sym) => self.code_of(&mut state.keymap, sym)?.0,
                        None => u8::try_from(key.scan + 8).map_err(|_| "Unknown key.")?,
                    };
                    self.key_event(code, down)?;
                }
                Stroke::Unit { unit, down } => {
                    if (0xD800..0xDC00).contains(&unit) {
                        state.high = Some(unit);
                        continue;
                    }
                    let units = state.high.filter(|_| (0xDC00..0xE000).contains(&unit)).into_iter().chain([unit]);
                    let Some(Ok(character)) = char::decode_utf16(units).next() else { continue };
                    let sym = keysym_of_character(character);
                    if down {
                        let (code, shift) = self.code_of(&mut state.keymap, sym)?;
                        let shift_code = shift.then(|| state.keymap.find(0xFFE1)).flatten().map(|(code, _)| code);
                        if let Some(shift) = shift_code {
                            self.key_event(shift, true)?;
                        }
                        self.key_event(code, true)?;
                        if let Some(shift) = shift_code {
                            self.key_event(shift, false)?;
                        }
                        state.typed.insert(sym, (code, shift));
                    } else if let Some((code, _)) = state.typed.remove(&sym) {
                        self.key_event(code, false)?;
                        state.high = None;
                    }
                }
            }
        }
        Ok(())
    }

    fn modifiers(&self, state: &mut State, modifiers: u64) -> Result<(), String> {
        let strokes = state.keyboard.pointer(modifiers);
        self.strokes(state, &strokes)
    }

    fn button_number(button: Button) -> u8 {
        match button {
            Button::Left => 1,
            Button::Middle => 2,
            Button::Right => 3,
            Button::Back => 8,
            Button::Forward => 9,
        }
    }

    /// Plays one input of the viewer.
    pub fn play(&self, event: &Event) -> Result<(), String> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *guard;
        match event {
            Event::Move { x, y, modifiers } => {
                self.modifiers(state, *modifiers)?;
                self.move_to(*x, *y)?;
            }
            Event::MoveBy { delta_x, delta_y, modifiers } => {
                self.modifiers(state, *modifiers)?;
                // Detail 1: relative to the pointer.
                self.fake(MOTION_NOTIFY_EVENT, 1, *delta_x as i16, *delta_y as i16)?;
            }
            Event::Button { x, y, button, down, modifiers } => {
                self.modifiers(state, *modifiers)?;
                let changes = if *down { state.buttons.press(*button) } else { state.buttons.release(*button) };
                self.move_to(*x, *y)?;
                if changes {
                    self.fake(if *down { BUTTON_PRESS_EVENT } else { BUTTON_RELEASE_EVENT }, Self::button_number(*button), 0, 0)?;
                }
            }
            Event::Wheel { x, y, delta_x, delta_y, step_x, step_y, modifiers } => {
                self.modifiers(state, *modifiers)?;
                self.move_to(*x, *y)?;
                let now = self.started.elapsed().as_millis() as u64;
                let (horizontal, vertical) = if (*step_x, *step_y) == (0, 0) { state.wheel.turn(*delta_x, *delta_y, now) } else { state.wheel.notches(*step_x, *step_y) };
                state.turned = (state.turned.0 + horizontal, state.turned.1 + vertical);
                // A notch of the wheel is a press of button 4 (up), 5 (down), 6 (left) or 7 (right).
                for (rest, less, more) in [(&mut state.turned.1, 5, 4), (&mut state.turned.0, 6, 7)] {
                    while rest.abs() >= WHEEL_STEP {
                        let button = if *rest > 0 { more } else { less };
                        self.fake(BUTTON_PRESS_EVENT, button, 0, 0)?;
                        self.fake(BUTTON_RELEASE_EVENT, button, 0, 0)?;
                        *rest -= WHEEL_STEP * rest.signum();
                    }
                }
            }
            Event::Key { down, key, code, modifiers } => {
                let pointer = self.connection.query_pointer(self.root).map_err(said)?.reply().map_err(said)?;
                let caps = pointer.mask.contains(KeyButMask::LOCK);
                let strokes = state.keyboard.key(*down, key, code, *modifiers, &Mapped { keymap: &state.keymap, caps });
                self.strokes(state, &strokes)?;
            }
            Event::Text(text) => {
                let strokes = keyboard::text(text);
                self.strokes(state, &strokes)?;
            }
        }
        self.connection.flush().map_err(said)
    }

    /// Lets go of every key and button that the viewer holds down.
    pub fn release_all(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *guard;
        for button in state.buttons.release_all() {
            let _ = self.fake(BUTTON_RELEASE_EVENT, Self::button_number(button), 0, 0);
        }
        let strokes = state.keyboard.release_all();
        let _ = self.strokes(state, &strokes);
        for (code, _) in std::mem::take(&mut state.typed).into_values() {
            let _ = self.key_event(code, false);
        }
        let _ = self.connection.flush();
    }
}

/// A running stream: dropping it stops the pictures.
pub struct StreamHandle(Arc<AtomicBool>);

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Gives `take` a picture each time the screen changed, at most `fps` a second, until it answers `false`.
pub fn start_stream(screen: Arc<Screen>, max_width: u32, fps: u32, mut take: impl FnMut(Frame) -> bool + Send + 'static) -> Result<StreamHandle, String> {
    let first = screen.pixels()?;
    let stopped = Arc::new(AtomicBool::new(false));
    let handle = StreamHandle(Arc::clone(&stopped));
    let pause = Duration::from_secs(1) / fps.clamp(1, 60);
    std::thread::Builder::new()
        .name("x11-stream".into())
        .spawn(move || {
            let mut next = Some(first);
            let mut shown = Vec::new();
            while !stopped.load(Ordering::SeqCst) {
                let began = Instant::now();
                let Some(picture) = next.take().or_else(|| screen.pixels().ok()) else { break };
                if picture.2 != shown {
                    let Ok(frame) = Screen::encode(&picture, max_width) else { break };
                    if !take(frame) {
                        break;
                    }
                    shown = picture.2;
                }
                std::thread::sleep(pause.saturating_sub(began.elapsed()));
            }
        })
        .map_err(|error| format!("The stream did not start: {error}"))?;
    Ok(handle)
}
