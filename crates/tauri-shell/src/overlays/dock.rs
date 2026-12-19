//! The agent dock windows: one transparent window on the left or right edge of each target display, ported from
//! `AgentDockWindowController` (src/main/agent-dock-window.ts). The main renderer publishes the presentation (seats,
//! chats, placement); the dock windows show it and send actions back.
use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::contract::{
    DOCK_DISPLAY_LABEL_LIMIT, DOCK_DISPLAYS_LIMIT, DockAction, DockDisplayChoice, DockInteractive, DockPlacement,
    DragPhase, js_len,
};
use super::dock_seats::{self, SeatEdits};
use super::geometry::{
    DOCK_SIZE_DEFAULT, Display, Edge, Extent, Rect, WindowKind, display_matching, dock_drag_offset, dock_window_bounds,
    dock_window_height, fitted_dock_bounds, primary, zoomed_rect,
};
use super::host::{Host, OpenSpec, RECLAIM_AFTER_MS, RECLAIM_QUERY, Surface, Timer};

pub const LABEL_PREFIX: &str = "dock-";
pub const CHANNEL_PRESENTATION: &str = "agent-dock:presentation";
pub const CHANNEL_ACTION: &str = "agent-dock:action";
pub const CHANNEL_CLOSE_CHAT: &str = "agent-dock:close-chat";
pub const CHANNEL_CHAT_CHANGED: &str = "agent-dock:chat-changed";
pub const CHANNEL_MOVED: &str = "agent-dock:moved";
const REOPEN_MAX: usize = 3;
const REOPEN_WINDOW_MS: u64 = 60_000;

#[derive(Debug, Clone)]
struct DockWindow {
    label: String,
    display_id: u64,
    shape: Option<Vec<Rect>>,
    extent: Option<Extent>,
    reported_extent: Option<Option<Extent>>,
    interactive: bool,
    keyboard: bool,
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    window_y: f64,
    pointer_y: f64,
}

pub struct Dock {
    kind: Option<WindowKind>,
    presentation: Option<Value>,
    placement: Option<DockPlacement>,
    windows: Vec<DockWindow>,
    chat_owner: Option<String>,
    open_chat: Option<Value>,
    seat_edits: SeatEdits,
    offsets: HashMap<u64, f64>,
    drag: Option<(String, Drag)>,
    reopens: Vec<u64>,
    next_window: u64,
    destroyed: bool,
    /// Memory: hidden dock windows close after `reclaim_ms` when their pages hold nothing to keep (no chat, no text
    /// typed and not sent, no recording); the next presentation opens a new one.
    reclaim_ms: u64,
    reclaim_generation: u64,
    reclaim_asked: HashSet<String>,
}

impl Dock {
    pub fn new(kind: Option<WindowKind>) -> Self {
        Self {
            kind,
            presentation: None,
            placement: None,
            windows: Vec::new(),
            chat_owner: None,
            open_chat: None,
            seat_edits: SeatEdits::default(),
            offsets: HashMap::new(),
            drag: None,
            reopens: Vec::new(),
            next_window: 1,
            destroyed: false,
            reclaim_ms: RECLAIM_AFTER_MS,
            reclaim_generation: 0,
            reclaim_asked: HashSet::new(),
        }
    }

    /// The wait before hidden windows close (tests and the screenshot run make it short).
    pub fn set_reclaim_ms(&mut self, reclaim_ms: u64) {
        self.reclaim_ms = reclaim_ms;
    }

    /// The reclaim timer: each hidden window that does not hold the open chat is asked whether its page holds
    /// anything to keep ([`RECLAIM_QUERY`]); the answer comes to [`Dock::reclaim_answer`].
    pub fn reclaim_due(&mut self, host: &dyn Host, generation: u64) {
        if generation != self.reclaim_generation || self.presentation.is_some() || self.destroyed {
            return;
        }
        self.live(host);
        self.reclaim_asked.clear();
        for entry in &self.windows {
            if self.chat_owner.as_deref() == Some(entry.label.as_str()) {
                continue;
            }
            self.reclaim_asked.insert(entry.label.clone());
            host.eval(&entry.label, RECLAIM_QUERY);
        }
    }

    /// The page's answer: a clean page of a still hidden dock closes; a page with something to keep is asked again
    /// after the next wait.
    pub fn reclaim_answer(&mut self, host: &dyn Host, label: &str, clean: bool) {
        if !self.reclaim_asked.remove(label) || self.presentation.is_some() || self.destroyed {
            return;
        }
        if self.chat_owner.as_deref() == Some(label) || !self.is_dock(label) {
            return;
        }
        if clean {
            self.close_window(host, label);
        } else {
            self.schedule_reclaim(host);
        }
    }

    fn schedule_reclaim(&mut self, host: &dyn Host) {
        self.reclaim_generation += 1;
        host.schedule(self.reclaim_ms, Timer::DockReclaim { generation: self.reclaim_generation });
    }

    pub fn presentation(&self) -> Value {
        self.presentation.clone().unwrap_or(Value::Null)
    }

    pub fn is_dock(&self, label: &str) -> bool {
        self.windows.iter().any(|entry| entry.label == label)
    }

    pub fn labels(&self) -> Vec<String> {
        self.windows.iter().map(|entry| entry.label.clone()).collect()
    }

    fn live(&mut self, host: &dyn Host) {
        self.windows.retain(|entry| host.exists(&entry.label));
    }

    fn entry(&self, label: &str) -> Option<usize> {
        self.windows.iter().position(|entry| entry.label == label)
    }

