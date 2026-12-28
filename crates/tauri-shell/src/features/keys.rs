//! ⌘Q on macOS: port of `src/main/quit-shortcut.ts` (`createQuitShortcut`) and of the part of `attachAppInput`
//! (`src/main/main-window.ts`) that gives it the key input of the main and chat windows before the page and the menu.
//!
//! The app quits from a main or chat window when ⌘Q is held for 1.2 s or pressed again within 2 s, if "Warn before
//! quitting (⌘Q)" is on (the default); else at once. After the first press the page shows a hint
//! (`app:quit-shortcut-hint` with the working agents, `null` hides it; it hides 2 s after the last key). When the
//! quit is decided the window becomes invisible and the app quits when the keys are released (or after a quiet time).
//! A key press from elsewhere (no app window is key) reaches the menu's Quit item ([`quit_key_pressed`] is its
//! `triggeredByAccelerator`). While the guard holds, a second press within 2 s quits; the first one shows the hint in a
//! visible app window, or asks in a dialog when no app window is visible ([`menu_press`]).
//!
//! An AppKit local event monitor is the `before-input-event` of the Tauri shell: it sees each key event of the app
//! before the window, the web view and the menu, and can drop it.
//!
//! The same monitor gives ⌘Z, ⇧⌘Z and ⌘Y to the page first ([`is_undo_chord`]). The `unstable` Tauri feature makes
//! the main web view a wry child web view, whose `performKeyEquivalent:` answers NO, so AppKit gave these keys to the
//! Edit menu's Undo and Redo (`undo:` of the web view's text editor) and the page never saw them: a board (Velm, the
//! workflow canvas) could not undo. The monitor sends the key to the web view's `keyDown:`. A page that takes it
//! (`preventDefault`) runs its own undo; else WebKit sends the same event back through `NSApp`, the monitor lets it
//! pass, and the menu undoes the text, as in Safari and Electron.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use super::app_behavior::QuitGuard;

pub const HOLD_MS: u64 = 1_200;
pub const DOUBLE_PRESS_MS: u64 = 2_000;
pub const HINT_MS: u64 = 2_000;
pub const RELEASE_QUIET_MS: u64 = 600;
pub const FIRST_REPEAT_QUIET_MS: u64 = 2_000;
/// The event of the hint.
pub const HINT_CHANNEL: &str = "app:quit-shortcut-hint";

/// A key event as Electron's `Input` has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub key_down: bool,
    /// `input.key` in lower case (`"q"`, `"meta"`, ...).
    pub key: String,
    /// `input.code === "KeyQ"`.
    pub code_is_q: bool,
    pub meta: bool,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub auto_repeat: bool,
}

/// `isQuitShortcut`.
pub fn is_quit_shortcut(input: &Input) -> bool {
    if !input.key_down || !input.meta || input.control || input.alt || input.shift {
        return false;
    }
    let latin = input.key.len() == 1 && input.key.chars().all(|c| c.is_ascii_lowercase());
    input.key == "q" || (input.code_is_q && !latin)
}

/// `kVK_ANSI_Z` and `kVK_ANSI_Y`: the keys of ⌘Z and ⌘Y on a layout without Latin letters.
const KEY_CODE_Z: u16 = 6;
const KEY_CODE_Y: u16 = 16;

/// ⌘Z, ⇧⌘Z or ⌘Y (no ⌃, no ⌥): an undo or redo key that the page gets before the Edit menu.
pub fn is_undo_chord(input: &Input, key_code: u16) -> bool {
    if !input.key_down || !input.meta || input.control || input.alt {
        return false;
    }
    let latin = input.key.len() == 1 && input.key.chars().all(|c| c.is_ascii_lowercase());
    let (z, y) = if latin { (input.key == "z", input.key == "y") } else { (key_code == KEY_CODE_Z, key_code == KEY_CODE_Y) };
    z || (y && !input.shift)
}

