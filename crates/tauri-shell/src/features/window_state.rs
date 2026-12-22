//! The main window's place on the screens: port of `src/main/main-window-state.ts`.
//!
//! The file is the Electron app's own (`codebot-main-window-state-v1.json`: `{version: 1, x, y, width, height}`, logical
//! points), so a profile keeps its window place across the two shells. As in Electron only the normal bounds are kept
//! (`getNormalBounds`): bounds of a maximized, full screen or minimized window are not recorded, and the start places
//! the window by the last normal bounds. Moves and resizes are written 250 ms after the last one, one write at a time;
//! the quit writes the newest bounds at once.
//!
//! Placement (`resolveMainWindowBounds`): the work area that overlaps the saved bounds most takes the window, clamped
//! into it and no smaller than the minimum size; without an overlap (a display was removed) or without saved bounds,
//! the window is centred on the work area of the display under the pointer at the default size.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::Manager;

/// `MAIN_WINDOW_STATE_FILE` in `src/main/index.ts`.
pub const MAIN_WINDOW_STATE_FILE: &str = "codebot-main-window-state-v1.json";
/// `BOUNDS_WRITE_DELAY_MS`.
pub const WRITE_DELAY: Duration = Duration::from_millis(250);
/// The default and minimum sizes of `createWindow` (`windowMinimumSize({minWidth: 960, minHeight: 640})`).
pub const DEFAULT_SIZE: Size = Size { width: 1200, height: 820 };
pub const MINIMUM_SIZE: Size = Size { width: 960, height: 640 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

/// Electron's `Rectangle` in logical points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    fn intersection_area(&self, other: &Rect) -> i64 {
        let width = (self.x + self.width).min(other.x + other.width) - self.x.max(other.x);
        let height = (self.y + self.height).min(other.y + other.height) - self.y.max(other.y);
        i64::from(width.max(0)) * i64::from(height.max(0))
    }
}

/// JavaScript's `Math.round` (halves round up).
pub fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// `readMainWindowBounds` after the file is read: version 1 with finite numbers and a positive size, rounded.
pub fn parse_bounds(text: &str) -> Option<Rect> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    if parsed.get("version") != Some(&json!(1)) {
        return None;
    }
    let number = |key: &str| parsed.get(key).and_then(Value::as_f64).filter(|value| value.is_finite());
    let (x, y, width, height) = (number("x")?, number("y")?, number("width")?, number("height")?);
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let round = |value: f64| js_round(value).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    Some(Rect::new(round(x), round(y), round(width), round(height)))
}