    /// `publish`: the main renderer's presentation (or `null` to hide the dock).
    pub fn publish(&mut self, host: &dyn Host, presentation: Option<(Value, DockPlacement)>) {
        if let Some(main) = host.main_window() {
            host.follow_main_window(&main);
        }
        let (value, placement) = match presentation {
            Some((value, placement)) => (Some(value), Some(placement)),
            None => (None, None),
        };
        let value = value.map(|value| self.with_seat_edits(host, value));
        if self.presentation == value {
            return;
        }
        let previous = self.placement.take();
        self.presentation = value;
        self.placement = placement;
        self.live(host);
        for entry in &self.windows {
            host.send(&entry.label, CHANNEL_PRESENTATION, self.presentation());
        }
        let dragged = self.dragged_display();
        let drag_offset = dragged.and_then(|display| self.offsets.get(&display).copied());
        self.offsets = self
            .placement
            .as_ref()
            .map(|placement| placement.offsets.iter().map(|item| (item.display_id, item.offset)).collect())
            .unwrap_or_default();
        if let (Some(display), Some(offset)) = (dragged, drag_offset) {
            self.offsets.insert(display, offset);
        }
        let moved = match (&previous, &self.placement) {
            (None, None) => false,
            (Some(before), Some(now)) => {
                before.display != now.display
                    || before.edge != now.edge
                    || before.size_percent != now.size_percent
                    || before.offsets != now.offsets
            }
            _ => true,
        };
        if moved {
            self.reconcile(host);
        }
    }

    pub fn set_seat_edits(&mut self, edits: SeatEdits) {
        self.seat_edits = edits;
    }

    fn with_seat_edits(&mut self, host: &dyn Host, presentation: Value) -> Value {
        let server = presentation["serverId"].as_str().unwrap_or_default().to_owned();
        let Some(seats) = self.seat_edits.get(&server).cloned() else { return presentation };
        if presentation["saved"].as_array() == Some(&seats) {
            self.seat_edits.settle(&server);
            return presentation;
        }
        tell_seats(host, &server, &seats);
        dock_seats::seated(&presentation, &seats)
    }

    pub fn edit_seats(&mut self, host: &dyn Host, action: &DockAction) -> Result<(), String> {
        let presentation = self.presentation.as_ref().ok_or(dock_seats::TEXT_SERVER_CHANGED)?;
        let server = presentation["serverId"].as_str().unwrap_or_default().to_owned();
        let seats = dock_seats::edited(presentation, self.seat_edits.get(&server), action)?;
        let next = dock_seats::seated(presentation, &seats);
        self.seat_edits.set(&server, seats.clone());
        self.presentation = Some(next);
        self.live(host);
        for entry in &self.windows {
            host.send(&entry.label, CHANNEL_PRESENTATION, self.presentation());
        }
        tell_seats(host, &server, &seats);
        Ok(())
    }

    pub fn open_chat(&self) -> Option<&Value> {
        self.open_chat.as_ref().filter(|_| self.chat_owner.is_some())
    }

    pub fn chat_changed(&self, host: &dyn Host) {
        if let Some(owner) = self.chat_owner.as_deref().filter(|owner| host.exists(owner)) {
            host.send(owner, CHANNEL_CHAT_CHANGED, Value::Null);
        }
    }

    /// `listDisplays`: at most 16, labels cut at 200 characters.
    pub fn list_displays(&self, host: &dyn Host) -> Value {
        let displays = host.displays();
        let primary_id = primary(&displays).map(|display| display.id);
        Value::Array(
            displays
                .iter()
                .take(DOCK_DISPLAYS_LIMIT)
                .map(|display| {
                    json!({
                        "id": display.id,
                        "label": cut(&display.label, DOCK_DISPLAY_LABEL_LIMIT),
                        "primary": Some(display.id) == primary_id,
                        "internal": display.internal,
                    })
                })
                .collect(),
        )
    }

    fn target_displays(&self, host: &dyn Host) -> Vec<Display> {
        let displays = host.displays();
        match self.placement.as_ref().map(|placement| placement.display) {
            Some(DockDisplayChoice::All) => return displays.into_iter().take(DOCK_DISPLAYS_LIMIT).collect(),
            Some(DockDisplayChoice::Primary) => return primary(&displays).cloned().into_iter().collect(),
            Some(DockDisplayChoice::Display(id)) => {
                if let Some(chosen) = displays.iter().find(|display| display.id == id) {
                    return vec![chosen.clone()];
                }
            }
            _ => {}
        }
        let matched = match host.main_bounds() {
            Some(bounds) => display_matching(&displays, &bounds),
            None => primary(&displays),
        };
        matched.cloned().into_iter().collect()
    }

    /// The main window moved, resized or changed full screen: a dock that follows the window's display moves too.
    pub fn on_main_moved(&mut self, host: &dyn Host) {
        let follows_window = self.placement.as_ref().is_some_and(|placement| placement.display == DockDisplayChoice::Window);
        if !self.windows.is_empty() && follows_window {
            self.reconcile(host);
        }
    }

    /// The main renderer loaded again: the dock that had the chat open closes it.
    pub fn on_main_loaded(&mut self, host: &dyn Host) {
        let owner = self.chat_owner.take();
        if let Some(owner) = owner.filter(|owner| self.is_dock(owner) && host.exists(owner)) {
            host.send(&owner, CHANNEL_CLOSE_CHAT, Value::Null);
        }
    }