pub fn is_edit_chord(input: &Input, key_code: u16) -> bool {
    edit_key(input, key_code).is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKey {
    Copy,
    Cut,
    Paste,
    SelectAll,
}

pub fn edit_key(input: &Input, key_code: u16) -> Option<EditKey> {
    if !plain_command(input) {
        return None;
    }
    [("c", 8, EditKey::Copy), ("x", 7, EditKey::Cut), ("a", 0, EditKey::SelectAll)]
        .into_iter()
        .find_map(|(letter, place, key)| is_letter(input, key_code, letter, place).then_some(key))
}

pub fn is_paste_chord(input: &Input, key_code: u16) -> bool {
    plain_command(input) && is_letter(input, key_code, "v", 9)
}

/// The edit command that the app runs in the web view itself, without the page seeing the key first. WebKit does
/// not give a key back after `keyDown:` here, so a key that went to the page first copied and pasted nothing. The
/// page still gets its `copy`, `cut` and `paste` events. The exceptions: a remote computer gets its keys, and the
/// app's own page selects all in the field that has the focus (`app_input.js`).
pub fn command_for_web_view(input: &Input, key_code: u16, focus: PageFocus, live_page: bool) -> Option<EditKey> {
    let key = if is_paste_chord(input, key_code) { EditKey::Paste } else { edit_key(input, key_code)? };
    let page_takes_it = !live_page && (focus == PageFocus::Remote || (focus == PageFocus::Page && key == EditKey::SelectAll));
    (!page_takes_it).then_some(key)
}

pub fn is_plain_paste_chord(input: &Input, key_code: u16) -> bool {
    input.key_down && input.meta && input.shift && !input.control && !input.alt && is_letter(input, key_code, "v", 9)
}

const MAX_SENT_KEYS: usize = 32;

struct SentKey<E, V> {
    event: E,
    view: V,
}

pub struct SentKeys<E, V>(Vec<SentKey<E, V>>);

impl<E, V> SentKeys<E, V> {
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    pub fn add(&mut self, event: E, view: V) {
        if self.0.len() == MAX_SENT_KEYS {
            self.0.remove(0);
        }
        self.0.push(SentKey { event, view });
    }

    pub fn take(&mut self, same: impl Fn(&E) -> bool) -> Option<V> {
        let index = self.0.iter().position(|sent| same(&sent.event))?;
        Some(self.0.remove(index).view)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageFocus {
    #[default]
    Page,
    Remote,
    Frame,
}

fn is_letter(input: &Input, key_code: u16, letter: &str, place: u16) -> bool {
    let latin = input.key.len() == 1 && input.key.chars().all(|c| c.is_ascii_lowercase());
    if latin { input.key == letter } else { key_code == place }
}

fn plain_command(input: &Input) -> bool {
    input.key_down && input.meta && !input.control && !input.alt && !input.shift
}

pub fn is_returned_chord(input: &Input, key_code: u16) -> bool {
    plain_command(input) && (is_letter(input, key_code, "w", 13) || is_letter(input, key_code, "r", 15))
}

pub fn is_remote_chord(input: &Input, key_code: u16) -> bool {
    if !input.key_down || !input.meta || is_quit_shortcut(input) {
        return false;
    }
    let hide = is_letter(input, key_code, "h", 4);
    let minimize = is_letter(input, key_code, "m", 46);
    let full_screen = input.control && is_letter(input, key_code, "f", 3);
    let force_reload = input.shift && is_letter(input, key_code, "r", 15);
    let paste = is_letter(input, key_code, "v", 9);
    !(hide || minimize || full_screen || force_reload || paste)
}

pub fn is_close_remote_window_chord(input: &Input, key_code: u16) -> bool {
    input.key_down && input.meta && input.shift && !input.control && !input.alt && is_letter(input, key_code, "w", 13)
}

pub fn is_app_chord(input: &Input, key_code: u16) -> bool {
    if !input.key_down || !input.meta || input.control || input.alt {
        return false;
    }
    let letter = |name: &str, place: u16| is_letter(input, key_code, name, place);
    if input.shift {
        return letter("n", 45) || letter("e", 14) || letter("o", 31) || letter("p", 35);
    }
    let digit = matches!(key_code, 18..=23 | 25 | 26 | 28);
    digit || letter("w", 13) || letter("k", 40) || letter("n", 45) || input.key == "/" || matches!(key_code, 30 | 33)
}

/// What the shortcut asks the app to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// `showHint(window, agents)`; `None` hides the hint.
    Hint { window: String, agents: Option<Vec<Value>> },
    /// `setOpacity(0)` and `setIgnoreMouseEvents(true)` (not for a full screen window).
    Conceal { window: String },
    /// `quit()`.
    Quit,
    /// Call [`QuitShortcut::hint_timer`] with this generation after the time.
    HintTimer { generation: u64, after_ms: u64 },
    /// Call [`QuitShortcut::release_timer`] with this generation after the time.
    ReleaseTimer { generation: u64, after_ms: u64 },
}

/// The app state the shortcut reads at a key press.
pub struct Context {
    pub quitting: bool,
    pub guard: QuitGuard,
    pub working_agents: Vec<Value>,
    pub fullscreen: bool,
    pub background: bool,
}

#[derive(Clone, Debug)]
struct Hold {
    serial: u64,
    window: String,
    agents: Vec<Value>,
    started_at: u64,
    last_key_at: u64,
    repeat_gap: u64,
}

/// `createQuitShortcut`'s state.
#[derive(Default)]
pub struct QuitShortcut {
    last_press: Option<(String, u64)>,
    hold: Option<Hold>,
    serial: u64,
    hint: Option<(String, u64)>,
    hint_generation: u64,
    release_generation: u64,
    waiting_for_release: bool,
}

impl QuitShortcut {
    fn hide_hint(&mut self, effects: &mut Vec<Effect>) {
        self.hint_generation += 1;
        if let Some((window, _)) = self.hint.take() {
            effects.push(Effect::Hint { window, agents: None });
        }
    }

    fn keep_hint(&mut self, window: &str, serial: u64, agents: &[Value], effects: &mut Vec<Effect>) {
        if self.hint.as_ref().is_some_and(|(shown, _)| shown != window) {
            self.hide_hint(effects);
        }
        if self.hint.as_ref() != Some(&(window.to_owned(), serial)) {
            self.hint = Some((window.to_owned(), serial));
            effects.push(Effect::Hint { window: window.to_owned(), agents: Some(agents.to_vec()) });
        }
        self.hint_generation += 1;
        effects.push(Effect::HintTimer { generation: self.hint_generation, after_ms: HINT_MS });
    }

    fn finish(&mut self, effects: &mut Vec<Effect>) {
        self.release_generation += 1;
        self.waiting_for_release = false;
        self.hold = None;
        effects.push(Effect::Quit);
    }

    fn wait_for_release(&mut self, repeat_gap: u64, effects: &mut Vec<Effect>) {
        self.release_generation += 1;
        let quiet = if repeat_gap > 0 { RELEASE_QUIET_MS.max(repeat_gap * 2) } else { FIRST_REPEAT_QUIET_MS };
        effects.push(Effect::ReleaseTimer { generation: self.release_generation, after_ms: quiet });
    }

    fn complete(&mut self, fullscreen: bool, effects: &mut Vec<Effect>) {
        self.waiting_for_release = true;
        self.hide_hint(effects);
        let Some(hold) = self.hold.clone() else { return };
        if !fullscreen {
            effects.push(Effect::Conceal { window: hold.window.clone() });
        }
        self.wait_for_release(hold.repeat_gap, effects);
    }

    /// `handleInput`: true when the key is taken (the page and the menu do not get it).
    pub fn handle_input(&mut self, window: &str, input: &Input, now: u64, context: &Context) -> (bool, Vec<Effect>) {
        let mut effects = Vec::new();
        if !is_quit_shortcut(input) {
            if self.waiting_for_release && !input.key_down {
                self.finish(&mut effects);
            } else if self.hold.is_some() && (!input.key_down || input.key != "meta") {
                self.hold = None;
            }
            return (false, effects);
        }
        if context.quitting {
            return (true, effects);
        }
        if self.waiting_for_release {
            if let Some(hold) = self.hold.as_mut() {
                if input.auto_repeat && hold.last_key_at < now {
                    hold.repeat_gap = now - hold.last_key_at;
                }
                hold.last_key_at = now;
                let gap = hold.repeat_gap;
                self.wait_for_release(gap, &mut effects);
            }
            return (true, effects);
        }
        if input.auto_repeat {
            let Some(hold) = self.hold.as_mut().filter(|hold| hold.window == window) else { return (true, effects) };
            hold.repeat_gap = now.saturating_sub(hold.last_key_at);
            hold.last_key_at = now;
            let (serial, agents, started_at) = (hold.serial, hold.agents.clone(), hold.started_at);
            self.keep_hint(window, serial, &agents, &mut effects);
            if now.saturating_sub(started_at) >= HOLD_MS {
                self.complete(context.fullscreen, &mut effects);
            }
            return (true, effects);
        }
        let double_press = self.last_press.as_ref().is_some_and(|(last, at)| last == window && now.saturating_sub(*at) <= DOUBLE_PRESS_MS);
        self.last_press = Some((window.to_owned(), now));
        let choice = if double_press || context.background { QuitGuard::Never } else { context.guard };
        let agents = if choice == QuitGuard::Never { Vec::new() } else { context.working_agents.clone() };
        let guarded = choice.guards();
        self.serial += 1;
        self.hold = Some(Hold { serial: self.serial, window: window.to_owned(), agents: agents.clone(), started_at: now, last_key_at: now, repeat_gap: 0 });
        if guarded {
            self.keep_hint(window, self.serial, &agents, &mut effects);
        } else {
            self.complete(context.fullscreen, &mut effects);
        }
        (true, effects)
    }

    /// `handleBlur`.
    pub fn handle_blur(&mut self, window: &str) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.hold.as_ref().is_none_or(|hold| hold.window != window) {
            return effects;
        }
        if self.waiting_for_release {
            self.finish(&mut effects);
        } else {
            self.hold = None;
        }
        effects
    }

    /// The hint timer ended (`hideHint`), unless a newer one replaced it.
    pub fn hint_timer(&mut self, generation: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if generation == self.hint_generation {
            self.hide_hint(&mut effects);
        }
        effects
    }

    /// The release timer ended (`finish`), unless a newer one replaced it.
    pub fn release_timer(&mut self, generation: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if generation == self.release_generation && self.waiting_for_release {
            self.finish(&mut effects);
        }
        effects
    }
}

/// When ⌘Q last went to the menu (milliseconds since the Unix epoch; 0: never).
static QUIT_KEY_AT: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64)
}

