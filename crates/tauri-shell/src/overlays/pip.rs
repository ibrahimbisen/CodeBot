//! Browser Picture in Picture: one small floating window with the browser page and its hover controls, ported from
//! `BrowserPictureInPicture` (src/main/browser-picture-in-picture.ts). Electron puts the controls in a second web view
//! on top of the page; here both pages are mounted in one document (`web/src/overlays/surface.ts`), so the window
//! has one web view and the controls layer is the top 30 points of it.
use serde_json::{Value, json};

use super::geometry::{Bounds, Rect, pip_bounds};
use super::host::{Host, OpenSpec, Surface, Timer};

pub const LABEL_PREFIX: &str = "pip-";
pub const CHANNEL_EVENT: &str = "browser:picture-in-picture-event";
pub const HOVER_POLL_MS: u64 = 150;
pub const TITLE: &str = "CodeBot Browser";
pub const DARK_BACKGROUND: (u8, u8, u8) = (0x11, 0x14, 0x15);
pub const LIGHT_BACKGROUND: (u8, u8, u8) = (0xf5, 0xf5, 0xf6);
pub const HOVER_CLASS: &str = "browser-pip-window-hover";

/// The live view of a remote server's browser (`BrowserPictureInPictureLiveView`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveView {
    pub clipboard: bool,
}

pub struct PictureInPicture {
    label: Option<String>,
    next_window: u64,
    loaded: bool,
    closing: bool,
    controls_visible: bool,
    hover_generation: u64,
}

impl Default for PictureInPicture {
    fn default() -> Self {
        Self::new()
    }
}

impl PictureInPicture {
    pub fn new() -> Self {
        Self { label: None, next_window: 1, loaded: false, closing: false, controls_visible: false, hover_generation: 0 }
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.label.is_some()
    }

    /// The label of the open window. Every window gets a new label, so a new window never meets the old one while
    /// it is still being destroyed.
    #[cfg(test)]
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub fn owns(&self, label: &str) -> bool {
        self.label.as_deref() == Some(label)
    }

    fn live_label(&self, host: &dyn Host) -> Option<String> {
        self.label.clone().filter(|label| host.exists(label))
    }

    /// The page query: `view=live` (and `clipboard=1`) for the live view of a remote server.
    pub fn query(live: Option<LiveView>) -> String {
        let mut query = "&surface=browser-pip".to_owned();
        if let Some(live) = live {
            query.push_str("&view=live");
            if live.clipboard {
                query.push_str("&clipboard=1");
            }
        }
        query
    }

    /// `open`: an open window comes to the front; a new one opens at the saved bounds (kept on a display and within
    /// the limits) and shows when its page has loaded.
    pub fn open(&mut self, host: &dyn Host, saved: Option<Bounds>, live: Option<LiveView>) -> Result<Value, String> {
        if let Some(label) = self.live_label(host) {
            host.show_inactive(&label);
            host.move_top(&label);
            return Ok(host.bounds(&label).map_or(Value::Null, Rect::to_json));
        }
        let main = host.main_bounds().map_or(Bounds { x: 0.0, y: 0.0, width: 1200.0, height: 820.0 }, Bounds::from_rect);
        let areas: Vec<Bounds> = host.displays().iter().map(|display| Bounds::from_rect(display.work_area)).collect();
        let bounds = pip_bounds(saved, main, &areas);
        let display = host.displays().into_iter().find(|display| display.work_area.intersection_area(&bounds) > 0);
        let label = format!("{LABEL_PREFIX}{}", self.next_window);
        self.next_window += 1;
        let spec = OpenSpec {
            label: label.clone(),
            surface: Surface::PictureInPicture,
            bounds,
            display,
            query: Self::query(live),
            kind: None,
        };
        self.label = Some(label.clone());
        self.loaded = false;
        self.closing = false;
        if let Err(error) = host.open(&spec) {
            self.label = None;
            if host.exists(&label) {
                host.close(&label);
            }
            return Err(error);
        }
        host.set_picture_in_picture_target(Some(&label));
        Ok(bounds.to_json())
    }

    /// The page has loaded: start the hover tracking and show the window without taking the focus.
    pub fn on_loaded(&mut self, host: &dyn Host, label: &str) {
        if !self.owns(label) || self.loaded || !host.exists(label) {
            return;
        }
        self.loaded = true;
        self.start_hover(host);
        host.show_inactive(label);
        host.move_top(label);
    }

    fn start_hover(&mut self, host: &dyn Host) {
        self.stop_hover();
        self.hover_tick(host, self.hover_generation);
    }

    fn stop_hover(&mut self) {
        self.hover_generation += 1;
        self.controls_visible = false;
    }