    fn let_pointer_through(&self, host: &dyn Host, entry: &DockWindow) {
        let fixed_region = self.kind == Some(WindowKind::Tool) && entry.shape.as_ref().is_some_and(|shape| !shape.is_empty());
        host.set_pointer_through(&entry.label, !fixed_region && !entry.interactive);
    }

    /// `setInteractive`.
    pub fn set_interactive(&mut self, host: &dyn Host, label: &str, input: DockInteractive) {
        self.live(host);
        let Some(index) = self.entry(label) else { return };
        self.windows[index].interactive = input.interactive;
        if self.kind != Some(WindowKind::X11) {
            self.let_pointer_through(host, &self.windows[index]);
        }
        host.set_focusable(label, input.keyboard);
        if input.keyboard && !self.windows[index].keyboard && !host.is_focused(label) {
            host.focus(label, self.kind);
        }
        self.windows[index].keyboard = input.keyboard;
    }

    /// `setInputRegion`.
    pub fn set_input_region(&mut self, host: &dyn Host, label: &str, rects: Vec<Rect>) {
        self.live(host);
        let Some(index) = self.entry(label) else { return };
        self.windows[index].shape = Some(rects);
        self.apply_shape(host, index);
    }

    fn apply_shape(&self, host: &dyn Host, index: usize) {
        let entry = &self.windows[index];
        let Some(shape) = &entry.shape else { return };
        let zoom = self.zoom();
        let rects: Vec<Rect> = shape.iter().map(|rect| zoomed_rect(*rect, zoom)).collect();
        let scale = host.displays().iter().find(|display| display.id == entry.display_id).map_or(1.0, |d| d.scale_factor);
        if self.kind == Some(WindowKind::X11) {
            host.set_shape(&entry.label, &rects, scale);
        }
        if self.kind != Some(WindowKind::Tool) {
            return;
        }
        if !rects.is_empty() {
            host.set_shape(&entry.label, &rects, scale);
        }
        self.let_pointer_through(host, entry);
        if rects.is_empty() {
            host.set_shape(&entry.label, &[], scale);
        }
    }

    /// `setExtent` (macOS panel only): the window shrinks to what the dock shows.
    pub fn set_extent(&mut self, host: &dyn Host, label: &str, extent: Option<Extent>) {
        if self.kind != Some(WindowKind::Panel) {
            return;
        }
        self.live(host);
        let Some(index) = self.entry(label) else { return };
        self.windows[index].reported_extent = Some(extent);
        if extent.is_none() && self.drag.as_ref().is_some_and(|(dragged, _)| dragged == label) {
            return;
        }
        self.fit(host, index, extent);
    }

    fn fit(&mut self, host: &dyn Host, index: usize, extent: Option<Extent>) {
        self.windows[index].extent = extent;
        let Some(display) = self.display_of(host, index) else { return };
        let bounds = self.placed_bounds(index, &display, &host.displays());
        let label = self.windows[index].label.clone();
        if host.bounds(&label) != Some(bounds) {
            host.set_bounds(&label, bounds, Some(&display));
        }
    }

    /// `drag`: the user moves the dock along its edge; the end tells the main window the new offset.
    pub fn drag(&mut self, host: &dyn Host, label: &str, phase: DragPhase) {
        self.live(host);
        let Some(index) = self.entry(label) else { return };
        let pointer_y = host.cursor().y;
        let displays = host.displays();
        if phase == DragPhase::Start {
            let window_y = match self.display_of(host, index) {
                Some(display) => f64::from(self.bounds_for(&display, &displays).y),
                None => host.bounds(label).map_or(0.0, |bounds| f64::from(bounds.y)),
            };
            self.drag = Some((label.to_owned(), Drag { window_y, pointer_y }));
            return;
        }
        let Some((_, drag)) = self.drag.as_ref().filter(|(dragged, _)| dragged == label).cloned() else { return };
        let display = self.display_of(host, index);
        if let Some(display) = &display {
            let height = dock_window_height(&display.work_area, self.zoom());
            let offset = dock_drag_offset(&display.work_area, height, drag.window_y + pointer_y - drag.pointer_y);
            self.offsets.insert(self.windows[index].display_id, offset);
            let bounds = self.placed_bounds(index, display, &displays);
            if host.bounds(label) != Some(bounds) {
                host.set_bounds(label, bounds, Some(display));
            }
        }
        if phase != DragPhase::End {
            return;
        }
        self.drag = None;
        let entry = &self.windows[index];
        if let Some(reported) = entry.reported_extent
            && reported != entry.extent
        {
            self.fit(host, index, reported);
        }
        let display_id = self.windows[index].display_id;
        if let (Some(offset), Some(main)) = (self.offsets.get(&display_id).copied(), host.main_window()) {
            let mut moved = json!({ "displayId": display_id, "offset": offset });
            if let Some(display) = &display {
                moved["bounds"] = display.bounds.to_json();
            }
            host.send(&main, CHANNEL_MOVED, moved);
        }
    }

    fn dragged_display(&self) -> Option<u64> {
        let (label, _) = self.drag.as_ref()?;
        self.windows.iter().find(|entry| &entry.label == label).map(|entry| entry.display_id)
    }

    fn display_of(&self, host: &dyn Host, index: usize) -> Option<Display> {
        let id = self.windows[index].display_id;
        host.displays().into_iter().find(|display| display.id == id)
    }