/// `readMainWindowBounds`: a missing file or bad JSON is no bounds; another read error is reported and is no bounds too.
pub fn read_bounds(path: &Path) -> Result<Option<Rect>, std::io::Error> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse_bounds(&text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// `writeMainWindowBounds`: `{version: 1, x, y, width, height}`, written atomically.
pub fn write_bounds(path: &Path, bounds: Rect) -> std::io::Result<()> {
    let value = json!({ "version": 1, "x": bounds.x, "y": bounds.y, "width": bounds.width, "height": bounds.height });
    crate::prefs::write_json_atomically(path, &value)
}

/// `resolveMainWindowBounds`.
pub fn resolve_bounds(stored: Option<Rect>, work_areas: &[Rect], current: Rect, default: Size, minimum: Size) -> Rect {
    let best = stored.and_then(|stored| {
        work_areas
            .iter()
            .map(|area| (area, stored.intersection_area(area)))
            .reduce(|best, next| if next.1 > best.1 { next } else { best })
    });
    let restore = best.is_some_and(|(_, overlap)| overlap > 0);
    let area = if restore { *best.map(|(area, _)| area).unwrap_or(&current) } else { current };
    let requested = stored.unwrap_or(Rect::new(0, 0, default.width, default.height));
    let width = requested.width.max(minimum.width).min(area.width);
    let height = requested.height.max(minimum.height).min(area.height);
    match stored {
        Some(stored) if restore => Rect::new(
            clamp(stored.x, area.x, area.x + area.width - width),
            clamp(stored.y, area.y, area.y + area.height - height),
            width,
            height,
        ),
        _ => Rect::new(
            js_round(f64::from(area.x) + f64::from(area.width - width) / 2.0) as i32,
            js_round(f64::from(area.y) + f64::from(area.height - height) / 2.0) as i32,
            width,
            height,
        ),
    }
}

/// `Math.min(Math.max(value, minimum), maximum)`: the maximum wins when it is below the minimum.
fn clamp(value: i32, minimum: i32, maximum: i32) -> i32 {
    value.max(minimum).min(maximum)
}

/// The bounds recorder (`createMainWindowBoundsRecorder`).
pub struct Recorder {
    path: PathBuf,
    state: Mutex<RecorderState>,
    writes: Mutex<()>,
    delay: Duration,
}

#[derive(Default)]
struct RecorderState {
    bounds: Option<Rect>,
    generation: u64,
}

impl Recorder {
    pub fn new(path: PathBuf) -> Arc<Self> {
        Self::with_delay(path, WRITE_DELAY)
    }

    pub fn with_delay(path: PathBuf, delay: Duration) -> Arc<Self> {
        Arc::new(Self { path, state: Mutex::new(RecorderState::default()), writes: Mutex::new(()), delay })
    }

    /// `restoreMainWindowBounds`: the saved bounds become the current ones.
    pub fn restore(&self) -> Option<Rect> {
        let restored = read_bounds(&self.path).unwrap_or_else(|error| {
            tracing::error!(%error, "Unable to restore the main window position");
            None
        });
        self.lock().bounds = restored;
        restored
    }

    /// `currentMainWindowBounds`.
    pub fn current(&self) -> Option<Rect> {
        self.lock().bounds
    }

    /// `rememberMainWindowBounds`: keep these bounds and write them after the delay, unless newer bounds come first.
    pub fn remember(self: &Arc<Self>, bounds: Rect) {
        let generation = {
            let mut state = self.lock();
            state.bounds = Some(bounds);
            state.generation += 1;
            state.generation
        };
        let recorder = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(recorder.delay);
            if recorder.lock().generation == generation {
                recorder.write_current();
            }
        });
    }

    /// `flushMainWindowBounds`: the newest bounds (from the window when it still has normal bounds), written now.
    pub fn flush(&self, window_bounds: Option<Rect>) {
        {
            let mut state = self.lock();
            if let Some(bounds) = window_bounds {
                state.bounds = Some(bounds);
            }
            state.generation += 1;
        }
        self.write_current();
    }

    fn write_current(&self) {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(|e| e.into_inner());
        let Some(bounds) = self.current() else { return };
        if let Err(error) = write_bounds(&self.path, bounds) {
            tracing::error!(%error, "Unable to save the main window position");
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RecorderState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A display in Electron's logical points (`screen.getAllDisplays()`), with its device pixels. Tauri gives device
/// pixels; each display's logical place is its device place at its own scale (exact on macOS, where a point is the
/// device place divided by the scale, and Electron's rule for side-by-side displays on Windows).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub bounds: Rect,
    pub work_area: Rect,
    pub scale: f64,
    pub physical_origin: (i32, i32),
}

impl Screen {
    pub fn from_monitor(monitor: &tauri::Monitor) -> Self {
        let scale = if monitor.scale_factor() > 0.0 { monitor.scale_factor() } else { 1.0 };
        let logical = |value: i32| js_round(f64::from(value) / scale) as i32;
        let length = |value: u32| js_round(f64::from(value) / scale) as i32;
        let (position, size, work) = (monitor.position(), monitor.size(), monitor.work_area());
        Self {
            bounds: Rect::new(logical(position.x), logical(position.y), length(size.width), length(size.height)),
            work_area: Rect::new(
                logical(position.x) + logical(work.position.x - position.x),
                logical(position.y) + logical(work.position.y - position.y),
                length(work.size.width),
                length(work.size.height),
            ),
            scale,
            physical_origin: (position.x, position.y),
        }
    }

    /// A logical point of this display in device pixels.
    pub fn to_physical(self, x: i32, y: i32) -> (i32, i32) {
        (
            self.physical_origin.0 + js_round(f64::from(x - self.bounds.x) * self.scale) as i32,
            self.physical_origin.1 + js_round(f64::from(y - self.bounds.y) * self.scale) as i32,
        )
    }

    /// A device-pixel point of this display in logical points.
    pub fn to_logical(self, x: f64, y: f64) -> (f64, f64) {
        (
            f64::from(self.bounds.x) + (x - f64::from(self.physical_origin.0)) / self.scale,
            f64::from(self.bounds.y) + (y - f64::from(self.physical_origin.1)) / self.scale,
        )
    }

    fn holds_physical(&self, x: f64, y: f64) -> bool {
        let (left, top) = (f64::from(self.physical_origin.0), f64::from(self.physical_origin.1));
        let (width, height) = (f64::from(self.bounds.width) * self.scale, f64::from(self.bounds.height) * self.scale);
        x >= left && y >= top && x < left + width && y < top + height
    }

    fn distance_to(&self, x: f64, y: f64) -> f64 {
        let bounds = self.bounds;
        let dx = (f64::from(bounds.x) - x).max(0.0).max(x - f64::from(bounds.x + bounds.width));
        let dy = (f64::from(bounds.y) - y).max(0.0).max(y - f64::from(bounds.y + bounds.height));
        dx.hypot(dy)
    }
}

/// `screen.getDisplayNearestPoint(point)` for a logical point.
pub fn nearest_screen(screens: &[Screen], x: f64, y: f64) -> Option<&Screen> {
    screens.iter().min_by(|a, b| a.distance_to(x, y).total_cmp(&b.distance_to(x, y)))
}

/// The display that holds most of `rect` (else the nearest to its corner).
pub fn screen_for(screens: &[Screen], rect: Rect) -> Option<&Screen> {
    screens
        .iter()
        .map(|screen| (screen, rect.intersection_area(&screen.bounds)))
        .filter(|(_, overlap)| *overlap > 0)
        .reduce(|best, next| if next.1 > best.1 { next } else { best })
        .map(|(screen, _)| screen)
        .or_else(|| nearest_screen(screens, f64::from(rect.x), f64::from(rect.y)))
}

/// A device-pixel point in logical points: on the display whose device pixels hold it, else by the first display.
pub fn physical_to_logical(screens: &[Screen], x: f64, y: f64) -> (f64, f64) {
    screens
        .iter()
        .find(|screen| screen.holds_physical(x, y))
        .or_else(|| screens.first())
        .map_or((x, y), |screen| screen.to_logical(x, y))
}

fn screens(app: &tauri::AppHandle) -> Vec<Screen> {
    app.available_monitors().unwrap_or_default().iter().map(Screen::from_monitor).collect()
}

/// The pointer in logical points. tao gives it on macOS at the scale of the primary display, elsewhere in device
/// pixels of the virtual screen.
fn cursor(app: &tauri::AppHandle, screens: &[Screen]) -> Option<(f64, f64)> {
    let position = app.cursor_position().ok()?;
    if cfg!(target_os = "macos") {
        let scale = app.primary_monitor().ok().flatten().map_or(1.0, |monitor| monitor.scale_factor());
        return Some((position.x / scale, position.y / scale));
    }
    Some(physical_to_logical(screens, position.x, position.y))
}

/// `createWindow`'s bounds: the saved (or last) bounds back on their display, else centred on the pointer's display.
pub fn initial_bounds(app: &tauri::AppHandle, stored: Option<Rect>) -> Rect {
    bounds_for(app, stored, DEFAULT_SIZE, MINIMUM_SIZE)
}

pub fn bounds_for(app: &tauri::AppHandle, stored: Option<Rect>, default: Size, minimum: Size) -> Rect {
    let screens = screens(app);
    let areas: Vec<Rect> = screens.iter().map(|screen| screen.work_area).collect();
    let pointer = cursor(app, &screens);
    let current = pointer
        .and_then(|(x, y)| nearest_screen(&screens, x, y))
        .or_else(|| screens.first())
        .map_or(Rect::new(0, 0, default.width, default.height), |screen| screen.work_area);
    resolve_bounds(stored, &areas, current, default, minimum)
}

/// `window.getNormalBounds()` as far as Tauri can tell: the frame of a normal window in logical points; none while it
/// is maximized, full screen or minimized (the last normal bounds then stay).
pub fn window_bounds(window: &tauri::WebviewWindow) -> Option<Rect> {
    if window.is_maximized().unwrap_or(false) || window.is_fullscreen().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
        return None;
    }
    let position = window.outer_position().ok()?;
    let size = window.outer_size().ok()?;
    let screen = window.current_monitor().ok().flatten().map(|monitor| Screen::from_monitor(&monitor))?;
    let (x, y) = screen.to_logical(f64::from(position.x), f64::from(position.y));
    let length = |value: u32| js_round(f64::from(value) / screen.scale) as i32;
    Some(Rect::new(js_round(x) as i32, js_round(y) as i32, length(size.width), length(size.height)))
}

