//! What the island, dock and Picture in Picture controllers need from the windowing shell. The Tauri implementation is
//! in `tauri_host.rs`; the tests use [`fake::FakeHost`]. Every call runs on the main thread.
use serde_json::Value;

use super::geometry::{Display, Point, Rect, WindowKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Windows,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Island,
    Dock,
    PictureInPicture,
}

/// A window to open, hidden, at `bounds` on `display`, loading the shell page with `query`.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenSpec {
    pub label: String,
    pub surface: Surface,
    pub bounds: Rect,
    pub display: Option<Display>,
    pub query: String,
    pub kind: Option<WindowKind>,
}

/// Timers the controllers ask for; the shell calls back into them on the main thread when one is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timer {
    IslandCollapse { display: u64, generation: u64 },
    PipHover { generation: u64 },
    /// The Windows pointer gate (`pointer.rs`).
    PointerPoll,
    /// The Windows topmost keeper.
    Topmost,
    /// The display watch: displays added, removed or changed, and wake from sleep.
    DisplayWatch,
    /// An island window that shows nothing has waited [`RECLAIM_AFTER_MS`]: it closes to give its memory back.
    IslandReclaim { display: u64, generation: u64 },
    /// A new island window gets the current presentation after the one it would have seen before (see
    /// `Island::presentation_for`).
    IslandCatchUp { display: u64 },
    /// The hidden dock windows have waited [`RECLAIM_AFTER_MS`]: they close when their pages hold nothing to keep.
    DockReclaim { generation: u64 },
    /// The browser dock shrinks to a lower frame (`browser_dock::SHRINK_DELAY_MS`).
    BrowserDockShrink { generation: u64 },
}

/// How long a window that shows nothing stays before it closes to give its memory back (a WebKit page of the island
/// or dock is about 50 MiB). The next time it is needed, a new window opens.
pub const RECLAIM_AFTER_MS: u64 = 120_000;

/// Asks an overlay page whether it holds something the user would lose (text typed and not sent, a voice
/// recording); the page answers with `shell:overlays-reclaim` (`web/src/overlays/surface.ts`).
pub const RECLAIM_QUERY: &str = "window.__codebotOverlayReclaim?.()";

pub trait Host {
    fn platform(&self) -> Platform;
    fn displays(&self) -> Vec<Display>;
    fn cursor(&self) -> Point;
    fn open(&self, spec: &OpenSpec) -> Result<(), String>;
    fn close(&self, label: &str);
    fn exists(&self, label: &str) -> bool;
    fn bounds(&self, label: &str) -> Option<Rect>;
    fn set_bounds(&self, label: &str, bounds: Rect, display: Option<&Display>);
    fn show_inactive(&self, label: &str);
    fn move_top(&self, label: &str);
    fn hide(&self, label: &str);
    fn is_visible(&self, label: &str) -> bool;
    fn is_minimized(&self, label: &str) -> bool;
    fn set_pointer_through(&self, label: &str, through: bool);
    fn set_focusable(&self, label: &str, focusable: bool);
    fn focus(&self, label: &str, kind: Option<WindowKind>);
    fn is_focused(&self, label: &str) -> bool;
    fn focused_window(&self) -> Option<String>;
    fn set_shape(&self, label: &str, rects: &[Rect], scale_factor: f64);
    fn zoom(&self, label: &str) -> f64;
    fn set_zoom(&self, label: &str, zoom: f64);
    fn send(&self, label: &str, channel: &str, value: Value) -> bool;
    fn eval(&self, label: &str, script: &str);
    fn main_window(&self) -> Option<String>;
    fn main_bounds(&self) -> Option<Rect>;
    fn ensure_main_window(&self) -> Result<String, String>;
    fn present_main_window(&self, label: &str);
    fn follow_main_window(&self, label: &str);
    fn haptic(&self);
    fn schedule(&self, delay_ms: u64, timer: Timer);
    /// `browser.setPictureInPictureWindow`: the browser's page shows in this Picture in Picture window, or in none.
    fn set_picture_in_picture_target(&self, label: Option<&str>);
}