    fn bounds_for(&self, display: &Display, displays: &[Display]) -> Rect {
        let edge = self.placement.as_ref().map_or(Edge::Right, |placement| placement.edge);
        dock_window_bounds(&display.work_area, edge, self.offset_for(display, displays), self.zoom())
    }

    fn placed_bounds(&self, index: usize, display: &Display, displays: &[Display]) -> Rect {
        let bounds = self.bounds_for(display, displays);
        match (self.kind, self.windows[index].extent) {
            (Some(WindowKind::Panel), Some(extent)) => {
                let edge = self.placement.as_ref().map_or(Edge::Right, |placement| placement.edge);
                fitted_dock_bounds(bounds, edge, extent, self.zoom())
            }
            _ => bounds,
        }
    }

    /// `#offsetFor`: the saved offset of the display, else the offset of a display that is gone and had the same
    /// bounds (a display that came back under a new id), else the middle.
    fn offset_for(&self, display: &Display, displays: &[Display]) -> f64 {
        if let Some(offset) = self.offsets.get(&display.id) {
            return *offset;
        }
        let connected: Vec<u64> = displays.iter().map(|display| display.id).collect();
        self.placement
            .as_ref()
            .and_then(|placement| {
                placement
                    .offsets
                    .iter()
                    .rev()
                    .find(|item| !connected.contains(&item.display_id) && item.bounds == Some(display.bounds))
            })
            .map_or(0.5, |item| item.offset)
    }

    fn zoom(&self) -> f64 {
        self.placement.as_ref().map_or(f64::from(DOCK_SIZE_DEFAULT), |placement| placement.size_percent as f64) / 100.0
    }

    fn apply_zoom(&self, host: &dyn Host, index: usize) {
        let label = &self.windows[index].label;
        let zoom = self.zoom();
        if (host.zoom(label) - zoom).abs() < f64::EPSILON {
            return;
        }
        host.set_zoom(label, zoom);
        self.apply_shape(host, index);
    }

    /// `performAction` for the actions that the main window handles. Sends and new threads need the agent service
    /// and do not come here.
    pub fn route_action(&mut self, host: &dyn Host, label: &str, action: &DockAction) -> Result<(), String> {
        self.live(host);
        if action.kind == "open-chat" {
            if action.closes_chat() && self.chat_owner.as_deref() != Some(label) {
                return Ok(());
            }
            if let Some(previous) = self.chat_owner.clone().filter(|owner| owner != label && self.is_dock(owner)) {
                host.send(&previous, CHANNEL_CLOSE_CHAT, Value::Null);
            }
            self.chat_owner = if action.closes_chat() { None } else { Some(label.to_owned()) };
            self.open_chat = if action.closes_chat() { None } else { Some(action.value.clone()) };
        }
        let main = host.ensure_main_window()?;
        if matches!(action.kind.as_str(), "open-agent" | "open-browser-takeover" | "open-channel" | "open-settings") {
            host.present_main_window(&main);
        }
        if !host.send(&main, CHANNEL_ACTION, action.value.clone()) {
            return Err(super::island::TEXT_WINDOW_TEMPORARILY_UNAVAILABLE.into());
        }
        Ok(())
    }

    /// `reconcileWindow`: one dock window per target display (windows of other displays are reused before new ones
    /// open); no presentation hides them.
    pub fn reconcile(&mut self, host: &dyn Host) {
        if self.destroyed || self.kind.is_none() {
            self.destroy_windows(host);
            return;
        }
        self.live(host);
        if self.presentation.is_none() {
            for entry in &self.windows {
                host.hide(&entry.label);
            }
            if !self.windows.is_empty() {
                self.schedule_reclaim(host);
            }
            return;
        }
        // Shown again: the hidden windows stop waiting to close.
        self.reclaim_generation += 1;
        self.reclaim_asked.clear();
        let displays = host.displays();
        let targets = self.target_displays(host);
        let target_ids: Vec<u64> = targets.iter().map(|display| display.id).collect();
        let mut spare: Vec<usize> =
            (0..self.windows.len()).filter(|index| !target_ids.contains(&self.windows[*index].display_id)).collect();
        let mut opens = Vec::new();
        for display in &targets {
            let current = self.windows.iter().position(|entry| entry.display_id == display.id).or_else(|| {
                if spare.is_empty() { None } else { Some(spare.remove(0)) }
            });
            let Some(index) = current else {
                opens.push(display.clone());
                continue;
            };
            self.windows[index].display_id = display.id;
            self.apply_zoom(host, index);
            let bounds = self.placed_bounds(index, display, &displays);
            let label = self.windows[index].label.clone();
            if host.bounds(&label) != Some(bounds) {
                host.set_bounds(&label, bounds, Some(display));
            }
            if !host.is_visible(&label) {
                host.show_inactive(&label);
            }
        }
        let closing: Vec<String> = spare.iter().map(|index| self.windows[*index].label.clone()).collect();
        for label in closing {
            self.close_window(host, &label);
        }
        for display in opens {
            self.open_window(host, &display, &displays);
        }
    }

    fn open_window(&mut self, host: &dyn Host, display: &Display, displays: &[Display]) {
        let label = format!("{LABEL_PREFIX}{}", self.next_window);
        self.next_window += 1;
        let spec = OpenSpec {
            label: label.clone(),
            surface: Surface::Dock,
            bounds: self.bounds_for(display, displays),
            display: Some(display.clone()),
            query: "&surface=agent-dock".into(),
            kind: self.kind,
        };
        self.windows.push(DockWindow {
            label: label.clone(),
            display_id: display.id,
            shape: None,
            extent: None,
            reported_extent: None,
            interactive: false,
            keyboard: false,
        });
        if let Err(error) = host.open(&spec) {
            tracing::error!(%error, "Unable to load the agent dock");
            self.close_window(host, &label);
            return;
        }
        if self.kind == Some(WindowKind::X11) {
            host.set_shape(&label, &[], display.scale_factor);
        } else {
            host.set_pointer_through(&label, true);
        }
        host.set_focusable(&label, false);
        if let Some(index) = self.entry(&label) {
            self.apply_zoom(host, index);
        }
    }

