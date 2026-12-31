//! The Dynamic Island windows: one transparent window at the top of each display, ported from
//! `DynamicIslandWindowController` (src/main/dynamic-island-window.ts). The main renderer publishes the presentation;
//! the island windows show it and send actions back.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use serde_json::{Value, json};

use super::contract::{IslandAction, IslandInteractive, IslandPreference};
use super::geometry::{
    Display, NotchSize, Rect, WindowKind, island_bounds, island_query, island_top, island_window_bounds,
    notch_size_for_display, primary,
};
use super::host::{Host, OpenSpec, Platform, RECLAIM_AFTER_MS, Surface, Timer};

/// `DYNAMIC_ISLAND_PREFERENCE_FILE` (application-services.ts): the same file as the Electron app.
pub const PREFERENCE_FILE: &str = "codebot-dynamic-island-preference-v1.json";
pub const COLLAPSE_SETTLE_MS: u64 = 700;
/// When a new island window first asks for the presentation, it gets the one it would have seen before; the
/// current one follows this long after (and again after [`CATCH_UP_LATE_MS`]), so its page notices new attention
/// and opens for it, as a window that was there all the time does.
pub const CATCH_UP_MS: u64 = 150;
pub const CATCH_UP_LATE_MS: u64 = 1500;
pub const LABEL_PREFIX: &str = "island-";

pub const CHANNEL_PRESENTATION: &str = "dynamic-island:presentation";
pub const CHANNEL_PREFERENCE: &str = "dynamic-island:preference";
pub const CHANNEL_GEOMETRY: &str = "dynamic-island:geometry";
pub const CHANNEL_ACTION: &str = "dynamic-island:action";
const REOPEN_MAX: usize = 3;
const REOPEN_WINDOW_MS: u64 = 60_000;

pub const TEXT_WINDOW_TEMPORARILY_UNAVAILABLE: &str = "The CodeBot window is temporarily unavailable.";

pub fn idle_presentation() -> Value {
    json!({ "serverId": "local", "mode": "idle" })
}

pub struct Island {
    kind: Option<WindowKind>,
    variant: String,
    preference_path: Option<PathBuf>,
    preference: IslandPreference,
    presentation: Value,
    windows: BTreeMap<u64, String>,
    interactive: HashSet<u64>,
    revealed: HashSet<u64>,
    notch_sizes: HashMap<u64, NotchSize>,
    collapses: HashMap<u64, u64>,
    timer_generation: u64,
    input_regions: HashMap<u64, Vec<Rect>>,
    applied_shapes: HashMap<String, String>,
    keyboard_return: HashMap<u64, Option<String>>,
    /// The displays whose island already took the key window for the keyboard. The page asks again (with
    /// `keyboard: true`) on each pointer or focus change; only the first ask takes the key window. A later ask, after
    /// the person clicked back into another window, must not take the keys of that window (the message box).
    keyboard_taken: HashSet<u64>,
    shown: HashSet<String>,
    reopens: Vec<u64>,
    next_window: u64,
    destroyed: bool,
    /// Memory: island windows open only while the island shows something, and close after showing nothing for
    /// `reclaim_ms`. The page shows nothing when the presentation is idle and the idle island is off
    /// (`visible()` in DynamicIslandSurface.tsx).
    reclaim_ms: u64,
    reclaims: HashMap<u64, u64>,
    /// The presentation that the missing windows would have seen last (`None` while every window is there).
    hidden_baseline: Option<Value>,
    /// New windows that must first see the baseline (by display).
    catch_up: HashMap<u64, Value>,
}

impl Island {
    pub fn new(kind: Option<WindowKind>, variant: &str, preference_path: Option<PathBuf>, defaults: IslandPreference) -> Self {
        Self {
            kind,
            variant: variant.into(),
            preference_path,
            preference: defaults,
            presentation: idle_presentation(),
            windows: BTreeMap::new(),
            interactive: HashSet::new(),
            revealed: HashSet::new(),
            notch_sizes: HashMap::new(),
            collapses: HashMap::new(),
            timer_generation: 0,
            input_regions: HashMap::new(),
            applied_shapes: HashMap::new(),
            keyboard_return: HashMap::new(),
            keyboard_taken: HashSet::new(),
            shown: HashSet::new(),
            reopens: Vec::new(),
            next_window: 1,
            destroyed: false,
            reclaim_ms: RECLAIM_AFTER_MS,
            reclaims: HashMap::new(),
            hidden_baseline: None,
            catch_up: HashMap::new(),
        }
    }

    /// The wait before a window that shows nothing closes (tests and the screenshot run make it short).
    pub fn set_reclaim_ms(&mut self, reclaim_ms: u64) {
        self.reclaim_ms = reclaim_ms;
    }

    /// Whether the island page shows anything: `presentation.mode !== "idle" || preference.idleVisible`.
    pub fn visible(&self) -> bool {
        self.presentation.get("mode").and_then(Value::as_str) != Some("idle") || self.preference.idle_visible
    }