    /// One poll of the hover tracking: the controls show while the pointer is over the window.
    pub fn hover_tick(&mut self, host: &dyn Host, generation: u64) {
        if generation != self.hover_generation {
            return;
        }
        let Some(label) = self.live_label(host) else {
            self.stop_hover();
            return;
        };
        if let Some(bounds) = host.bounds(&label) {
            let visible = bounds.contains(host.cursor());
            if visible != self.controls_visible {
                self.controls_visible = visible;
                host.eval(
                    &label,
                    &format!("document.documentElement.classList.toggle({HOVER_CLASS:?}, {visible})"),
                );
            }
        }
        host.schedule(HOVER_POLL_MS, Timer::PipHover { generation });
    }

    /// `move` and `resize`: the main window keeps the bounds for the next time.
    pub fn on_bounds_changed(&self, host: &dyn Host, label: &str) {
        if !self.owns(label) {
            return;
        }
        if let Some(bounds) = host.bounds(label) {
            self.emit(host, json!({ "type": "bounds-changed", "bounds": bounds.to_json() }));
        }
    }

    /// `closed`: a window closed by the system (not by the app) tells the main window it is hidden.
    pub fn on_closed(&mut self, host: &dyn Host, label: &str) {
        if !self.owns(label) {
            return;
        }
        self.stop_hover();
        self.label = None;
        self.loaded = false;
        host.set_picture_in_picture_target(None);
        if !self.closing {
            self.emit(host, json!({ "type": "hide" }));
        }
        self.closing = false;
    }

    /// `dock`: back into the main window.
    pub fn dock(&mut self, host: &dyn Host) {
        self.finish(host, "dock");
    }

    /// `hide`: the close button of the controls.
    pub fn hide(&mut self, host: &dyn Host) {
        self.finish(host, "hide");
    }

    pub fn on_renderer_gone(&mut self, host: &dyn Host, label: &str) {
        if self.owns(label) {
            self.finish(host, "hide");
        }
    }

    /// `close` (also `destroy`): no event.
    pub fn close(&mut self, host: &dyn Host) {
        let Some(label) = self.live_label(host) else { return };
        self.closing = true;
        self.stop_hover();
        host.set_picture_in_picture_target(None);
        host.close(&label);
        self.label = None;
        self.loaded = false;
    }

    fn finish(&mut self, host: &dyn Host, kind: &str) {
        if let Some(label) = self.live_label(host) {
            self.closing = true;
            self.stop_hover();
            host.set_picture_in_picture_target(None);
            host.close(&label);
            self.label = None;
            self.loaded = false;
        }
        self.emit(host, json!({ "type": kind }));
    }