    /// `did-finish-load` (and `did-navigate` for the zoom): a fresh page has no chat, no extent and gets the
    /// presentation; then the window shows (`ready-to-show`).
    pub fn on_loaded(&mut self, host: &dyn Host, label: &str) {
        let Some(index) = self.entry(label).filter(|_| host.exists(label)) else { return };
        self.apply_zoom(host, index);
        self.release(host, index);
        self.windows[index].reported_extent = Some(None);
        self.fit(host, index, None);
        host.send(label, CHANNEL_PRESENTATION, self.presentation());
        if self.presentation.is_some() && !host.is_visible(label) {
            host.show_inactive(label);
        }
    }

    /// `render-process-gone`: the window closes and opens again, at most three times a minute.
    pub fn on_renderer_gone(&mut self, host: &dyn Host, label: &str, now_ms: u64) {
        if !self.is_dock(label) {
            return;
        }
        self.close_window(host, label);
        self.reopens.retain(|time| now_ms.saturating_sub(*time) < REOPEN_WINDOW_MS);
        if self.reopens.len() >= REOPEN_MAX {
            return;
        }
        self.reopens.push(now_ms);
        self.reconcile(host);
    }

    /// `move`: the dock cannot be moved by the system; it goes back to its place.
    pub fn on_moved(&mut self, host: &dyn Host, label: &str) {
        let Some(index) = self.entry(label).filter(|_| host.exists(label)) else { return };
        let Some(display) = self.display_of(host, index) else { return };
        let expected = self.placed_bounds(index, &display, &host.displays());
        let Some(current) = host.bounds(label) else { return };
        if current.x != expected.x || current.y != expected.y {
            host.set_bounds(label, expected, Some(&display));
        }
    }

    pub fn on_closed(&mut self, host: &dyn Host, label: &str) {
        self.forget(host, label);
    }

    fn release(&mut self, host: &dyn Host, index: usize) {
        self.windows[index].keyboard = false;
        let label = self.windows[index].label.clone();
        if self.drag.as_ref().is_some_and(|(dragged, _)| *dragged == label) {
            self.drag = None;
        }
        if self.chat_owner.as_deref() != Some(label.as_str()) {
            return;
        }
        self.chat_owner = None;
        let server = self.placement.as_ref().map(|placement| placement.server_id.clone());
        if let (Some(main), Some(server)) = (host.main_window(), server) {
            host.send(&main, CHANNEL_ACTION, json!({ "type": "open-chat", "serverId": server, "seat": null }));
        }
    }

    fn forget(&mut self, host: &dyn Host, label: &str) {
        let Some(index) = self.entry(label) else { return };
        self.release(host, index);
        self.windows.remove(index);
    }

    fn close_window(&mut self, host: &dyn Host, label: &str) {
        self.forget(host, label);
        if host.exists(label) {
            host.close(label);
        }
    }

    pub fn destroy(&mut self, host: &dyn Host) {
        self.destroyed = true;
        self.destroy_windows(host);
    }

    fn destroy_windows(&mut self, host: &dyn Host) {
        for label in self.labels() {
            self.close_window(host, &label);
        }
    }
}

fn tell_seats(host: &dyn Host, server: &str, seats: &[Value]) {
    if let Some(main) = host.main_window() {
        host.send(&main, CHANNEL_ACTION, json!({ "type": "set-seats", "serverId": server, "seats": seats }));
    }
}