pub const MAIN_LABEL: &str = "main";

#[cfg(test)]
pub mod fake {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct FakeWindow {
        pub bounds: Rect,
        pub visible: bool,
        pub focused: bool,
        pub focusable: bool,
        pub through: Option<bool>,
        pub shape: Option<Vec<Rect>>,
        pub zoom: f64,
        pub minimized: bool,
        pub spec: Option<OpenSpec>,
    }

    pub struct FakeHost {
        pub platform: Platform,
        pub displays: RefCell<Vec<Display>>,
        pub cursor: RefCell<Point>,
        pub windows: RefCell<BTreeMap<String, FakeWindow>>,
        pub sent: RefCell<Vec<(String, String, Value)>>,
        pub log: RefCell<Vec<String>>,
        pub timers: RefCell<Vec<(u64, Timer)>>,
        pub fail_open: RefCell<bool>,
        pub haptics: RefCell<u32>,
        pub main_creatable: RefCell<bool>,
    }

    impl FakeHost {
        pub fn new(platform: Platform, displays: Vec<Display>) -> Self {
            Self {
                platform,
                displays: RefCell::new(displays),
                cursor: RefCell::new(Point::default()),
                windows: RefCell::new(BTreeMap::new()),
                sent: RefCell::new(Vec::new()),
                log: RefCell::new(Vec::new()),
                timers: RefCell::new(Vec::new()),
                fail_open: RefCell::new(false),
                haptics: RefCell::new(0),
                main_creatable: RefCell::new(true),
            }
        }

        pub fn with_main(self, bounds: Rect) -> Self {
            self.windows.borrow_mut().insert(
                MAIN_LABEL.into(),
                FakeWindow { bounds, visible: true, focusable: true, zoom: 1.0, ..FakeWindow::default() },
            );
            self
        }

        pub fn window(&self, label: &str) -> FakeWindow {
            self.windows.borrow().get(label).cloned().unwrap_or_else(|| panic!("no window {label}"))
        }

        pub fn labels(&self) -> Vec<String> {
            self.windows.borrow().keys().filter(|label| label.as_str() != MAIN_LABEL).cloned().collect()
        }

        pub fn sent_to(&self, label: &str, channel: &str) -> Vec<Value> {
            self.sent.borrow().iter().filter(|(l, c, _)| l == label && c == channel).map(|(_, _, v)| v.clone()).collect()
        }

        pub fn clear_sent(&self) {
            self.sent.borrow_mut().clear();
        }

        pub fn take_timers(&self) -> Vec<(u64, Timer)> {
            std::mem::take(&mut *self.timers.borrow_mut())
        }

        pub fn focus_only(&self, label: Option<&str>) {
            for (name, window) in self.windows.borrow_mut().iter_mut() {
                window.focused = Some(name.as_str()) == label;
            }
        }

        fn edit(&self, label: &str, change: impl FnOnce(&mut FakeWindow)) {
            if let Some(window) = self.windows.borrow_mut().get_mut(label) {
                change(window);
            }
        }
    }