/// Puts a built window at `bounds` in device pixels (Windows and Linux: a logical place given to the builder is at the
/// scale of the primary display). The frame is outside the inner size there, so the inner size is the frame minus it.
pub fn place(window: &tauri::WebviewWindow, bounds: Rect) {
    if cfg!(target_os = "macos") {
        return;
    }
    let screens = screens(window.app_handle());
    let Some(screen) = screen_for(&screens, bounds) else { return };
    let (x, y) = screen.to_physical(bounds.x, bounds.y);
    let width = js_round(f64::from(bounds.width) * screen.scale) as i32;
    let height = js_round(f64::from(bounds.height) * screen.scale) as i32;
    let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    let (Ok(outer), Ok(inner)) = (window.outer_size(), window.inner_size()) else { return };
    let frame_width = i64::from(outer.width) - i64::from(inner.width);
    let frame_height = i64::from(outer.height) - i64::from(inner.height);
    let inner_width = (i64::from(width) - frame_width).max(1) as u32;
    let inner_height = (i64::from(height) - frame_height).max(1) as u32;
    let _ = window.set_size(tauri::PhysicalSize::new(inner_width, inner_height));
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: Size = DEFAULT_SIZE;
    const MINIMUM: Size = MINIMUM_SIZE;

    #[test]
    fn the_file_format_is_the_electron_one() {
        assert_eq!(
            parse_bounds(r#"{"version":1,"x":10.4,"y":-20.5,"width":1300.6,"height":900}"#),
            Some(Rect::new(10, -20, 1301, 900))
        );
        for refused in [
            r#"{"version":2,"x":1,"y":1,"width":1,"height":1}"#,
            r#"{"x":1,"y":1,"width":1,"height":1}"#,
            r#"{"version":1,"x":"1","y":1,"width":1,"height":1}"#,
            r#"{"version":1,"x":1,"y":1,"width":0,"height":1}"#,
            r#"{"version":1,"x":1,"y":1,"width":1,"height":-4}"#,
            r#"{"version":1,"x":1,"y":1,"width":1}"#,
            "[]",
            "not json",
        ] {
            assert_eq!(parse_bounds(refused), None, "{refused}");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MAIN_WINDOW_STATE_FILE);
        assert_eq!(read_bounds(&path).unwrap(), None, "a missing file is no bounds");
        write_bounds(&path, Rect::new(-1440, 25, 1200, 820)).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            json!({"version": 1, "x": -1440, "y": 25, "width": 1200, "height": 820})
        );
        assert_eq!(read_bounds(&path).unwrap(), Some(Rect::new(-1440, 25, 1200, 820)));
    }

    #[test]
    fn saved_bounds_return_to_their_display() {
        let laptop = Rect::new(0, 25, 1440, 875);
        let monitor = Rect::new(1440, -200, 2560, 1415);
        let areas = [laptop, monitor];
        let stored = Rect::new(1600, 0, 1400, 900);
        assert_eq!(resolve_bounds(Some(stored), &areas, laptop, DEFAULT, MINIMUM), stored);
        assert_eq!(
            resolve_bounds(Some(Rect::new(3900, -400, 1400, 900)), &areas, laptop, DEFAULT, MINIMUM),
            Rect::new(2600, -200, 1400, 900),
            "clamped into the work area it overlaps most"
        );
        assert_eq!(
            resolve_bounds(Some(Rect::new(1300, 100, 400, 300)), &areas, laptop, DEFAULT, MINIMUM),
            Rect::new(1440, 100, 960, 640),
            "grown to the minimum size, then clamped"
        );
        assert_eq!(
            resolve_bounds(Some(Rect::new(100, 100, 3000, 3000)), &[laptop], laptop, DEFAULT, MINIMUM),
            Rect::new(0, 25, 1440, 875),
            "never larger than the work area"
        );
        assert_eq!(
            resolve_bounds(Some(Rect::new(100, 100, 3000, 3000)), &areas, laptop, DEFAULT, MINIMUM),
            Rect::new(1440, -200, 2560, 1415),
            "the larger overlap wins"
        );
    }

    #[test]
    fn without_an_overlap_the_window_is_centred_where_the_pointer_is() {
        let laptop = Rect::new(0, 25, 1440, 875);
        let monitor = Rect::new(1440, -200, 2560, 1415);
        assert_eq!(
            resolve_bounds(None, &[laptop, monitor], monitor, DEFAULT, MINIMUM),
            Rect::new(2120, 98, 1200, 820)
        );
        assert_eq!(
            resolve_bounds(Some(Rect::new(9000, 9000, 1000, 700)), &[laptop], laptop, DEFAULT, MINIMUM),
            Rect::new(220, 113, 1000, 700),
            "the saved size stays, the place does not"
        );
        assert_eq!(
            resolve_bounds(None, &[], Rect::new(0, 0, 800, 600), DEFAULT, MINIMUM),
            Rect::new(0, 0, 800, 600),
            "a small screen gets the whole work area"
        );
        assert_eq!(
            resolve_bounds(None, &[], Rect::new(0, 0, 1201, 821), DEFAULT, MINIMUM),
            Rect::new(1, 1, 1200, 820),
            "Math.round of the centre"
        );
    }

    #[test]
    fn the_recorder_writes_after_the_delay_and_on_flush() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MAIN_WINDOW_STATE_FILE);
        let recorder = Recorder::with_delay(path.clone(), Duration::from_millis(40));
        assert_eq!(recorder.restore(), None);
        recorder.remember(Rect::new(1, 2, 1000, 700));
        recorder.remember(Rect::new(3, 4, 1000, 700));
        assert!(!path.exists(), "nothing before the delay");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while read_bounds(&path).unwrap() != Some(Rect::new(3, 4, 1000, 700)) {
            assert!(std::time::Instant::now() < deadline, "the delayed write did not come");
            std::thread::sleep(Duration::from_millis(10));
        }
        recorder.remember(Rect::new(5, 6, 1000, 700));
        recorder.flush(Some(Rect::new(7, 8, 1100, 800)));
        assert_eq!(read_bounds(&path).unwrap(), Some(Rect::new(7, 8, 1100, 800)), "the flush writes at once");
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(read_bounds(&path).unwrap(), Some(Rect::new(7, 8, 1100, 800)), "an older delayed write is dropped");
        recorder.flush(None);
        assert_eq!(read_bounds(&path).unwrap(), Some(Rect::new(7, 8, 1100, 800)));
        let restored = Recorder::with_delay(path, Duration::from_millis(40));
        assert_eq!(restored.restore(), Some(Rect::new(7, 8, 1100, 800)));
        assert_eq!(restored.current(), Some(Rect::new(7, 8, 1100, 800)));
    }

    #[test]
    fn displays_convert_between_device_pixels_and_points() {
        let laptop = Screen { bounds: Rect::new(0, 0, 1440, 900), work_area: Rect::new(0, 25, 1440, 875), scale: 2.0, physical_origin: (0, 0) };
        let monitor = Screen {
            bounds: Rect::new(1920, -200, 2560, 1440),
            work_area: Rect::new(1920, -200, 2560, 1400),
            scale: 1.5,
            physical_origin: (2880, -300),
        };
        let screens = [laptop, monitor];
        assert_eq!(monitor.to_physical(2000, -100), (3000, -150));
        assert_eq!(monitor.to_logical(3000.0, -150.0), (2000.0, -100.0));
        assert_eq!(physical_to_logical(&screens, 100.0, 50.0), (50.0, 25.0));
        assert_eq!(physical_to_logical(&screens, 3000.0, -150.0), (2000.0, -100.0));
        assert_eq!(screen_for(&screens, Rect::new(1800, 0, 1200, 800)), Some(&monitor), "most of it is on the monitor");
        assert_eq!(screen_for(&screens, Rect::new(-5000, 0, 10, 10)), Some(&laptop), "no overlap: the nearest");
        assert_eq!(nearest_screen(&screens, 5000.0, 0.0), Some(&monitor));
        assert_eq!(nearest_screen(&screens, 10.0, 10.0), Some(&laptop));
        assert_eq!(nearest_screen(&[], 0.0, 0.0), None);
    }

    #[test]
    fn the_file_name_and_sizes_are_the_electron_ones() {
        let read = |file: &str| std::fs::read_to_string(format!("{}/../../src/main/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert!(read("index.ts").contains(&format!("const MAIN_WINDOW_STATE_FILE = \"{MAIN_WINDOW_STATE_FILE}\";")));
        let window = read("main-window.ts");
        assert!(window.contains("{ width: 1200, height: 820 }"));
        assert!(window.contains("windowMinimumSize({ minWidth: 960, minHeight: 640 })"));
        assert!(read("main-window-state.ts").contains("const BOUNDS_WRITE_DELAY_MS = 250;"));
    }
}