    /// `initialize`: the stored preference (a missing or broken file gives the defaults; another read error is
    /// returned and the defaults stay).
    pub fn initialize(&mut self) -> Result<(), String> {
        let Some(path) = &self.preference_path else { return Ok(()) };
        match std::fs::read_to_string(path) {
            Ok(text) => {
                if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                    self.preference = IslandPreference::from_file(&parsed, &self.preference);
                }
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub fn preference(&self) -> &IslandPreference {
        &self.preference
    }

    pub fn available(&self) -> bool {
        self.kind.is_some()
    }

    pub fn presentation(&self) -> &Value {
        &self.presentation
    }

    pub fn is_island(&self, label: &str) -> bool {
        self.windows.values().any(|window| window == label)
    }

    fn display_of(&self, label: &str) -> Option<u64> {
        self.windows.iter().find(|(_, window)| window.as_str() == label).map(|(display, _)| *display)
    }

    fn notch_size(&self, display: &Display) -> Option<NotchSize> {
        if self.kind == Some(WindowKind::Panel) { notch_size_for_display(display, true) } else { None }
    }

    fn island_bounds(&self, display: &Display) -> Rect {
        island_bounds(display, island_top(self.kind))
    }

    fn window_bounds(&self, display: &Display, bounds: Rect, interactive: bool) -> Rect {
        island_window_bounds(bounds, interactive, self.kind, self.notch_size(display), self.preference.height_percent as i32)
    }

    fn held_open(&self, display: u64) -> bool {
        self.interactive.contains(&display) || self.revealed.contains(&display) || self.collapses.contains_key(&display)
    }

    /// `builtInDisplayGeometry`: the notch of the built-in display, for the settings page.
    pub fn built_in_geometry(&self, host: &dyn Host) -> Value {
        host.displays()
            .iter()
            .find(|display| display.internal)
            .and_then(|display| self.notch_size(display))
            .map_or(Value::Null, |notch| json!(notch))
    }

    /// `setPreference`: write the file first, then apply and tell every island window.
    pub fn set_preference(&mut self, host: &dyn Host, preference: IslandPreference) -> Result<IslandPreference, String> {
        if let Some(path) = &self.preference_path {
            crate::prefs::write_json_atomically(path, &preference.to_file_json()).map_err(|error| error.to_string())?;
        }
        self.preference = preference;
        self.reconcile(host);
        for label in self.windows.values() {
            host.send(label, CHANNEL_PREFERENCE, self.preference.to_json());
        }
        Ok(self.preference.clone())
    }

    /// `hide` (the context menu of the island): turn the island off and tell the main window.
    pub fn hide(&mut self, host: &dyn Host) -> Result<IslandPreference, String> {
        let saved = self.set_preference(host, IslandPreference { enabled: false, ..self.preference.clone() })?;
        if let Some(main) = host.main_window() {
            host.send(&main, CHANNEL_PREFERENCE, saved.to_json());
        }
        Ok(saved)
    }

    pub fn perform_haptic(&self, host: &dyn Host) {
        if self.preference.enabled && self.preference.haptics_enabled {
            host.haptic();
        }
    }

    /// `publish`: a new presentation goes to every island window (the same one again is dropped).
    pub fn publish(&mut self, host: &dyn Host, presentation: Value) {
        if self.presentation == presentation {
            return;
        }
        let was_visible = self.visible();
        self.presentation = presentation;
        for label in self.windows.values() {
            host.send(label, CHANNEL_PRESENTATION, self.presentation.clone());
        }
        let visible = self.visible();
        if !visible && self.hidden_baseline.is_some() {
            self.hidden_baseline = Some(self.presentation.clone());
        }
        if visible && self.hidden_baseline.is_some() {
            // The island shows something again: the windows that were closed (or never opened) open now.
            self.reconcile(host);
        } else if visible != was_visible {
            self.follow_visibility(host);
        }
    }

    /// The presentation for `dynamic-island:get-presentation`: a new window first gets the one it would have seen
    /// before, then the current one (`CATCH_UP_MS`).
    pub fn presentation_for(&mut self, host: &dyn Host, label: &str) -> Value {
        if let Some(display_id) = self.display_of(label)
            && let Some(baseline) = self.catch_up.remove(&display_id)
        {
            host.schedule(CATCH_UP_MS, Timer::IslandCatchUp { display: display_id });
            return baseline;
        }
        self.presentation.clone()
    }

    /// The catch-up timer: the window gets the current presentation (the same one twice changes nothing).
    pub fn catch_up_due(&mut self, host: &dyn Host, display_id: u64) {
        self.catch_up.remove(&display_id);
        if let Some(label) = self.windows.get(&display_id)
            && host.exists(label)
        {
            host.send(label, CHANNEL_PRESENTATION, self.presentation.clone());
        }
    }

    /// Windows that show nothing wait to close; windows that show something again stop waiting.
    fn follow_visibility(&mut self, host: &dyn Host) {
        if self.visible() {
            self.reclaims.clear();
            return;
        }
        let displays: Vec<u64> = self.windows.keys().copied().collect();
        for display_id in displays {
            self.schedule_reclaim(host, display_id);
        }
    }

    fn schedule_reclaim(&mut self, host: &dyn Host, display_id: u64) {
        if self.reclaims.contains_key(&display_id) {
            return;
        }
        self.timer_generation += 1;
        self.reclaims.insert(display_id, self.timer_generation);
        host.schedule(self.reclaim_ms, Timer::IslandReclaim { display: display_id, generation: self.timer_generation });
    }

    /// The reclaim timer: a window that still shows nothing (and is not open for input) closes; the next
    /// presentation that shows something opens a new one.
    pub fn reclaim_due(&mut self, host: &dyn Host, display_id: u64, generation: u64) {
        if self.reclaims.get(&display_id) != Some(&generation) {
            return;
        }
        self.reclaims.remove(&display_id);
        if self.destroyed || self.visible() {
            return;
        }
        let Some(label) = self.windows.get(&display_id).cloned() else { return };
        if self.held_open(display_id) {
            self.schedule_reclaim(host, display_id);
            return;
        }
        self.forget(display_id, &label);
        if host.exists(&label) {
            host.close(&label);
        }
        self.hidden_baseline = Some(self.presentation.clone());
    }

    /// `setInteractive`: the window grows to its full size and takes the pointer (and the keyboard when asked);
    /// back to compact, it gives the pointer through and shrinks after the collapse animation.
    pub fn set_interactive(&mut self, host: &dyn Host, label: &str, state: IslandInteractive) {
        let Some(display_id) = self.display_of(label).filter(|_| host.exists(label)) else { return };
        let IslandInteractive { interactive, keyboard, reveal } = state;
        if interactive {
            self.interactive.insert(display_id);
        } else {
            self.interactive.remove(&display_id);
        }
        if reveal && !interactive {
            self.revealed.insert(display_id);
        } else {
            self.revealed.remove(&display_id);
        }
        let display = host.displays().into_iter().find(|display| display.id == display_id);
        let bounds = display.as_ref().map(|display| self.island_bounds(display));
        self.collapses.remove(&display_id);
        if (interactive || reveal)
            && let Some(bounds) = bounds
        {
            host.set_bounds(label, bounds, display.as_ref());
        }
        if self.kind == Some(WindowKind::X11) {
            self.apply_shape(host, display_id, label);
        } else {
            host.set_pointer_through(label, !interactive);
        }
        let wants_keyboard = interactive && keyboard;
        if wants_keyboard && self.kind == Some(WindowKind::Panel) && !self.keyboard_return.contains_key(&display_id) {
            let focused = host.focused_window();
            let from_island = focused.as_deref().and_then(|focused| self.display_of(focused));
            let target = match from_island {
                Some(other) => self.keyboard_return.get(&other).cloned().flatten(),
                None => focused,
            };
            self.keyboard_return.insert(display_id, target);
        }
        let keyboard_return = if interactive { None } else { self.keyboard_return.get(&display_id).cloned().flatten() };
        if !interactive {
            self.keyboard_return.remove(&display_id);
        }
        host.set_focusable(label, wants_keyboard);
        let first_ask = wants_keyboard && self.keyboard_taken.insert(display_id);
        if !wants_keyboard {
            self.keyboard_taken.remove(&display_id);
        }
        if first_ask && !host.is_focused(label) {
            host.focus(label, self.kind);
        }
        if !interactive && !reveal && bounds.is_some() {
            self.timer_generation += 1;
            self.collapses.insert(display_id, self.timer_generation);
            host.schedule(
                COLLAPSE_SETTLE_MS,
                Timer::IslandCollapse { display: display_id, generation: self.timer_generation },
            );
        }
        if let Some(target) = keyboard_return
            && target != label
            && host.exists(&target)
            && host.is_visible(&target)
            && !host.is_minimized(&target)
            && host.is_focused(label)
        {
            host.focus(&target, None);
        }
    }

    /// The collapse timer of `#scheduleCollapse`.
    pub fn collapse_due(&mut self, host: &dyn Host, display_id: u64, generation: u64) {
        if self.collapses.get(&display_id) != Some(&generation) {
            return;
        }
        self.collapses.remove(&display_id);
        let Some(label) = self.windows.get(&display_id).cloned() else { return };
        if self.interactive.contains(&display_id) || self.revealed.contains(&display_id) || !host.exists(&label) {
            return;
        }
        let Some(display) = host.displays().into_iter().find(|display| display.id == display_id) else { return };
        let bounds = self.window_bounds(&display, self.island_bounds(&display), false);
        host.set_bounds(&label, bounds, Some(&display));
        if self.kind == Some(WindowKind::X11) {
            self.apply_shape(host, display_id, &label);
        }
    }

    /// `setInputRegion`: X11 windows take input only inside the island's own shape.
    pub fn set_input_region(&mut self, host: &dyn Host, label: &str, rects: Vec<Rect>) {
        if self.kind != Some(WindowKind::X11) {
            return;
        }
        let Some(display_id) = self.display_of(label).filter(|_| host.exists(label)) else { return };
        self.input_regions.insert(display_id, rects);
        self.apply_shape(host, display_id, label);
    }

    fn apply_shape(&mut self, host: &dyn Host, display_id: u64, label: &str) {
        let scale = host.displays().into_iter().find(|display| display.id == display_id).map(|display| display.scale_factor);
        let shape = self.input_regions.get(&display_id).cloned().unwrap_or_default();
        self.set_shape(host, label, &shape, scale);
    }

    fn set_shape(&mut self, host: &dyn Host, label: &str, shape: &[Rect], scale: Option<f64>) {
        let key = format!("{}:{}", scale.map(|scale| scale.to_string()).unwrap_or_default(), serde_json::to_string(shape).unwrap_or_default());
        if self.applied_shapes.get(label) == Some(&key) {
            return;
        }
        host.set_shape(label, shape, scale.unwrap_or(1.0));
        self.applied_shapes.insert(label.into(), key);
    }

    /// `performAction` for the actions that only the main window handles: show it (except for "dismiss-failure")
    /// and pass the action on. "open-app" only shows the window.
    pub fn route_action(&self, host: &dyn Host, action: &IslandAction) -> Result<(), String> {
        let main = host.ensure_main_window()?;
        if action.kind != "dismiss-failure" {
            host.present_main_window(&main);
        }
        if action.kind != "open-app" && !host.send(&main, CHANNEL_ACTION, action.value.clone()) {
            return Err(TEXT_WINDOW_TEMPORARILY_UNAVAILABLE.into());
        }
        Ok(())
    }

    /// After a critical action ran: the main window learns of answered prompts and approvals.
    pub fn after_critical_action(&self, host: &dyn Host, action: &IslandAction) {
        if matches!(action.kind.as_str(), "answer-prompt" | "respond-approval")
            && let Some(main) = host.main_window()
        {
            host.send(&main, CHANNEL_ACTION, action.value.clone());
        }
    }

    /// The displays that get an island: every display, or only the built-in one (else the primary one).
    fn target_displays(&self, displays: &[Display]) -> Vec<Display> {
        if self.preference.additional_displays_enabled {
            return displays.to_vec();
        }
        let built_in: Vec<Display> = displays.iter().filter(|display| display.internal).cloned().collect();
        if !built_in.is_empty() {
            return built_in;
        }
        primary(displays).cloned().into_iter().collect()
    }

    /// `reconcileWindow`: one island per target display, placed and shown; others closed. Off, unavailable or
    /// destroyed: no islands.
    pub fn reconcile(&mut self, host: &dyn Host) {
        if self.destroyed || self.kind.is_none() || !self.preference.enabled {
            self.destroy_windows(host);
            return;
        }
        let all = host.displays();
        let displays = self.target_displays(&all);
        let ids: HashSet<u64> = displays.iter().map(|display| display.id).collect();
        let stale: Vec<(u64, String)> = self
            .windows
            .iter()
            .filter(|(display, label)| !ids.contains(display) || !host.exists(label))
            .map(|(display, label)| (*display, label.clone()))
            .collect();
        for (display_id, label) in stale {
            self.forget(display_id, &label);
            if host.exists(&label) {
                host.close(&label);
            }
        }
        let visible = self.visible();
        for display in &displays {
            if self.destroyed {
                return;
            }
            let bounds = self.island_bounds(display);
            let notch = self.notch_size(display);
            if let Some(label) = self.windows.get(&display.id).cloned() {
                let held = self.held_open(display.id);
                host.set_bounds(&label, self.window_bounds(display, bounds, held), Some(display));
                if self.notch_sizes.get(&display.id).copied() != notch
                    && host.send(&label, CHANNEL_GEOMETRY, notch.map_or(Value::Null, |notch| json!(notch)))
                {
                    self.remember_notch(display.id, notch);
                }
                host.show_inactive(&label);
                continue;
            }
            if !visible {
                // Not opened while it would show nothing; it remembers what it would have seen.
                self.hidden_baseline.get_or_insert_with(|| self.presentation.clone());
                continue;
            }
            self.open_window(host, display, bounds);
        }
        if visible {
            self.hidden_baseline = None;
        }
        self.follow_visibility(host);
    }

    fn open_window(&mut self, host: &dyn Host, display: &Display, bounds: Rect) {
        let label = format!("{LABEL_PREFIX}{}-{}", display.id, self.next_window);
        self.next_window += 1;
        let platform = host.platform();
        let spec = OpenSpec {
            label: label.clone(),
            surface: Surface::Island,
            bounds: self.window_bounds(display, bounds, false),
            display: Some(display.clone()),
            query: island_query(display, platform == Platform::Linux, platform == Platform::Mac, &self.variant),
            kind: self.kind,
        };
        self.windows.insert(display.id, label.clone());
        if let Some(baseline) = &self.hidden_baseline {
            self.catch_up.insert(display.id, baseline.clone());
        }
        if let Err(error) = host.open(&spec) {
            let display_id = display.id;
            tracing::error!(%error, display = display_id, "Unable to load Dynamic Island on a display");
            self.windows.remove(&display.id);
            self.notch_sizes.remove(&display.id);
            if host.exists(&label) {
                host.close(&label);
            }
            return;
        }
        if self.kind == Some(WindowKind::X11) {
            self.set_shape(host, &label, &[], Some(display.scale_factor));
        } else {
            host.set_pointer_through(&label, true);
        }
        host.set_focusable(&label, false);
    }

    /// `did-finish-load`: the page gets the presentation, the preference and the notch; then the window shows
    /// (`ready-to-show`).
    pub fn on_loaded(&mut self, host: &dyn Host, label: &str) {
        let Some(display_id) = self.display_of(label).filter(|_| host.exists(label)) else { return };
        let display = host.displays().into_iter().find(|display| display.id == display_id);
        match self.catch_up.get(&display_id) {
            Some(baseline) => {
                host.send(label, CHANNEL_PRESENTATION, baseline.clone());
                host.schedule(CATCH_UP_LATE_MS, Timer::IslandCatchUp { display: display_id });
            }
            None => {
                host.send(label, CHANNEL_PRESENTATION, self.presentation.clone());
            }
        }
        host.send(label, CHANNEL_PREFERENCE, self.preference.to_json());
        let notch = display.as_ref().and_then(|display| self.notch_size(display));
        if host.send(label, CHANNEL_GEOMETRY, notch.map_or(Value::Null, |notch| json!(notch))) {
            self.remember_notch(display_id, notch);
        }
        if self.shown.insert(label.to_owned()) {
            host.show_inactive(label);
        }
    }

    /// `blur`: the island stops taking input.
    pub fn on_blur(&mut self, host: &dyn Host, label: &str) {
        self.set_interactive(host, label, IslandInteractive::default());
    }

    /// `move`: the island cannot be moved; any move puts it back.
    pub fn on_moved(&mut self, host: &dyn Host, label: &str) {
        let Some(display_id) = self.display_of(label).filter(|_| host.exists(label)) else { return };
        let Some(display) = host.displays().into_iter().find(|display| display.id == display_id) else { return };
        let bounds = self.island_bounds(&display);
        let Some(current) = host.bounds(label) else { return };
        if current.x == bounds.x && current.y == bounds.y {
            return;
        }
        let held = self.held_open(display_id);
        host.set_bounds(label, self.window_bounds(&display, bounds, held), Some(&display));
    }

    pub fn on_renderer_gone(&mut self, host: &dyn Host, label: &str, now_ms: u64) {
        let Some(display_id) = self.display_of(label) else { return };
        self.forget(display_id, label);
        if host.exists(label) {
            host.close(label);
        }
        self.reopens.retain(|time| now_ms.saturating_sub(*time) < REOPEN_WINDOW_MS);
        if self.reopens.len() >= REOPEN_MAX {
            return;
        }
        self.reopens.push(now_ms);
        self.reconcile(host);
    }

    /// `closed`.
    pub fn on_closed(&mut self, label: &str) {
        if let Some(display_id) = self.display_of(label) {
            self.forget(display_id, label);
        }
    }

    fn forget(&mut self, display_id: u64, label: &str) {
        self.windows.remove(&display_id);
        self.interactive.remove(&display_id);
        self.revealed.remove(&display_id);
        self.notch_sizes.remove(&display_id);
        self.input_regions.remove(&display_id);
        self.keyboard_return.remove(&display_id);
        self.keyboard_taken.remove(&display_id);
        self.collapses.remove(&display_id);
        self.applied_shapes.remove(label);
        self.shown.remove(label);
        self.reclaims.remove(&display_id);
        self.catch_up.remove(&display_id);
    }

    fn remember_notch(&mut self, display_id: u64, notch: Option<NotchSize>) {
        match notch {
            Some(notch) => self.notch_sizes.insert(display_id, notch),
            None => self.notch_sizes.remove(&display_id),
        };
    }

    pub fn destroy(&mut self, host: &dyn Host) {
        self.destroyed = true;
        self.destroy_windows(host);
    }

    fn destroy_windows(&mut self, host: &dyn Host) {
        let windows: Vec<(u64, String)> = std::mem::take(&mut self.windows).into_iter().collect();
        for (display_id, label) in windows {
            self.forget(display_id, &label);
            if host.exists(&label) {
                host.close(&label);
            }
        }
        self.collapses.clear();
        self.reclaims.clear();
        self.catch_up.clear();
        self.hidden_baseline = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::contract::IslandInteractive as State;
    use super::super::host::fake::FakeHost;
    use super::*;

    fn notched() -> Display {
        Display {
            id: 1,
            label: "Built-in Retina Display".into(),
            bounds: Rect::new(0, 0, 1512, 982),
            work_area: Rect::new(0, 33, 1512, 949),
            scale_factor: 2.0,
            internal: true,
            primary: true,
            physical_origin: (0, 0),
        }
    }

    fn external() -> Display {
        Display {
            id: 2,
            label: "DELL U2720Q".into(),
            bounds: Rect::new(1512, -200, 2560, 1440),
            work_area: Rect::new(1512, -175, 2560, 1415),
            scale_factor: 1.0,
            internal: false,
            primary: false,
            physical_origin: (3024, -200),
        }
    }

    fn island(kind: Option<WindowKind>) -> Island {
        Island::new(kind, "production", None, IslandPreference::defaults(false))
    }

    fn mac(displays: Vec<Display>) -> FakeHost {
        FakeHost::new(Platform::Mac, displays).with_main(Rect::new(100, 100, 1200, 820))
    }

    #[test]
    fn each_display_gets_a_compact_island_that_gives_the_pointer_through() {
        let host = mac(vec![notched(), external()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        assert_eq!(host.labels(), vec!["island-1-1", "island-2-2"]);
        let built_in = host.window("island-1-1");
        assert_eq!(built_in.bounds, Rect::new(449, 0, 614, 50));
        assert_eq!(built_in.through, Some(true));
        assert!(!built_in.focusable);
        let spec = built_in.spec.unwrap();
        assert_eq!(spec.query, "&surface=dynamic-island&display=notch&variant=production&notch-width=185&notch-height=32");
        assert_eq!(spec.kind, Some(WindowKind::Panel));
        let other = host.window("island-2-2");
        assert_eq!(other.bounds, Rect::new(2485, -200, 614, 50), "centred, at the screen top of the panel kind");
        assert_eq!(other.spec.unwrap().query, "&surface=dynamic-island&display=island&variant=production");
        assert!(!host.window("island-1-1").visible, "shown only when the page has loaded");
        island.on_loaded(&host, "island-1-1");
        assert!(host.window("island-1-1").visible);
        assert_eq!(host.sent_to("island-1-1", CHANNEL_GEOMETRY), vec![json!({ "width": 185, "height": 32 })]);
        assert_eq!(host.sent_to("island-1-1", CHANNEL_PRESENTATION), vec![idle_presentation()]);
        assert_eq!(host.sent_to("island-1-1", CHANNEL_PREFERENCE), vec![IslandPreference::defaults(false).to_json()]);
    }

    #[test]
    fn without_additional_displays_only_the_built_in_or_the_primary_display_gets_one() {
        let host = mac(vec![notched(), external()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        island
            .set_preference(&host, IslandPreference { additional_displays_enabled: false, ..IslandPreference::defaults(false) })
            .unwrap();
        assert_eq!(host.labels(), vec!["island-1-1"]);
        let mut primary_only = external();
        primary_only.primary = true;
        let desk = mac(vec![primary_only, Display { id: 3, primary: false, ..external() }]);
        let mut island = Island::new(
            Some(WindowKind::Panel),
            "dev",
            None,
            IslandPreference { additional_displays_enabled: false, ..IslandPreference::defaults(false) },
        );
        island.reconcile(&desk);
        assert_eq!(desk.labels(), vec!["island-2-1"]);
    }

    #[test]
    fn work_area_top_on_windows_and_full_size_with_a_shape_on_x11() {
        let host = FakeHost::new(Platform::Windows, vec![external()]);
        let mut tool = island(Some(WindowKind::Tool));
        tool.reconcile(&host);
        assert_eq!(host.window("island-2-1").bounds, Rect::new(2485, -175, 614, 50));
        let linux = FakeHost::new(Platform::Linux, vec![external()]);
        let mut x11 = island(Some(WindowKind::X11));
        x11.reconcile(&linux);
        let window = linux.window("island-2-1");
        assert_eq!(window.bounds, Rect::new(2485, -175, 614, 380));
        assert_eq!(window.shape, Some(vec![]), "no input until the page sends its shape");
        assert_eq!(window.through, None);
        x11.set_input_region(&linux, "island-2-1", vec![Rect::new(200, 0, 214, 40)]);
        assert_eq!(linux.window("island-2-1").shape, Some(vec![Rect::new(200, 0, 214, 40)]));
        tool.set_input_region(&host, "island-2-1", vec![Rect::new(1, 1, 1, 1)]);
        assert_eq!(host.window("island-2-1").shape, None, "only X11 windows take a shape");
    }

    fn hidden_when_idle() -> IslandPreference {
        IslandPreference { idle_visible: false, ..IslandPreference::defaults(false) }
    }

    fn approval(key: &str) -> Value {
        json!({ "serverId": "local", "mode": "approval", "board": { "attention": [{ "key": key }] } })
    }

    fn reclaims(timers: &[(u64, Timer)]) -> Vec<(u64, u64)> {
        timers
            .iter()
            .filter_map(|(delay, timer)| match timer {
                Timer::IslandReclaim { display, .. } => Some((*delay, *display)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn an_island_that_shows_nothing_opens_no_window_until_it_shows_something() {
        let host = mac(vec![notched()]);
        let mut island = Island::new(Some(WindowKind::Panel), "production", None, hidden_when_idle());
        island.reconcile(&host);
        assert!(host.labels().is_empty(), "idle and the idle island off: nothing to show, no window");
        island.publish(&host, json!({ "serverId": "local", "mode": "idle", "board": { "agents": 1 } }));
        assert!(host.labels().is_empty());
        island.publish(&host, approval("a"));
        assert_eq!(host.labels(), vec!["island-1-1"], "opens when it has something to show");
        // The new page first sees what a window that was there all the time would have seen, then the current
        // presentation: its page notices the new attention and opens for it, as in Electron.
        island.on_loaded(&host, "island-1-1");
        let baseline = json!({ "serverId": "local", "mode": "idle", "board": { "agents": 1 } });
        assert_eq!(host.sent_to("island-1-1", CHANNEL_PRESENTATION), vec![baseline.clone()]);
        assert_eq!(island.presentation_for(&host, "island-1-1"), baseline);
        assert_eq!(island.presentation_for(&host, "island-1-1"), approval("a"), "only the first answer is the baseline");
        let timers = host.take_timers();
        assert!(timers.contains(&(CATCH_UP_MS, Timer::IslandCatchUp { display: 1 })));
        assert!(timers.contains(&(CATCH_UP_LATE_MS, Timer::IslandCatchUp { display: 1 })));
        host.clear_sent();
        island.catch_up_due(&host, 1);
        assert_eq!(host.sent_to("island-1-1", CHANNEL_PRESENTATION), vec![approval("a")]);
    }

    #[test]
    fn turning_the_idle_island_on_opens_the_windows_at_once() {
        let host = mac(vec![notched(), external()]);
        let mut island = Island::new(Some(WindowKind::Panel), "production", None, hidden_when_idle());
        island.reconcile(&host);
        assert!(host.labels().is_empty());
        island.set_preference(&host, IslandPreference::defaults(false)).unwrap();
        assert_eq!(host.labels(), vec!["island-1-1", "island-2-2"]);
        assert_eq!(
            island.presentation_for(&host, "island-1-1"),
            idle_presentation(),
            "an idle baseline: the same as the current presentation"
        );
    }

    #[test]
    fn a_window_that_shows_nothing_closes_after_the_wait_and_opens_again_when_needed() {
        let host = mac(vec![notched()]);
        let mut island = Island::new(Some(WindowKind::Panel), "production", None, hidden_when_idle());
        island.set_reclaim_ms(5_000);
        island.publish(&host, approval("a"));
        island.reconcile(&host);
        assert_eq!(host.labels(), vec!["island-1-1"]);
        island.on_loaded(&host, "island-1-1");
        host.take_timers();
        island.publish(&host, idle_presentation());
        let timers = host.take_timers();
        assert_eq!(reclaims(&timers), vec![(5_000, 1)], "shows nothing now: waits to close");
        let Timer::IslandReclaim { display, generation } =
            timers.iter().find_map(|(_, timer)| matches!(timer, Timer::IslandReclaim { .. }).then_some(*timer)).unwrap()
        else {
            panic!("no reclaim timer")
        };
        // Showing something again before the wait ends keeps the window.
        island.publish(&host, approval("b"));
        island.reclaim_due(&host, display, generation);
        assert_eq!(host.labels(), vec!["island-1-1"]);
        island.publish(&host, idle_presentation());
        let (_, Timer::IslandReclaim { display, generation }) =
            host.take_timers().into_iter().find(|(_, timer)| matches!(timer, Timer::IslandReclaim { .. })).unwrap()
        else {
            panic!("no reclaim timer")
        };
        island.reclaim_due(&host, display, generation);
        assert!(host.labels().is_empty(), "closed: its memory goes back");
        assert!(island.windows.is_empty());
        island.publish(&host, approval("c"));
        assert_eq!(host.labels(), vec!["island-1-2"], "a new window opens when there is something to show");
        island.on_loaded(&host, "island-1-2");
        assert_eq!(host.sent_to("island-1-2", CHANNEL_PRESENTATION), vec![idle_presentation()]);
    }

    #[test]
    fn an_island_open_for_input_does_not_close() {
        let host = mac(vec![notched()]);
        let mut island = Island::new(Some(WindowKind::Panel), "production", None, hidden_when_idle());
        island.set_reclaim_ms(5_000);
        island.publish(&host, approval("a"));
        island.reconcile(&host);
        island.set_interactive(&host, "island-1-1", State { interactive: true, keyboard: false, reveal: false });
        island.publish(&host, idle_presentation());
        let (_, Timer::IslandReclaim { display, generation }) =
            host.take_timers().into_iter().find(|(_, timer)| matches!(timer, Timer::IslandReclaim { .. })).unwrap()
        else {
            panic!("no reclaim timer")
        };
        island.reclaim_due(&host, display, generation);
        assert_eq!(host.labels(), vec!["island-1-1"], "still open for input: it waits again");
        assert_eq!(reclaims(&host.take_timers()), vec![(5_000, 1)]);
    }

    #[test]
    fn an_island_that_always_shows_keeps_its_windows() {
        let host = mac(vec![notched()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        island.publish(&host, approval("a"));
        island.publish(&host, idle_presentation());
        assert!(reclaims(&host.take_timers()).is_empty(), "the idle island is on: the window shows the pill");
        assert_eq!(host.labels(), vec!["island-1-1"]);
    }

    #[test]
    fn turned_off_or_unavailable_means_no_windows() {
        let host = mac(vec![notched()]);
        let mut none = island(None);
        none.reconcile(&host);
        assert!(host.labels().is_empty());
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        assert_eq!(host.labels().len(), 1);
        let saved = island.hide(&host).unwrap();
        assert!(!saved.enabled);
        assert!(host.labels().is_empty());
        assert_eq!(host.sent_to("main", CHANNEL_PREFERENCE), vec![saved.to_json()]);
    }

    #[test]
    fn interaction_grows_the_window_and_collapses_it_after_the_animation() {
        let host = mac(vec![notched()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        island.set_interactive(&host, "island-1-1", State { interactive: true, keyboard: false, reveal: false });
        assert_eq!(host.window("island-1-1").bounds, Rect::new(449, 0, 614, 380));
        assert_eq!(host.window("island-1-1").through, Some(false));
        assert!(host.take_timers().is_empty());
        island.set_interactive(&host, "island-1-1", State::default());
        assert_eq!(host.window("island-1-1").through, Some(true));
        assert_eq!(host.window("island-1-1").bounds.height, 380, "stays tall while the island animates closed");
        let timers = host.take_timers();
        assert_eq!(timers.len(), 1);
        let (delay, Timer::IslandCollapse { display, generation }) = timers[0] else { panic!("no collapse timer") };
        assert_eq!(delay, 700);
        island.reconcile(&host);
        assert_eq!(host.window("island-1-1").bounds.height, 380, "a pending collapse holds the size");
        island.collapse_due(&host, display, generation);
        assert_eq!(host.window("island-1-1").bounds, Rect::new(449, 0, 614, 50));
    }

    #[test]
    fn a_newer_interaction_cancels_the_pending_collapse() {
        let host = mac(vec![notched()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        island.set_interactive(&host, "island-1-1", State::default());
        let (_, Timer::IslandCollapse { display, generation }) = host.take_timers()[0] else { panic!("no collapse timer") };
        island.set_interactive(&host, "island-1-1", State { interactive: true, ..State::default() });
        island.collapse_due(&host, display, generation);
        assert_eq!(host.window("island-1-1").bounds.height, 380);
        island.set_interactive(&host, "island-1-1", State { interactive: false, keyboard: false, reveal: true });
        assert!(host.take_timers().is_empty(), "a revealed island does not collapse");
        assert_eq!(host.window("island-1-1").bounds.height, 380);
    }

    #[test]
    fn keyboard_focus_returns_to_the_window_that_had_it() {
        let host = mac(vec![notched(), external()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        host.focus_only(Some("main"));
        island.set_interactive(&host, "island-1-1", State { interactive: true, keyboard: true, reveal: false });
        assert!(host.window("island-1-1").focusable);
        assert!(host.is_focused("island-1-1"));
        island.set_interactive(&host, "island-2-2", State { interactive: true, keyboard: true, reveal: false });
        assert!(host.is_focused("island-2-2"));
        island.set_interactive(&host, "island-2-2", State::default());
        assert!(host.is_focused("main"), "the second island remembers the main window, not the first island");
        assert!(!host.window("island-2-2").focusable);
    }

    #[test]
    fn a_later_keyboard_ask_does_not_take_the_keys_back_from_the_main_window() {
        let host = mac(vec![notched()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        host.focus_only(Some("main"));
        let typing = State { interactive: true, keyboard: true, reveal: false };
        island.set_interactive(&host, "island-1-1", typing);
        assert!(host.is_focused("island-1-1"), "the click on the island's text field takes the keyboard");
        // The person clicks back into the main window and types there; the island page has not let go yet and asks
        // again on a pointer or focus change.
        host.focus_only(Some("main"));
        island.set_interactive(&host, "island-1-1", typing);
        island.set_interactive(&host, "island-1-1", typing);
        assert!(host.is_focused("main"), "the main window keeps the keys");
        assert!(host.window("island-1-1").focusable, "a click on the island still makes it the key window");
        // After the island let go, a new click on its text field takes the keyboard again.
        island.set_interactive(&host, "island-1-1", State::default());
        island.set_interactive(&host, "island-1-1", typing);
        assert!(host.is_focused("island-1-1"));
    }

    #[test]
    fn presentations_are_relayed_once() {
        let host = mac(vec![notched(), external()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        let working = json!({ "serverId": "local", "mode": "working", "working": [] });
        island.publish(&host, working.clone());
        island.publish(&host, working.clone());
        assert_eq!(host.sent_to("island-1-1", CHANNEL_PRESENTATION), vec![working.clone()]);
        assert_eq!(host.sent_to("island-2-2", CHANNEL_PRESENTATION), vec![working.clone()]);
        assert_eq!(island.presentation(), &working);
    }

    #[test]
    fn moved_islands_go_back_and_closed_ones_are_reopened() {
        let host = mac(vec![notched()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        host.set_bounds("island-1-1", Rect::new(10, 300, 614, 50), None);
        island.on_moved(&host, "island-1-1");
        assert_eq!(host.window("island-1-1").bounds, Rect::new(449, 0, 614, 50));
        host.close("island-1-1");
        island.on_closed("island-1-1");
        island.reconcile(&host);
        assert_eq!(host.labels(), vec!["island-1-2"]);
    }

    #[test]
    fn display_changes_move_open_and_close_islands() {
        let host = mac(vec![notched(), external()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        island.on_loaded(&host, "island-1-1");
        host.clear_sent();
        *host.displays.borrow_mut() = vec![Display { bounds: Rect::new(0, 0, 1728, 1117), ..notched() }];
        island.reconcile(&host);
        assert_eq!(host.labels(), vec!["island-1-1"]);
        assert_eq!(host.window("island-1-1").bounds, Rect::new(557, 0, 614, 55), "the bigger notch is taller");
        assert_eq!(host.sent_to("island-1-1", CHANNEL_GEOMETRY), vec![json!({ "width": 211, "height": 37 })]);
        island.reconcile(&host);
        assert_eq!(host.sent_to("island-1-1", CHANNEL_GEOMETRY).len(), 1, "the same notch is not sent again");
    }

    #[test]
    fn a_window_that_fails_to_load_is_dropped() {
        let host = mac(vec![notched()]);
        *host.fail_open.borrow_mut() = true;
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        assert!(host.labels().is_empty());
        *host.fail_open.borrow_mut() = false;
        island.reconcile(&host);
        assert_eq!(host.labels(), vec!["island-1-2"]);
    }

    #[test]
    fn actions_reach_the_main_window() {
        let host = mac(vec![notched()]);
        let island = island(Some(WindowKind::Panel));
        let open = IslandAction { kind: "open-agent".into(), value: json!({ "type": "open-agent", "serverId": "local", "agentId": "a" }) };
        island.route_action(&host, &open).unwrap();
        assert_eq!(host.sent_to("main", CHANNEL_ACTION), vec![open.value.clone()]);
        assert!(host.log.borrow().contains(&"present main".to_owned()));
        let app = IslandAction { kind: "open-app".into(), value: json!({ "type": "open-app" }) };
        host.clear_sent();
        island.route_action(&host, &app).unwrap();
        assert!(host.sent_to("main", CHANNEL_ACTION).is_empty(), "open-app only shows the window");
        let none = FakeHost::new(Platform::Mac, vec![notched()]);
        *none.main_creatable.borrow_mut() = false;
        assert_eq!(island.route_action(&none, &open).unwrap_err(), "The CodeBot window is unavailable.");
    }

    #[test]
    fn a_dead_renderer_reopens_at_most_three_times_a_minute() {
        let host = mac(vec![notched()]);
        let mut island = island(Some(WindowKind::Panel));
        island.reconcile(&host);
        for (step, label) in ["island-1-1", "island-1-2", "island-1-3"].iter().enumerate() {
            island.on_renderer_gone(&host, label, 1_000 + step as u64);
            assert_eq!(host.labels().len(), 1);
        }
        island.on_renderer_gone(&host, "island-1-4", 2_000);
        assert!(host.labels().is_empty());
        island.reconcile(&host);
        island.on_renderer_gone(&host, "island-1-5", 70_000);
        assert_eq!(host.labels(), vec!["island-1-6"], "a minute later it may reopen again");
        island.on_renderer_gone(&host, "dock-1", 70_001);
        assert_eq!(host.labels(), vec!["island-1-6"], "a window of another surface changes nothing");
    }

    #[test]
    fn haptics_follow_the_preference() {
        let host = mac(vec![notched()]);
        let mut island = island(Some(WindowKind::Panel));
        island.perform_haptic(&host);
        island.set_preference(&host, IslandPreference { haptics_enabled: false, ..IslandPreference::defaults(false) }).unwrap();
        island.perform_haptic(&host);
        assert_eq!(*host.haptics.borrow(), 1);
    }

    #[test]
    fn the_preference_file_is_shared_with_electron() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(PREFERENCE_FILE);
        std::fs::write(&path, r#"{"version":2,"enabled":false,"hapticsEnabled":false}"#).unwrap();
        let host = mac(vec![notched()]);
        let mut island = Island::new(Some(WindowKind::Panel), "production", Some(path.clone()), IslandPreference::defaults(false));
        island.initialize().unwrap();
        assert!(!island.preference().enabled);
        assert!(!island.preference().haptics_enabled);
        island.set_preference(&host, IslandPreference { enabled: true, ..island.preference().clone() }).unwrap();
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored["version"], 3);
        assert_eq!(stored["enabled"], true);
        assert_eq!(stored["hapticsEnabled"], false);
        std::fs::write(&path, "{not json").unwrap();
        let mut broken = Island::new(Some(WindowKind::Panel), "production", Some(path), IslandPreference::defaults(false));
        broken.initialize().unwrap();
        assert!(broken.preference().enabled, "a broken file gives the defaults");
    }

    #[test]
    fn the_settings_page_gets_the_built_in_notch() {
        let host = mac(vec![notched(), external()]);
        assert_eq!(island(Some(WindowKind::Panel)).built_in_geometry(&host), json!({ "width": 185, "height": 32 }));
        assert_eq!(island(Some(WindowKind::Tool)).built_in_geometry(&host), Value::Null);
        assert_eq!(island(Some(WindowKind::Panel)).built_in_geometry(&mac(vec![external()])), Value::Null);
    }
}