/// `event.triggeredByAccelerator` of the Quit item: ⌘Q went to the menu within the last second.
pub fn quit_key_pressed() -> bool {
    let at = QUIT_KEY_AT.swap(0, Ordering::SeqCst);
    at != 0 && now_ms().saturating_sub(at) <= 1_000
}

/// When a guarded ⌘Q last reached the menu's Quit item (milliseconds since the Unix epoch; 0: never).
static MENU_PRESS_AT: AtomicU64 = AtomicU64::new(0);

/// A guarded ⌘Q reached the menu's Quit item: true when it is the second press within [`DOUBLE_PRESS_MS`].
pub fn second_menu_press() -> bool {
    let now = now_ms();
    let last = MENU_PRESS_AT.swap(now, Ordering::SeqCst);
    let second = last != 0 && now.saturating_sub(last) <= DOUBLE_PRESS_MS;
    if second {
        MENU_PRESS_AT.store(0, Ordering::SeqCst);
    }
    second
}

#[cfg(target_os = "macos")]
pub use macos::{blur, install, set_page_focus, show_menu_hint};

#[cfg(not(target_os = "macos"))]
pub fn set_page_focus(_window: &str, _focus: PageFocus) {}

/// Off macOS the menu's Quit item quits at once: there is no hint.
#[cfg(not(target_os = "macos"))]
pub fn show_menu_hint(_app: &tauri::AppHandle) -> bool {
    false
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::cell::RefCell;
    use std::ptr::NonNull;
    use std::sync::Mutex;

    use block2::RcBlock;
    use objc2::Message;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType};
    use tauri::{AppHandle, Emitter, Manager};

    use super::{Context, EditKey, Effect, Input, PageFocus, QuitShortcut, SentKeys, is_quit_shortcut, now_ms};
    use crate::shell;

    static SHORTCUT: Mutex<Option<QuitShortcut>> = Mutex::new(None);

    fn with_shortcut<T>(work: impl FnOnce(&mut QuitShortcut) -> T) -> T {
        let mut guard = SHORTCUT.lock().unwrap_or_else(|e| e.into_inner());
        work(guard.get_or_insert_with(QuitShortcut::default))
    }

    /// `kVK_Command`, `kVK_RightCommand`, the shift, option and control keys: the modifier keys as Electron names them.
    fn modifier_key(code: u16) -> Option<(&'static str, NSEventModifierFlags)> {
        match code {
            54 | 55 => Some(("meta", NSEventModifierFlags::Command)),
            56 | 60 => Some(("shift", NSEventModifierFlags::Shift)),
            58 | 61 => Some(("alt", NSEventModifierFlags::Option)),
            59 | 62 => Some(("control", NSEventModifierFlags::Control)),
            _ => None,
        }
    }

    fn input_of(event: &NSEvent) -> Option<Input> {
        let kind = event.r#type();
        let flags = event.modifierFlags();
        let code = event.keyCode();
        let (key_down, key) = if kind == NSEventType::FlagsChanged {
            let (name, flag) = modifier_key(code)?;
            (flags.contains(flag), name.to_owned())
        } else {
            let characters = event.charactersIgnoringModifiers().map(|text| text.to_string()).unwrap_or_default();
            (kind == NSEventType::KeyDown, characters.to_lowercase())
        };
        Some(Input {
            key_down,
            key,
            code_is_q: code == 12,
            meta: flags.contains(NSEventModifierFlags::Command),
            control: flags.contains(NSEventModifierFlags::Control),
            alt: flags.contains(NSEventModifierFlags::Option),
            shift: flags.contains(NSEventModifierFlags::Shift),
            auto_repeat: kind != NSEventType::FlagsChanged && event.isARepeat(),
        })
    }

    fn window_label(app: &AppHandle, event: &NSEvent) -> Option<String> {
        let target = event.windowNumber();
        app.windows().into_iter().find_map(|(label, window)| {
            let ns_window = window.ns_window().ok()?;
            let number: isize = unsafe { objc2::msg_send![&*ns_window.cast::<objc2::runtime::AnyObject>(), windowNumber] };
            (number == target && target != 0).then_some(label)
        })
    }

    fn app_window_label(app: &AppHandle, event: &NSEvent) -> Option<String> {
        window_label(app, event).filter(|label| shell::is_app_window(label))
    }

    static PAGE_FOCUS: Mutex<Vec<(String, PageFocus)>> = Mutex::new(Vec::new());

    pub fn set_page_focus(window: &str, focus: PageFocus) {
        let mut all = PAGE_FOCUS.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|(label, _)| label != window);
        all.push((window.to_owned(), focus));
    }

    fn page_focus(window: &str) -> PageFocus {
        let all = PAGE_FOCUS.lock().unwrap_or_else(|e| e.into_inner());
        all.iter().find(|(label, _)| label == window).map(|(_, focus)| *focus).unwrap_or_default()
    }

    fn context(app: &AppHandle, label: &str, input: &Input) -> Context {
        Context {
            quitting: super::super::lifecycle::quitting(app),
            guard: app.try_state::<super::super::Started>().map_or_else(Default::default, |started| started.behavior.quit_guard()),
            working_agents: super::super::working_agents(app),
            fullscreen: app.get_window(label).and_then(|window| window.is_fullscreen().ok()).unwrap_or(false),
            background: is_quit_shortcut(input) && super::super::background_engine_on(app),
        }
    }

    fn run(app: &AppHandle, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Hint { window, agents } => {
                    let value = agents.map_or(serde_json::Value::Null, serde_json::Value::Array);
                    let message = serde_json::json!({ "channel": super::HINT_CHANNEL, "value": value });
                    let _ = app.emit_to(window.as_str(), shell::IPC_EVENT, message);
                }
                Effect::Conceal { window } => {
                    if let Some(target) = app.get_window(&window) {
                        if let Ok(ns_window) = target.ns_window() {
                            let _: () = unsafe { objc2::msg_send![&*ns_window.cast::<objc2::runtime::AnyObject>(), setAlphaValue: 0.0f64] };
                        }
                        let _ = target.set_ignore_cursor_events(true);
                    }
                }
                Effect::Quit if super::super::background_engine_on(app) => {
                    super::super::background::hide_all(app);
                    reveal(app);
                }
                Effect::Quit => super::super::lifecycle::quit(app, "shortcut"),
                Effect::HintTimer { generation, after_ms } => later(app, after_ms, move |shortcut| shortcut.hint_timer(generation)),
                Effect::ReleaseTimer { generation, after_ms } => later(app, after_ms, move |shortcut| shortcut.release_timer(generation)),
            }
        }
    }

    fn reveal(app: &AppHandle) {
        for (label, window) in app.windows() {
            if !shell::is_app_window(&label) {
                continue;
            }
            if let Ok(ns_window) = window.ns_window() {
                let _: () = unsafe { objc2::msg_send![&*ns_window.cast::<objc2::runtime::AnyObject>(), setAlphaValue: 1.0f64] };
            }
            let _ = window.set_ignore_cursor_events(false);
        }
    }

    fn later(app: &AppHandle, after_ms: u64, work: impl FnOnce(&mut QuitShortcut) -> Vec<Effect> + Send + 'static) {
        let handle = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(after_ms));
            let main = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                let effects = with_shortcut(work);
                run(&main, effects);
            });
        });
    }

    /// Shows the hint of a first guarded ⌘Q from the menu in a visible main or chat window (the main window first).
    /// False when no app window is visible.
    pub fn show_menu_hint(app: &AppHandle) -> bool {
        let mut windows: Vec<_> = app
            .windows()
            .into_iter()
            .filter(|(label, window)| {
                shell::is_app_window(label) && window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false)
            })
            .collect();
        windows.sort_by_key(|(label, _)| label != shell::MAIN_LABEL);
        let Some((label, _)) = windows.into_iter().next() else { return false };
        let agents = super::super::working_agents(app);
        let effects = with_shortcut(|shortcut| {
            let mut effects = Vec::new();
            shortcut.serial += 1;
            let serial = shortcut.serial;
            shortcut.keep_hint(&label, serial, &agents, &mut effects);
            effects
        });
        run(app, effects);
        true
    }

    /// `window.on("blur")` of a main or chat window.
    pub fn blur(app: &AppHandle, label: &str) {
        let effects = with_shortcut(|shortcut| shortcut.handle_blur(label));
        run(app, effects);
    }

    thread_local! {
        static SENT: RefCell<SentKeys<Retained<NSEvent>, Retained<AnyObject>>> = const { RefCell::new(SentKeys::new()) };
    }

    fn returned_view(event: &NSEvent) -> Option<Retained<AnyObject>> {
        SENT.with(|sent| sent.borrow_mut().take(|last| std::ptr::eq::<NSEvent>(&**last, event)))
    }

    fn perform(web_view: &AnyObject, key: EditKey) {
        let nobody: Option<&AnyObject> = None;
        let _: () = match key {
            EditKey::Copy => unsafe { objc2::msg_send![web_view, copy: nobody] },
            EditKey::Cut => unsafe { objc2::msg_send![web_view, cut: nobody] },
            EditKey::Paste => unsafe { objc2::msg_send![web_view, paste: nobody] },
            EditKey::SelectAll => unsafe { objc2::msg_send![web_view, selectAll: nobody] },
        };
    }

    fn paste_as_plain_text(app: &AppHandle, event: &NSEvent, input: &Input) -> bool {
        if event.r#type() != NSEventType::KeyDown || !super::is_plain_paste_chord(input, event.keyCode()) {
            return false;
        }
        let Some(label) = app_window_label(app, event) else { return false };
        let Some((_, responder)) = first_responder(app, &label) else { return false };
        if !web_view_class(&responder) {
            return false;
        }
        let nobody: Option<&AnyObject> = None;
        let _: () = unsafe { objc2::msg_send![&*responder, pasteAsPlainText: nobody] };
        true
    }

    const KEY_CODE_ESCAPE: u16 = 53;

    fn close_remote_window(app: &AppHandle, event: &NSEvent, input: &Input) -> bool {
        if event.r#type() != NSEventType::KeyDown || !super::is_close_remote_window_chord(input, event.keyCode()) {
            return false;
        }
        let Some(label) = window_label(app, event).filter(|label| label.starts_with(shell::REMOTE_WINDOW_PREFIX)) else {
            return false;
        };
        if let Some(window) = app.get_window(&label) {
            let _ = window.close();
        }
        true
    }

    fn forward_fullscreen_escape(app: &AppHandle, event: &NSEvent) -> bool {
        if event.r#type() != NSEventType::KeyDown || event.keyCode() != KEY_CODE_ESCAPE {
            return false;
        }
        let Some(label) = app_window_label(app, event) else { return false };
        if !super::super::remote_fullscreen::active(&label) {
            return false;
        }
        if returned_view(event).is_none() {
            send_to_web_view(app, event, &label);
        }
        true
    }

    fn forward_to_page(app: &AppHandle, event: &NSEvent, input: &Input) -> bool {
        if event.r#type() != NSEventType::KeyDown || !input.meta {
            return false;
        }
        let code = event.keyCode();
        let returned = returned_view(event);
        if let (Some(view), Some(key)) = (&returned, super::edit_key(input, code)) {
            perform(view, key);
            return true;
        }
        let Some(label) = window_label(app, event) else { return false };
        if returned.is_some() {
            let close_window = label == crate::browser::WINDOW_LABEL && super::is_returned_chord(input, code) && code == 13;
            return super::is_returned_chord(input, code) && !close_window;
        }
        if super::is_app_chord(input, code) && hand_to_app(app, event, input, &label) {
            return true;
        }
        if run_in_web_view(app, input, code, &label) {
            return true;
        }
        if label == crate::browser::WINDOW_LABEL {
            let wanted = super::is_returned_chord(input, code)
                || super::is_undo_chord(input, code)
                || super::is_edit_chord(input, code);
            return wanted && send_to_web_view(app, event, &label);
        }
        if !shell::is_app_window(&label) {
            return false;
        }
        let wanted = super::is_undo_chord(input, code)
            || super::is_edit_chord(input, code)
            || match page_focus(&label) {
                PageFocus::Page => super::is_returned_chord(input, code),
                PageFocus::Remote => super::is_remote_chord(input, code),
                PageFocus::Frame => false,
            };
        wanted && send_to_web_view(app, event, &label)
    }

    /// Runs copy, cut, paste or select all in the web view that has the focus of an app window or the browser window.
    fn run_in_web_view(app: &AppHandle, input: &Input, code: u16, label: &str) -> bool {
        if label != crate::browser::WINDOW_LABEL && !shell::is_app_window(label) {
            return false;
        }
        let Some((_, responder)) = first_responder(app, label) else { return false };
        if !web_view_class(&responder) {
            return false;
        }
        let command = super::command_for_web_view(input, code, page_focus(label), shows_live_page(&responder));
        let Some(command) = command else { return false };
        perform(&responder, command);
        true
    }

    fn web_view_class(object: &AnyObject) -> bool {
        let Some(web_view) = AnyClass::get(c"WKWebView") else { return false };
        unsafe { objc2::msg_send![object, isKindOfClass: web_view] }
    }

    fn shows_live_page(web_view: &AnyObject) -> bool {
        let url: Option<Retained<AnyObject>> = unsafe { objc2::msg_send![web_view, URL] };
        let scheme: Option<Retained<objc2_foundation::NSString>> =
            url.and_then(|url| unsafe { objc2::msg_send![&*url, scheme] });
        scheme.is_some_and(|scheme| scheme.to_string() == crate::live_pages::SCHEME)
    }

    fn first_responder(app: &AppHandle, label: &str) -> Option<(Retained<AnyObject>, Retained<AnyObject>)> {
        let ns_window = app.get_window(label)?.ns_window().ok()?;
        let ns_window = unsafe { Retained::retain(ns_window.cast::<AnyObject>()) }?;
        let responder: Option<Retained<AnyObject>> = unsafe { objc2::msg_send![&*ns_window, firstResponder] };
        responder.map(|responder| (ns_window, responder))
    }

    fn send_to_web_view(app: &AppHandle, event: &NSEvent, label: &str) -> bool {
        let Some((_, responder)) = first_responder(app, label) else { return false };
        if !web_view_class(&responder) {
            return false;
        }
        deliver(&responder, event);
        true
    }

    fn hand_to_app(app: &AppHandle, event: &NSEvent, input: &Input, label: &str) -> bool {
        let Some((ns_window, responder)) = first_responder(app, label) else { return false };
        if !web_view_class(&responder) || !shows_live_page(&responder) {
            return false;
        }
        let parent: Option<Retained<AnyObject>> = unsafe { objc2::msg_send![&*responder, superview] };
        let Some(parent) = parent else { return false };
        let views: Retained<objc2_foundation::NSArray<AnyObject>> = unsafe { objc2::msg_send![&*parent, subviews] };
        let Some(page) = views.iter().find(|view| web_view_class(view) && !shows_live_page(view)) else { return false };
        if super::is_returned_chord(input, event.keyCode()) {
            let _: bool = unsafe { objc2::msg_send![&*ns_window, makeFirstResponder: &*page] };
            super::super::app_menu::close_tab(app, label, Some("live-page"));
            return true;
        }
        let _: bool = unsafe { objc2::msg_send![&*ns_window, makeFirstResponder: &*page] };
        deliver(&page, event);
        true
    }

    fn deliver(web_view: &AnyObject, event: &NSEvent) {
        SENT.with(|sent| sent.borrow_mut().add(event.retain(), web_view.retain()));
        let _: () = unsafe { objc2::msg_send![web_view, keyDown: event] };
    }

    /// The key monitor of the app (once, at the start).
    pub fn install(app: &AppHandle) {
        let handle = app.clone();
        let block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            let pointer = event.as_ptr();
            let event = unsafe { event.as_ref() };
            let Some(input) = input_of(event) else { return pointer };
            if close_remote_window(&handle, event, &input) {
                return std::ptr::null_mut();
            }
            if forward_fullscreen_escape(&handle, event)
                || paste_as_plain_text(&handle, event, &input)
                || forward_to_page(&handle, event, &input)
            {
                return std::ptr::null_mut();
            }
            match app_window_label(&handle, event) {
                Some(label) => {
                    let context = context(&handle, &label, &input);
                    let (taken, effects) = with_shortcut(|shortcut| shortcut.handle_input(&label, &input, now_ms(), &context));
                    run(&handle, effects);
                    if taken { std::ptr::null_mut() } else { pointer }
                }
                None => {
                    if is_quit_shortcut(&input) && !input.auto_repeat {
                        super::QUIT_KEY_AT.store(now_ms(), std::sync::atomic::Ordering::SeqCst);
                    }
                    pointer
                }
            }
        });
        let mask = NSEventMask::KeyDown | NSEventMask::KeyUp | NSEventMask::FlagsChanged;
        let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
        // The monitor stays for the life of the app.
        std::mem::forget(monitor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn press(key: &str, repeat: bool) -> Input {
        Input { key_down: true, key: key.into(), code_is_q: key == "q", meta: true, control: false, alt: false, shift: false, auto_repeat: repeat }
    }

    fn release(key: &str) -> Input {
        Input { key_down: false, key: key.into(), code_is_q: key == "q", meta: key != "meta", control: false, alt: false, shift: false, auto_repeat: false }
    }

    fn context(guard: QuitGuard, agents: usize) -> Context {
        Context { quitting: false, guard, working_agents: (0..agents).map(|index| json!({"id": index})).collect(), fullscreen: false, background: false }
    }

    #[test]
    fn in_the_background_command_q_closes_at_once_and_never_warns() {
        let mut shortcut = QuitShortcut::default();
        let background = Context { background: true, ..context(QuitGuard::Always, 2) };
        let (taken, effects) = shortcut.handle_input("main", &press("q", false), 0, &background);
        assert!(taken);
        assert!(!effects.iter().any(|effect| matches!(effect, Effect::Hint { agents: Some(_), .. })), "{effects:?}");
        assert!(effects.contains(&Effect::Conceal { window: "main".into() }));
        let (_, effects) = shortcut.handle_input("main", &release("q"), 50, &background);
        assert!(effects.contains(&Effect::Quit));
    }

    #[test]
    fn the_shortcut_is_command_q_alone() {
        assert!(is_quit_shortcut(&press("q", false)));
        assert!(is_quit_shortcut(&Input { key: "й".into(), code_is_q: true, ..press("q", false) }), "another keyboard layout");
        assert!(!is_quit_shortcut(&Input { key: "a".into(), code_is_q: true, ..press("q", false) }), "a Latin layout moves Q");
        assert!(!is_quit_shortcut(&Input { shift: true, ..press("q", false) }));
        assert!(!is_quit_shortcut(&Input { meta: false, ..press("q", false) }));
        assert!(!is_quit_shortcut(&release("q")));
    }

    #[test]
    fn the_undo_chords_are_command_z_shift_command_z_and_command_y() {
        assert!(is_undo_chord(&press("z", false), 6));
        assert!(is_undo_chord(&Input { shift: true, ..press("z", false) }, 6), "redo");
        assert!(is_undo_chord(&press("y", false), 16), "redo");
        assert!(!is_undo_chord(&Input { shift: true, ..press("y", false) }, 16));
        assert!(is_undo_chord(&Input { key: "я".into(), ..press("z", false) }, 6), "another keyboard layout");
        assert!(!is_undo_chord(&Input { key: "x".into(), ..press("x", false) }, 6), "a Latin layout puts another letter there");
        assert!(!is_undo_chord(&Input { alt: true, ..press("z", false) }, 6));
        assert!(!is_undo_chord(&Input { control: true, ..press("z", false) }, 6));
        assert!(!is_undo_chord(&Input { meta: false, ..press("z", false) }, 6));
        assert!(!is_undo_chord(&release("z"), 6));
    }

    #[test]
    fn copy_cut_and_select_all_go_to_the_page_first() {
        for (key, code) in [("c", 8), ("x", 7), ("a", 0), ("ф", 0)] {
            assert!(is_edit_chord(&press(key, false), code), "{key}");
        }
        assert!(!is_edit_chord(&press("v", false), 9), "paste stays with the menu");
        assert!(!is_edit_chord(&Input { shift: true, ..press("c", false) }, 8));
    }

    #[test]
    fn two_keys_on_the_way_to_the_page_come_back_once_each() {
        let mut sent = SentKeys::new();
        sent.add(1, "page");
        sent.add(2, "page");
        assert_eq!(sent.take(|event| *event == 1), Some("page"), "the first key is known after the second one went out");
        assert_eq!(sent.take(|event| *event == 2), Some("page"));
        assert_eq!(sent.take(|event| *event == 1), None);
        for event in 0..100 {
            sent.add(event, "page");
        }
        assert_eq!(sent.0.len(), MAX_SENT_KEYS, "the keys that the page took do not pile up");
    }

    #[test]
    fn copy_cut_and_paste_run_in_the_web_view_without_the_page_first() {
        use EditKey::{Copy, Cut, Paste, SelectAll};
        let run = |letter: &str, place: u16, focus: PageFocus, live: bool| command_for_web_view(&press(letter, false), place, focus, live);
        for focus in [PageFocus::Page, PageFocus::Frame] {
            assert_eq!(run("c", 8, focus, false), Some(Copy), "{focus:?}");
            assert_eq!(run("x", 7, focus, false), Some(Cut), "{focus:?}");
            assert_eq!(run("v", 9, focus, false), Some(Paste), "{focus:?}");
        }
        assert_eq!(run("a", 0, PageFocus::Page, false), None, "the app's page selects all in its field");
        assert_eq!(run("a", 0, PageFocus::Frame, false), Some(SelectAll));
        for (letter, place) in [("c", 8), ("x", 7), ("v", 9), ("a", 0)] {
            assert_eq!(run(letter, place, PageFocus::Remote, false), None, "the remote computer gets {letter}");
        }
        assert_eq!(run("a", 0, PageFocus::Page, true), Some(SelectAll), "a live page");
        assert_eq!(run("с", 8, PageFocus::Page, false), Some(Copy), "a Cyrillic layout");
        assert_eq!(run("z", 6, PageFocus::Page, false), None);
        assert_eq!(command_for_web_view(&Input { shift: true, ..press("c", false) }, 8, PageFocus::Page, false), None);
    }

    #[test]
    fn the_edit_keys_have_their_commands_on_each_layout() {
        assert_eq!(edit_key(&press("c", false), 8), Some(EditKey::Copy));
        assert_eq!(edit_key(&press("с", false), 8), Some(EditKey::Copy), "a Cyrillic layout");
        assert_eq!(edit_key(&press("x", false), 7), Some(EditKey::Cut));
        assert_eq!(edit_key(&press("j", false), 8), None, "a Latin layout puts another letter there");
        assert!(is_paste_chord(&press("v", false), 9));
        assert!(!is_plain_paste_chord(&press("v", false), 9));
        assert!(is_plain_paste_chord(&Input { shift: true, ..press("v", false) }, 9));
        assert!(!is_plain_paste_chord(&Input { shift: true, alt: true, ..press("v", false) }, 9), "the menu has this one");
    }

    #[test]
    fn close_and_reload_go_to_the_page_first() {
        assert!(is_returned_chord(&press("w", false), 13));
        assert!(is_returned_chord(&press("r", false), 15));
        assert!(is_returned_chord(&Input { key: "ц".into(), ..press("w", false) }, 13), "another keyboard layout");
        assert!(!is_returned_chord(&Input { shift: true, ..press("r", false) }, 15), "force reload");
        assert!(!is_returned_chord(&press("c", false), 8));
        assert!(!is_returned_chord(&release("w"), 13));
    }

    #[test]
    fn the_remote_computer_gets_the_command_keys_except_the_ones_that_leave_it() {
        for (key, code) in [("c", 8), ("x", 7), ("a", 0), ("r", 15), ("w", 13), (",", 43), (".", 47), ("t", 17)] {
            assert!(is_remote_chord(&press(key, false), code), "{key}");
        }
        for (key, code) in [("q", 12), ("h", 4), ("m", 46), ("v", 9)] {
            assert!(!is_remote_chord(&press(key, false), code), "{key}");
        }
        assert!(!is_remote_chord(&Input { alt: true, ..press("h", false) }, 4));
        assert!(!is_remote_chord(&Input { control: true, ..press("f", false) }, 3));
        assert!(is_remote_chord(&press("f", false), 3));
        assert!(!is_remote_chord(&Input { shift: true, ..press("r", false) }, 15));
    }

    #[test]
    fn a_live_page_hands_on_the_app_shortcuts_only() {
        for (key, code) in [("k", 40), ("n", 45), ("/", 44), ("[", 33), ("ğ", 33), ("]", 30), ("1", 18), ("&", 18)] {
            assert!(is_app_chord(&press(key, false), code), "{key}");
        }
        assert!(is_app_chord(&press("w", false), 13));
        for (key, code) in [("n", 45), ("e", 14), ("o", 31), ("p", 35)] {
            assert!(is_app_chord(&Input { shift: true, ..press(key, false) }, code), "{key}");
        }
        for (key, code) in [("c", 8), ("b", 11), ("s", 1), ("0", 29)] {
            assert!(!is_app_chord(&press(key, false), code), "{key}");
        }
    }

    #[test]
    fn without_the_guard_the_app_quits_when_the_keys_are_released() {
        let mut shortcut = QuitShortcut::default();
        let (taken, effects) = shortcut.handle_input("main", &press("q", false), 1_000, &context(QuitGuard::Never, 0));
        assert!(taken);
        assert_eq!(effects, vec![Effect::Conceal { window: "main".into() }, Effect::ReleaseTimer { generation: 1, after_ms: 2_000 }]);
        let (taken, effects) = shortcut.handle_input("main", &release("q"), 1_100, &context(QuitGuard::Never, 0));
        assert!(!taken);
        assert_eq!(effects, vec![Effect::Quit]);
        assert!(shortcut.release_timer(1).is_empty(), "the timer after the quit does nothing");
    }

    #[test]
    fn with_the_guard_a_hold_of_one_point_two_seconds_quits() {
        let mut shortcut = QuitShortcut::default();
        let guard = context(QuitGuard::Always, 2);
        let (_, effects) = shortcut.handle_input("main", &press("q", false), 0, &guard);
        assert_eq!(effects[0], Effect::Hint { window: "main".into(), agents: Some(vec![json!({"id": 0}), json!({"id": 1})]) });
        assert_eq!(effects[1], Effect::HintTimer { generation: 1, after_ms: HINT_MS });
        let (_, effects) = shortcut.handle_input("main", &press("q", true), 500, &guard);
        assert_eq!(effects, vec![Effect::HintTimer { generation: 2, after_ms: HINT_MS }], "the hint stays, it is not sent again");
        assert!(shortcut.hint_timer(1).is_empty(), "an older hint timer does nothing");
        let (_, effects) = shortcut.handle_input("main", &press("q", true), 1_250, &guard);
        assert!(effects.contains(&Effect::Hint { window: "main".into(), agents: None }), "the hint goes");
        assert!(effects.contains(&Effect::Conceal { window: "main".into() }));
        assert!(effects.contains(&Effect::ReleaseTimer { generation: 1, after_ms: 1_500 }), "quiet time: twice the repeat gap");
        assert_eq!(shortcut.release_timer(1), vec![Effect::Quit]);
    }

    #[test]
    fn with_the_guard_a_second_press_quits_and_other_keys_end_the_hold() {
        let mut shortcut = QuitShortcut::default();
        let guard = context(QuitGuard::Always, 0);
        let (_, effects) = shortcut.handle_input("main", &press("q", false), 0, &guard);
        assert_eq!(effects[0], Effect::Hint { window: "main".into(), agents: Some(vec![]) }, "always: the hint without agents");
        assert_eq!(shortcut.handle_input("main", &release("q"), 100, &guard).1, vec![]);
        let (_, effects) = shortcut.handle_input("main", &press("q", false), 1_900, &guard);
        assert!(effects.contains(&Effect::Conceal { window: "main".into() }), "the second press within 2 s");
        let mut late = QuitShortcut::default();
        late.handle_input("main", &press("q", false), 0, &guard);
        let (_, effects) = late.handle_input("main", &press("q", false), 2_100, &guard);
        assert!(!effects.contains(&Effect::Conceal { window: "main".into() }), "too late for a double press");
        let (_, effects) = late.handle_input("main", &press("q", true), 2_150, &guard);
        assert!(!effects.is_empty(), "the hold goes on");
        late.handle_input("main", &Input { key: "w".into(), code_is_q: false, ..press("w", false) }, 2_200, &guard);
        let (_, effects) = late.handle_input("main", &press("q", true), 3_400, &guard);
        assert!(effects.is_empty(), "another key ended the hold");
        let mut other = QuitShortcut::default();
        other.handle_input("main", &press("q", false), 0, &guard);
        let (_, effects) = other.handle_input("chat-a", &press("q", false), 100, &guard);
        assert!(effects.contains(&Effect::Hint { window: "main".into(), agents: None }), "the hint moves to the other window");
    }

    #[test]
    fn a_blur_during_the_release_wait_quits() {
        let mut shortcut = QuitShortcut::default();
        shortcut.handle_input("main", &press("q", false), 0, &context(QuitGuard::Never, 3));
        assert!(shortcut.handle_blur("chat-a").is_empty());
        assert_eq!(shortcut.handle_blur("main"), vec![Effect::Quit]);
        let mut quitting = QuitShortcut::default();
        let (taken, effects) = quitting.handle_input("main", &press("q", false), 0, &Context { quitting: true, ..context(QuitGuard::Never, 0) });
        assert!(taken && effects.is_empty());
    }

    #[test]
    fn the_electron_timing_is_the_ported_one() {
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/quit-shortcut.ts")).unwrap();
        for line in [
            "const HOLD_MS = 1_200;",
            "const DOUBLE_PRESS_MS = 2_000;",
            "const HINT_MS = 2_000;",
            "const RELEASE_QUIET_MS = 600;",
            "const FIRST_REPEAT_QUIET_MS = 2_000;",
        ] {
            assert!(source.contains(line), "{line}");
        }
        let window = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/main-window.ts")).unwrap();
        assert!(window.contains("showHint: (window, agents) => sendToRenderer(window, IPC_ENDPOINTS.app.quitShortcutHint, agents),"));
        let contracts = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/ipc-endpoints.ts")).unwrap();
        assert!(codebot_core::domain_endpoints::contract_event_channels(&contracts).contains(HINT_CHANNEL));
    }
}