    impl Host for FakeHost {
        fn platform(&self) -> Platform {
            self.platform
        }
        fn displays(&self) -> Vec<Display> {
            self.displays.borrow().clone()
        }
        fn cursor(&self) -> Point {
            *self.cursor.borrow()
        }
        fn open(&self, spec: &OpenSpec) -> Result<(), String> {
            self.log.borrow_mut().push(format!("open {}", spec.label));
            if *self.fail_open.borrow() {
                return Err("load failed".into());
            }
            self.windows.borrow_mut().insert(
                spec.label.clone(),
                FakeWindow { bounds: spec.bounds, zoom: 1.0, spec: Some(spec.clone()), ..FakeWindow::default() },
            );
            Ok(())
        }
        fn close(&self, label: &str) {
            self.log.borrow_mut().push(format!("close {label}"));
            self.windows.borrow_mut().remove(label);
        }
        fn exists(&self, label: &str) -> bool {
            self.windows.borrow().contains_key(label)
        }
        fn bounds(&self, label: &str) -> Option<Rect> {
            self.windows.borrow().get(label).map(|window| window.bounds)
        }
        fn set_bounds(&self, label: &str, bounds: Rect, _display: Option<&Display>) {
            self.log.borrow_mut().push(format!("bounds {label} {} {} {} {}", bounds.x, bounds.y, bounds.width, bounds.height));
            self.edit(label, |window| window.bounds = bounds);
        }
        fn show_inactive(&self, label: &str) {
            self.log.borrow_mut().push(format!("show {label}"));
            self.edit(label, |window| window.visible = true);
        }
        fn move_top(&self, label: &str) {
            self.log.borrow_mut().push(format!("top {label}"));
        }
        fn hide(&self, label: &str) {
            self.log.borrow_mut().push(format!("hide {label}"));
            self.edit(label, |window| window.visible = false);
        }
        fn is_visible(&self, label: &str) -> bool {
            self.windows.borrow().get(label).is_some_and(|window| window.visible)
        }
        fn is_minimized(&self, label: &str) -> bool {
            self.windows.borrow().get(label).is_some_and(|window| window.minimized)
        }
        fn set_pointer_through(&self, label: &str, through: bool) {
            self.edit(label, |window| window.through = Some(through));
        }
        fn set_focusable(&self, label: &str, focusable: bool) {
            self.edit(label, |window| window.focusable = focusable);
        }
        fn focus(&self, label: &str, _kind: Option<WindowKind>) {
            self.log.borrow_mut().push(format!("focus {label}"));
            self.focus_only(Some(label));
        }
        fn is_focused(&self, label: &str) -> bool {
            self.windows.borrow().get(label).is_some_and(|window| window.focused)
        }
        fn focused_window(&self) -> Option<String> {
            self.windows.borrow().iter().find(|(_, window)| window.focused).map(|(label, _)| label.clone())
        }
        fn set_shape(&self, label: &str, rects: &[Rect], _scale_factor: f64) {
            self.edit(label, |window| window.shape = Some(rects.to_vec()));
        }
        fn zoom(&self, label: &str) -> f64 {
            self.windows.borrow().get(label).map_or(1.0, |window| window.zoom)
        }
        fn set_zoom(&self, label: &str, zoom: f64) {
            self.edit(label, |window| window.zoom = zoom);
        }
        fn send(&self, label: &str, channel: &str, value: Value) -> bool {
            if !self.exists(label) {
                return false;
            }
            self.sent.borrow_mut().push((label.into(), channel.into(), value));
            true
        }
        fn eval(&self, label: &str, script: &str) {
            self.log.borrow_mut().push(format!("eval {label} {script}"));
        }
        fn main_window(&self) -> Option<String> {
            self.exists(MAIN_LABEL).then(|| MAIN_LABEL.to_owned())
        }
        fn main_bounds(&self) -> Option<Rect> {
            self.bounds(MAIN_LABEL)
        }
        fn ensure_main_window(&self) -> Result<String, String> {
            if !self.exists(MAIN_LABEL) {
                if !*self.main_creatable.borrow() {
                    return Err("The CodeBot window is unavailable.".into());
                }
                self.windows.borrow_mut().insert(
                    MAIN_LABEL.into(),
                    FakeWindow { bounds: Rect::new(100, 100, 1200, 820), visible: true, zoom: 1.0, ..FakeWindow::default() },
                );
            }
            Ok(MAIN_LABEL.into())
        }
        fn present_main_window(&self, label: &str) {
            self.log.borrow_mut().push(format!("present {label}"));
        }
        fn follow_main_window(&self, label: &str) {
            self.log.borrow_mut().push(format!("follow {label}"));
        }
        fn haptic(&self) {
            *self.haptics.borrow_mut() += 1;
        }
        fn schedule(&self, delay_ms: u64, timer: Timer) {
            self.timers.borrow_mut().push((delay_ms, timer));
        }
        fn set_picture_in_picture_target(&self, label: Option<&str>) {
            self.log.borrow_mut().push(format!("pip-target {}", label.unwrap_or("none")));
        }
    }
}