    fn emit(&self, host: &dyn Host, event: Value) {
        if let Some(main) = host.main_window() {
            host.send(&main, CHANNEL_EVENT, event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::geometry::{Display, Point};
    use super::super::host::Platform;
    use super::super::host::fake::FakeHost;
    use super::*;

    fn displays() -> Vec<Display> {
        vec![
            Display {
                id: 1,
                label: "Built-in".into(),
                bounds: Rect::new(0, 0, 1512, 982),
                work_area: Rect::new(0, 25, 1512, 957),
                scale_factor: 2.0,
                internal: true,
                primary: true,
                physical_origin: (0, 0),
            },
            Display {
                id: 2,
                label: "External".into(),
                bounds: Rect::new(1512, 0, 2560, 1440),
                work_area: Rect::new(1512, 0, 2560, 1415),
                scale_factor: 1.0,
                internal: false,
                primary: false,
                physical_origin: (3024, 0),
            },
        ]
    }

    const LABEL: &str = "pip-1";

    fn host() -> FakeHost {
        FakeHost::new(Platform::Mac, displays()).with_main(Rect::new(1600, 100, 1200, 820))
    }

    #[test]
    fn it_opens_in_the_corner_and_shows_when_loaded() {
        let host = host();
        let mut pip = PictureInPicture::new();
        let bounds = pip.open(&host, None, None).unwrap();
        assert_eq!(bounds, json!({ "x": 3636, "y": 1099, "width": 420, "height": 300 }));
        let window = host.window(LABEL);
        assert!(!window.visible);
        let spec = window.spec.unwrap();
        assert_eq!(spec.query, "&surface=browser-pip");
        assert_eq!(spec.display.map(|display| display.id), Some(2));
        pip.on_loaded(&host, LABEL);
        assert!(host.window(LABEL).visible);
        assert_eq!(host.take_timers(), vec![(150, Timer::PipHover { generation: 1 })]);
    }

    #[test]
    fn an_open_window_comes_to_the_front() {
        let host = host();
        let mut pip = PictureInPicture::new();
        pip.open(&host, None, None).unwrap();
        host.log.borrow_mut().clear();
        let again = pip.open(&host, Some(Bounds { x: 10.0, y: 10.0, width: 300.0, height: 220.0 }), None).unwrap();
        assert_eq!(again["x"], 3636, "the open window keeps its place");
        assert_eq!(*host.log.borrow(), vec!["show pip-1", "top pip-1"]);
    }

    #[test]
    fn the_live_view_of_a_remote_server_is_in_the_query() {
        assert_eq!(PictureInPicture::query(Some(LiveView { clipboard: true })), "&surface=browser-pip&view=live&clipboard=1");
        assert_eq!(PictureInPicture::query(Some(LiveView { clipboard: false })), "&surface=browser-pip&view=live");
    }

    #[test]
    fn hover_shows_the_controls_once_per_change() {
        let host = host();
        let mut pip = PictureInPicture::new();
        pip.open(&host, None, None).unwrap();
        pip.on_loaded(&host, LABEL);
        let (_, Timer::PipHover { generation }) = host.take_timers()[0] else { panic!() };
        *host.cursor.borrow_mut() = Point { x: 3700.0, y: 1200.0 };
        pip.hover_tick(&host, generation);
        pip.hover_tick(&host, generation);
        let evals: Vec<String> = host.log.borrow().iter().filter(|line| line.starts_with("eval")).cloned().collect();
        assert_eq!(
            evals,
            vec![r#"eval pip-1 document.documentElement.classList.toggle("browser-pip-window-hover", true)"#]
        );
        pip.hide(&host);
        host.take_timers();
        pip.hover_tick(&host, generation);
        assert!(host.take_timers().is_empty(), "the tracking stops with the window");
    }

    #[test]
    fn dock_hide_and_close_tell_the_main_window() {
        let host = host();
        let mut pip = PictureInPicture::new();
        pip.open(&host, None, None).unwrap();
        pip.on_bounds_changed(&host, LABEL);
        pip.dock(&host);
        assert!(!host.exists(LABEL));
        pip.on_closed(&host, LABEL);
        pip.hide(&host);
        pip.open(&host, None, None).unwrap();
        assert_eq!(pip.label(), Some("pip-2"));
        pip.close(&host);
        pip.on_closed(&host, "pip-2");
        pip.open(&host, None, None).unwrap();
        host.close("pip-3");
        pip.on_closed(&host, "pip-3");
        assert_eq!(
            host.sent_to("main", CHANNEL_EVENT),
            vec![
                json!({ "type": "bounds-changed", "bounds": { "x": 3636, "y": 1099, "width": 420, "height": 300 } }),
                json!({ "type": "dock" }),
                json!({ "type": "hide" }),
                json!({ "type": "hide" }),
            ],
            "close sends nothing; a window closed by the system is hidden"
        );
    }

    /// `setPictureInPictureWindow`: the window on open, none on close, dock, hide and a close by the system.
    #[test]
    fn the_browser_page_follows_the_window() {
        let host = host();
        let mut pip = PictureInPicture::new();
        let targets = |host: &FakeHost| -> Vec<String> {
            host.log.borrow().iter().filter(|line| line.starts_with("pip-target")).cloned().collect()
        };
        pip.open(&host, None, None).unwrap();
        pip.open(&host, None, None).unwrap();
        assert_eq!(targets(&host), vec!["pip-target pip-1"], "an open window keeps the target");
        pip.dock(&host);
        pip.on_closed(&host, LABEL);
        pip.open(&host, None, None).unwrap();
        pip.hide(&host);
        pip.open(&host, None, None).unwrap();
        pip.close(&host);
        pip.open(&host, None, None).unwrap();
        host.close("pip-4");
        pip.on_closed(&host, "pip-4");
        assert_eq!(
            targets(&host),
            vec![
                "pip-target pip-1",
                "pip-target none",
                "pip-target pip-2",
                "pip-target none",
                "pip-target pip-3",
                "pip-target none",
                "pip-target pip-4",
                "pip-target none",
            ]
        );
        *host.fail_open.borrow_mut() = true;
        host.log.borrow_mut().clear();
        assert!(pip.open(&host, None, None).is_err());
        assert!(targets(&host).is_empty(), "a failed open sets no target");
    }

    #[test]
    fn a_dead_renderer_closes_the_window_and_tells_the_main_window() {
        let host = host();
        let mut pip = PictureInPicture::new();
        pip.open(&host, None, None).unwrap();
        pip.on_renderer_gone(&host, "island-1-1");
        assert!(host.exists(LABEL));
        pip.on_renderer_gone(&host, LABEL);
        assert!(!host.exists(LABEL));
        assert!(!pip.is_open());
        assert_eq!(host.sent_to("main", CHANNEL_EVENT), vec![json!({ "type": "hide" })]);
        pip.open(&host, None, None).unwrap();
        assert_eq!(pip.label(), Some("pip-2"));
    }

    #[test]
    fn a_failed_open_leaves_no_window() {
        let host = host();
        *host.fail_open.borrow_mut() = true;
        let mut pip = PictureInPicture::new();
        assert!(pip.open(&host, None, None).is_err());
        assert!(!pip.is_open());
    }
}