fn cut(text: &str, limit: usize) -> String {
    if js_len(text) <= limit {
        return text.to_owned();
    }
    let units: Vec<u16> = text.encode_utf16().take(limit).collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::super::contract::{DockOffset, dock_presentation};
    use super::super::host::Platform;
    use super::super::host::fake::FakeHost;
    use super::*;

    fn laptop() -> Display {
        Display {
            id: 1,
            label: "Built-in Retina Display".into(),
            bounds: Rect::new(0, 0, 1512, 982),
            work_area: Rect::new(0, 25, 1512, 957),
            scale_factor: 2.0,
            internal: true,
            primary: true,
            physical_origin: (0, 0),
        }
    }

    fn monitor() -> Display {
        Display {
            id: 2,
            label: "LG UltraFine".into(),
            bounds: Rect::new(1512, 0, 2560, 1440),
            work_area: Rect::new(1512, 25, 2560, 1415),
            scale_factor: 1.0,
            internal: false,
            primary: false,
            physical_origin: (3024, 0),
        }
    }

    fn presentation(display: Value, edge: &str, size: i64, offsets: Value) -> (Value, DockPlacement) {
        let value = json!({
            "serverId": "local", "display": display, "edge": edge, "autoHide": false, "edgeStrip": false,
            "sizePercent": size, "offsets": offsets,
            "seats": [], "available": [], "availableChannels": [], "agents": [], "chats": [], "results": []
        });
        let placement = dock_presentation(&value).unwrap().unwrap();
        (value, placement)
    }

    fn window_display() -> (Value, DockPlacement) {
        presentation(json!({ "kind": "window" }), "right", 100, json!([]))
    }

    fn host(platform: Platform) -> FakeHost {
        FakeHost::new(platform, vec![laptop(), monitor()]).with_main(Rect::new(1800, 100, 1200, 820))
    }

    #[test]
    fn the_dock_opens_on_the_main_windows_display_and_follows_it() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(window_display()));
        assert_eq!(host.labels(), vec!["dock-1"]);
        let window = host.window("dock-1");
        assert_eq!(window.bounds, Rect::new(3369, 413, 703, 640));
        assert_eq!(window.through, Some(true));
        assert!(!window.focusable);
        assert!(host.log.borrow().contains(&"follow main".to_owned()));
        dock.on_loaded(&host, "dock-1");
        assert!(host.window("dock-1").visible);
        assert_eq!(host.sent_to("dock-1", CHANNEL_PRESENTATION).last(), Some(&window_display().0));
        host.set_bounds("main", Rect::new(100, 100, 1200, 820), None);
        dock.on_main_moved(&host);
        assert_eq!(host.labels(), vec!["dock-1"], "the window is reused");
        assert_eq!(host.window("dock-1").bounds, Rect::new(809, 184, 703, 640));
    }

    #[test]
    fn display_choices_pick_the_dock_windows() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(presentation(json!({ "kind": "all" }), "left", 100, json!([]))));
        assert_eq!(host.labels(), vec!["dock-1", "dock-2"]);
        assert_eq!(host.window("dock-1").bounds.x, 0);
        assert_eq!(host.window("dock-2").bounds.x, 1512);
        dock.publish(&host, Some(presentation(json!({ "kind": "primary" }), "left", 100, json!([]))));
        assert_eq!(host.labels(), vec!["dock-1"]);
        dock.publish(&host, Some(presentation(json!({ "kind": "display", "id": 2 }), "left", 100, json!([]))));
        assert_eq!(host.labels(), vec!["dock-1"], "the spare window moves to the chosen display");
        assert_eq!(host.window("dock-1").bounds.x, 1512);
        dock.publish(&host, Some(presentation(json!({ "kind": "display", "id": 99 }), "left", 100, json!([]))));
        assert_eq!(host.window("dock-1").bounds.x, 1512, "an unknown display falls back to the main window's");
        dock.publish(&host, None);
        assert!(!host.window("dock-1").visible, "no presentation hides the dock");
        assert_eq!(host.labels(), vec!["dock-1"]);
    }

    #[test]
    fn size_and_offsets_place_the_window_and_renamed_displays_keep_their_offset() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        let offsets = json!([{ "displayId": 2, "offset": 0.0 }]);
        dock.publish(&host, Some(presentation(json!({ "kind": "display", "id": 2 }), "right", 70, offsets)));
        assert_eq!(host.window("dock-1").bounds, Rect::new(3369, 25, 703, 448));
        assert!((host.window("dock-1").zoom - 0.7).abs() < 1e-9);
        let renamed = json!([{ "displayId": 77, "offset": 1.0, "bounds": { "x": 1512, "y": 0, "width": 2560, "height": 1440 } }]);
        dock.publish(&host, Some(presentation(json!({ "kind": "display", "id": 2 }), "right", 100, renamed)));
        assert_eq!(host.window("dock-1").bounds, Rect::new(3369, 800, 703, 640));
    }

    #[test]
    fn the_panel_fits_its_extent_and_a_drag_reports_the_offset() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(presentation(json!({ "kind": "primary" }), "right", 100, json!([]))));
        dock.set_extent(&host, "dock-1", Some(Extent { inward: 72, above: 100, below: 100 }));
        assert_eq!(host.window("dock-1").bounds, Rect::new(1440, 404, 72, 200));
        *host.cursor.borrow_mut() = super::super::geometry::Point { x: 1480.0, y: 500.0 };
        dock.drag(&host, "dock-1", DragPhase::Start);
        dock.set_extent(&host, "dock-1", None);
        assert_eq!(host.window("dock-1").bounds.width, 72, "a null extent waits for the drag to end");
        *host.cursor.borrow_mut() = super::super::geometry::Point { x: 1480.0, y: 400.0 };
        dock.drag(&host, "dock-1", DragPhase::Move);
        assert_eq!(host.window("dock-1").bounds, Rect::new(1440, 304, 72, 200));
        *host.cursor.borrow_mut() = super::super::geometry::Point { x: 1480.0, y: 100.0 };
        dock.drag(&host, "dock-1", DragPhase::End);
        assert_eq!(host.window("dock-1").bounds, Rect::new(809, 25, 703, 640), "the deferred null extent applies");
        let moved = host.sent_to("main", CHANNEL_MOVED);
        assert_eq!(moved, vec![json!({ "displayId": 1, "offset": 0.0, "bounds": { "x": 0, "y": 0, "width": 1512, "height": 982 } })]);
        dock.publish(&host, Some(presentation(json!({ "kind": "primary" }), "right", 100, json!([{ "displayId": 1, "offset": 0.0 }]))));
        assert_eq!(host.window("dock-1").bounds.y, 25);
    }

    #[test]
    fn extents_are_only_for_the_mac_panel() {
        let host = host(Platform::Windows);
        let mut dock = Dock::new(Some(WindowKind::Tool));
        dock.publish(&host, Some(presentation(json!({ "kind": "primary" }), "right", 100, json!([]))));
        dock.set_extent(&host, "dock-1", Some(Extent { inward: 72, above: 100, below: 100 }));
        assert_eq!(host.window("dock-1").bounds, Rect::new(809, 184, 703, 640));
    }

    #[test]
    fn windows_tool_docks_take_input_inside_their_region() {
        let host = host(Platform::Windows);
        let mut dock = Dock::new(Some(WindowKind::Tool));
        dock.publish(&host, Some(presentation(json!({ "kind": "primary" }), "right", 125, json!([]))));
        assert_eq!(host.window("dock-1").through, Some(true));
        dock.set_input_region(&host, "dock-1", vec![Rect::new(600, 300, 80, 60)]);
        let window = host.window("dock-1");
        assert_eq!(window.shape, Some(vec![Rect::new(750, 375, 100, 75)]), "zoomed by 1.25");
        assert_eq!(window.through, Some(false), "a fixed region takes the pointer");
        dock.set_input_region(&host, "dock-1", vec![]);
        assert_eq!(host.window("dock-1").shape, Some(vec![]));
        assert_eq!(host.window("dock-1").through, Some(true));
    }

    #[test]
    fn x11_docks_use_the_input_shape() {
        let host = host(Platform::Linux);
        let mut dock = Dock::new(Some(WindowKind::X11));
        dock.publish(&host, Some(presentation(json!({ "kind": "primary" }), "left", 100, json!([]))));
        assert_eq!(host.window("dock-1").shape, Some(vec![]));
        dock.set_input_region(&host, "dock-1", vec![Rect::new(0, 280, 70, 80)]);
        assert_eq!(host.window("dock-1").shape, Some(vec![Rect::new(0, 280, 70, 80)]));
        dock.set_interactive(&host, "dock-1", DockInteractive { interactive: true, keyboard: false });
        assert_eq!(host.window("dock-1").through, None, "X11 never uses pointer pass-through");
    }

    #[test]
    fn interaction_and_keyboard() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(window_display()));
        dock.set_interactive(&host, "dock-1", DockInteractive { interactive: true, keyboard: false });
        assert_eq!(host.window("dock-1").through, Some(false));
        assert!(!host.is_focused("dock-1"));
        dock.set_interactive(&host, "dock-1", DockInteractive { interactive: true, keyboard: true });
        assert!(host.is_focused("dock-1"));
        assert!(host.window("dock-1").focusable);
        dock.set_interactive(&host, "dock-1", DockInteractive::default());
        assert_eq!(host.window("dock-1").through, Some(true));
        assert!(!host.window("dock-1").focusable);
    }

    #[test]
    fn one_dock_owns_the_chat() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(presentation(json!({ "kind": "all" }), "right", 100, json!([]))));
        let open = |seat: Value| {
            super::super::contract::dock_action(&json!({ "type": "open-chat", "serverId": "local", "seat": seat })).unwrap()
        };
        dock.route_action(&host, "dock-1", &open(json!({ "kind": "agent", "id": "a" }))).unwrap();
        assert_eq!(host.sent_to("main", CHANNEL_ACTION).len(), 1);
        dock.route_action(&host, "dock-2", &open(json!({ "kind": "agent", "id": "b" }))).unwrap();
        assert_eq!(host.sent_to("dock-1", CHANNEL_CLOSE_CHAT), vec![Value::Null]);
        dock.route_action(&host, "dock-1", &open(Value::Null)).unwrap();
        assert_eq!(host.sent_to("main", CHANNEL_ACTION).len(), 2, "a close from a dock that does not own the chat is dropped");
        dock.on_main_loaded(&host);
        assert_eq!(host.sent_to("dock-2", CHANNEL_CLOSE_CHAT), vec![Value::Null]);
        dock.route_action(&host, "dock-2", &open(json!({ "kind": "agent", "id": "b" }))).unwrap();
        host.close("dock-2");
        dock.on_closed(&host, "dock-2");
        assert_eq!(
            host.sent_to("main", CHANNEL_ACTION).last(),
            Some(&json!({ "type": "open-chat", "serverId": "local", "seat": null })),
            "a closed chat owner tells the main window"
        );
    }

    fn dock_reclaim(host: &FakeHost) -> Option<(u64, u64)> {
        host.take_timers().into_iter().find_map(|(delay, timer)| match timer {
            Timer::DockReclaim { generation } => Some((delay, generation)),
            _ => None,
        })
    }

    #[test]
    fn the_dock_opens_only_when_it_is_shown() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, None);
        dock.reconcile(&host);
        assert!(host.labels().is_empty(), "no presentation: no window");
        assert_eq!(dock_reclaim(&host), None);
        dock.publish(&host, Some(window_display()));
        assert_eq!(host.labels(), vec!["dock-1"]);
    }

    #[test]
    fn a_hidden_dock_closes_after_the_wait_when_its_page_holds_nothing() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.set_reclaim_ms(5_000);
        dock.publish(&host, Some(window_display()));
        dock.on_loaded(&host, "dock-1");
        host.take_timers();
        dock.publish(&host, None);
        assert!(!host.window("dock-1").visible, "hidden first, as in Electron");
        let (delay, generation) = dock_reclaim(&host).unwrap();
        assert_eq!(delay, 5_000);
        dock.reclaim_due(&host, generation);
        assert!(host.log.borrow().contains(&format!("eval dock-1 {RECLAIM_QUERY}")), "the page is asked first");
        dock.reclaim_answer(&host, "dock-1", false);
        assert_eq!(host.labels(), vec!["dock-1"], "text typed and not sent: the window stays");
        let (_, generation) = dock_reclaim(&host).expect("asked again after the next wait");
        dock.reclaim_due(&host, generation);
        dock.reclaim_answer(&host, "dock-1", true);
        assert!(host.labels().is_empty(), "nothing to keep: closed, its memory goes back");
        assert!(host.sent_to("main", CHANNEL_ACTION).is_empty(), "no chat was open: the main window is not told");
        dock.publish(&host, Some(window_display()));
        assert_eq!(host.labels(), vec!["dock-2"], "shown again: a new window");
        dock.on_loaded(&host, "dock-2");
        assert_eq!(host.sent_to("dock-2", CHANNEL_PRESENTATION), vec![window_display().0]);
        assert!(host.window("dock-2").visible);
    }

    #[test]
    fn a_dock_shown_again_or_holding_the_chat_does_not_close() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(window_display()));
        dock.publish(&host, None);
        let (_, generation) = dock_reclaim(&host).unwrap();
        dock.publish(&host, Some(window_display()));
        dock.reclaim_due(&host, generation);
        dock.reclaim_answer(&host, "dock-1", true);
        assert_eq!(host.labels(), vec!["dock-1"], "shown again before the wait ended");
        let open = super::super::contract::dock_action(
            &json!({ "type": "open-chat", "serverId": "local", "seat": { "kind": "agent", "id": "a" } }),
        )
        .unwrap();
        dock.route_action(&host, "dock-1", &open).unwrap();
        dock.publish(&host, None);
        let (_, generation) = dock_reclaim(&host).unwrap();
        host.log.borrow_mut().clear();
        dock.reclaim_due(&host, generation);
        assert!(host.log.borrow().iter().all(|line| !line.starts_with("eval")), "the chat owner is not asked");
        dock.reclaim_answer(&host, "dock-1", true);
        assert_eq!(host.labels(), vec!["dock-1"], "it holds the open chat");
    }

    #[test]
    fn actions_that_open_the_app_present_the_main_window() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(window_display()));
        let settings = super::super::contract::dock_action(&json!({ "type": "open-settings" })).unwrap();
        dock.route_action(&host, "dock-1", &settings).unwrap();
        assert!(host.log.borrow().contains(&"present main".to_owned()));
        let add = super::super::contract::dock_action(&json!({ "type": "add", "serverId": "local", "seat": { "kind": "agent", "id": "a" } })).unwrap();
        host.log.borrow_mut().clear();
        dock.route_action(&host, "dock-1", &add).unwrap();
        assert!(!host.log.borrow().contains(&"present main".to_owned()));
    }

    #[test]
    fn a_dead_renderer_reopens_at_most_three_times_a_minute() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(window_display()));
        for (step, label) in ["dock-1", "dock-2", "dock-3"].iter().enumerate() {
            dock.on_renderer_gone(&host, label, 1_000 + step as u64);
            assert_eq!(host.labels().len(), 1);
        }
        dock.on_renderer_gone(&host, "dock-4", 2_000);
        assert!(host.labels().is_empty());
        dock.reconcile(&host);
        dock.on_renderer_gone(&host, "dock-5", 70_000);
        assert_eq!(host.labels(), vec!["dock-6"], "a minute later it may reopen again");
    }

    #[test]
    fn displays_are_listed_for_the_settings_page() {
        let host = host(Platform::Mac);
        let mut long = monitor();
        long.label = "é".repeat(250);
        *host.displays.borrow_mut() = vec![laptop(), long];
        let listed = Dock::new(Some(WindowKind::Panel)).list_displays(&host);
        assert_eq!(listed[0], json!({ "id": 1, "label": "Built-in Retina Display", "primary": true, "internal": true }));
        assert_eq!(js_len(listed[1]["label"].as_str().unwrap()), 200);
    }

    #[test]
    fn unavailable_means_no_windows_and_moves_snap_back() {
        let host = host(Platform::Mac);
        let mut none = Dock::new(None);
        none.publish(&host, Some(window_display()));
        assert!(host.labels().is_empty());
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(window_display()));
        host.set_bounds("dock-1", Rect::new(0, 0, 703, 640), None);
        dock.on_moved(&host, "dock-1");
        assert_eq!(host.window("dock-1").bounds, Rect::new(3369, 413, 703, 640));
        dock.destroy(&host);
        assert!(host.labels().is_empty());
    }

    #[test]
    fn a_new_presentation_keeps_the_offset_being_dragged() {
        let host = host(Platform::Mac);
        let mut dock = Dock::new(Some(WindowKind::Panel));
        dock.publish(&host, Some(presentation(json!({ "kind": "primary" }), "right", 100, json!([]))));
        *host.cursor.borrow_mut() = super::super::geometry::Point { x: 0.0, y: 500.0 };
        dock.drag(&host, "dock-1", DragPhase::Start);
        *host.cursor.borrow_mut() = super::super::geometry::Point { x: 0.0, y: 400.0 };
        dock.drag(&host, "dock-1", DragPhase::Move);
        let y = host.window("dock-1").bounds.y;
        let mut next = presentation(json!({ "kind": "primary" }), "right", 100, json!([{ "displayId": 1, "offset": 1.0 }]));
        next.0["seats"] = json!([{}]);
        dock.publish(&host, Some(next));
        assert_eq!(host.window("dock-1").bounds.y, y);
        assert_eq!(
            dock.placement.as_ref().unwrap().offsets,
            vec![DockOffset { display_id: 1, offset: 1.0, bounds: None }]
        );
    }
}
