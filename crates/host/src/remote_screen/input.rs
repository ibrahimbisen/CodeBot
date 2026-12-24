use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use codebot_team::server::SocketSender;
use serde_json::{Value, json};

use super::{COORDINATE_LIMIT, MAX_TEXT_INPUT, RemoteScreenGateway, ScreenPort};

pub const INPUT_VERSION: u64 = 2;
const POINTER_POLL: Duration = Duration::from_millis(8);
const DISPLAY_AGE: Duration = Duration::from_millis(500);
const LARGEST_SHAPE_SIDE: u32 = 256;
const LARGEST_MOVE_BY: f64 = 10_000.0;
const LARGEST_WHEEL_STEPS: f64 = 100.0;
const POSITION_STEPS: f64 = 65_536.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputAbilities {
    pub pointer: bool,
    pub move_by: bool,
    pub extra_buttons: bool,
    pub wheel_steps: bool,
    pub pinch: bool,
    pub secure_attention: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerShape {
    pub width: u32,
    pub height: u32,
    pub hot_x: i32,
    pub hot_y: i32,
    pub display_width: u32,
    pub rgba: Vec<u8>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PointerState {
    pub visible: bool,
    pub x: f64,
    pub y: f64,
    pub shape_number: u64,
    pub shape: Option<Arc<PointerShape>>,
}

pub(super) fn wanted(hello: &Value) -> (bool, bool) {
    let speaks = hello.get("input").and_then(Value::as_u64).is_some_and(|version| version >= INPUT_VERSION);
    (speaks, speaks && hello.get("pointer").and_then(Value::as_bool) == Some(true))
}

pub(super) fn abilities_message(platform: &str, abilities: &InputAbilities, pointer_in_viewer: bool) -> Value {
    let mut buttons = vec!["left", "middle", "right"];
    if abilities.extra_buttons {
        buttons.extend(["back", "forward"]);
    }
    let pinch = if abilities.pinch {
        Value::from("gesture")
    } else if platform == "darwin" {
        Value::Null
    } else {
        Value::from("wheel")
    };
    json!({
        "type": "input",
        "version": INPUT_VERSION,
        "platform": platform,
        "pointer": if pointer_in_viewer { "viewer" } else { "video" },
        "moveBy": abilities.move_by,
        "buttons": buttons,
        "wheelSteps": abilities.wheel_steps,
        "pinch": pinch,
        "secureAttention": abilities.secure_attention,
    })
}

pub(super) fn checked_input(value: &Value, abilities: &InputAbilities) -> Option<Value> {
    let record = value.as_object()?;
    let text_field = |name: &str, max: usize| {
        record.get(name).and_then(Value::as_str).filter(|text| text.chars().count() <= max).map(str::to_string)
    };
    let number = |name: &str| record.get(name).and_then(Value::as_f64).filter(|n| n.is_finite());
    let modifiers = number("modifiers").unwrap_or(0.0);
    if modifiers.fract() != 0.0 || !(0.0..=15.0).contains(&modifiers) {
        return None;
    }
    let modifiers = modifiers as u64;
    match record.get("type").and_then(Value::as_str)? {
        "pointer" => {
            let action = text_field("action", 8)?;
            if action == "moveBy" {
                if !abilities.move_by {
                    return None;
                }
                let delta = |name: &str| number(name).unwrap_or(0.0).clamp(-LARGEST_MOVE_BY, LARGEST_MOVE_BY).trunc();
                return Some(json!({
                    "type": "pointer", "action": "moveBy", "deltaX": delta("deltaX"), "deltaY": delta("deltaY"), "modifiers": modifiers,
                }));
            }
            let x = number("x").filter(|n| (0.0..=1.0).contains(n))?;
            let y = number("y").filter(|n| (0.0..=1.0).contains(n))?;
            if action == "pinch" {
                if !abilities.pinch {
                    return None;
                }
                let phase = text_field("phase", 8).filter(|p| matches!(p.as_str(), "start" | "change" | "end"))?;
                let scale = number("scale").unwrap_or(1.0).clamp(0.5, 2.0);
                return Some(json!({
                    "type": "pointer", "action": "pinch", "x": x, "y": y, "phase": phase, "scale": scale, "modifiers": modifiers,
                }));
            }
            if !matches!(action.as_str(), "move" | "down" | "up" | "wheel") {
                return None;
            }
            let button = text_field("button", 8).unwrap_or_else(|| "left".into());
            let known = matches!(button.as_str(), "left" | "middle" | "right")
                || (abilities.extra_buttons && matches!(button.as_str(), "back" | "forward"));
            if !known {
                return None;
            }
            let delta = |name: &str| number(name).unwrap_or(0.0).clamp(-COORDINATE_LIMIT, COORDINATE_LIMIT);
            let clicks = number("clickCount").unwrap_or(1.0).clamp(1.0, 3.0).round();
            let mut input = json!({
                "type": "pointer", "action": action, "x": x, "y": y, "button": button, "clickCount": clicks as u64,
                "deltaX": delta("deltaX"), "deltaY": delta("deltaY"), "modifiers": modifiers,
            });
            if action == "wheel" && abilities.wheel_steps {
                let steps = |name: &str| number(name).unwrap_or(0.0).clamp(-LARGEST_WHEEL_STEPS, LARGEST_WHEEL_STEPS).trunc() as i64;
                let (step_x, step_y) = (steps("stepX"), steps("stepY"));
                if step_x != 0 || step_y != 0 {
                    input["stepX"] = step_x.into();
                    input["stepY"] = step_y.into();
                }
            }
            Some(input)
        }
        "key" => {
            let action = text_field("action", 16)?;
            if action == "secureAttention" {
                return abilities.secure_attention.then(|| json!({ "type": "key", "action": "secureAttention" }));
            }
            if !matches!(action.as_str(), "down" | "up") {
                return None;
            }
            let key = text_field("key", 64)?;
            let code = text_field("code", 64).unwrap_or_default();
            Some(json!({ "type": "key", "action": action, "key": key, "code": code, "modifiers": modifiers }))
        }
        "text" => {
            let input = text_field("text", MAX_TEXT_INPUT).filter(|t| !t.is_empty())?;
            Some(json!({ "type": "text", "text": input }))
        }
        _ => None,
    }
}

fn move_kind(input: &Value) -> Option<&str> {
    if input.get("type").and_then(Value::as_str) != Some("pointer") {
        return None;
    }
    input.get("action").and_then(Value::as_str).filter(|action| matches!(*action, "move" | "moveBy"))
}

pub(super) fn is_move(input: &Value) -> bool {
    move_kind(input).is_some()
}

pub(super) fn join_move(waiting: &mut Option<Value>, next: Value) -> Option<Value> {
    let Some(before) = waiting.take() else {
        *waiting = Some(next);
        return None;
    };
    match (move_kind(&before), move_kind(&next)) {
        (Some("moveBy"), Some("moveBy")) => {
            let sum = |name: &str| {
                let part = |input: &Value| input.get(name).and_then(Value::as_f64).unwrap_or(0.0);
                (part(&before) + part(&next)).clamp(-LARGEST_MOVE_BY, LARGEST_MOVE_BY)
            };
            let mut joined = next.clone();
            joined["deltaX"] = sum("deltaX").into();
            joined["deltaY"] = sum("deltaY").into();
            *waiting = Some(joined);
            None
        }
        (Some("move"), Some("move")) => {
            *waiting = Some(next);
            None
        }
        _ => {
            *waiting = Some(next);
            Some(before)
        }
    }
}

fn shape_message(number: u64, shape: &PointerShape) -> Option<Value> {
    let mut message = json!({ "type": "pointerShape", "id": number });
    if let Some(name) = shape.name.as_deref().filter(|name| !name.is_empty() && name.len() <= 32) {
        message["name"] = name.into();
    }
    let sized = shape.width > 0
        && shape.height > 0
        && shape.width <= LARGEST_SHAPE_SIDE
        && shape.height <= LARGEST_SHAPE_SIDE
        && shape.display_width > 0
        && shape.rgba.len() == shape.width as usize * shape.height as usize * 4;
    if sized {
        message["width"] = shape.width.into();
        message["height"] = shape.height.into();
        message["hotX"] = shape.hot_x.clamp(0, shape.width as i32 - 1).into();
        message["hotY"] = shape.hot_y.clamp(0, shape.height as i32 - 1).into();
        message["displayWidth"] = shape.display_width.into();
        message["rgba"] = base64::engine::general_purpose::STANDARD.encode(&shape.rgba).into();
    }
    (sized || message.get("name").is_some()).then_some(message)
}

#[derive(Default)]
pub(super) struct PointerTeller {
    shape: Option<u64>,
    at: Option<(i64, i64, &'static str, u64)>,
}

impl PointerTeller {
    pub fn tell(&mut self, state: &PointerState) -> Vec<Value> {
        let mut messages = Vec::new();
        if self.shape != Some(state.shape_number)
            && let Some(shape) = &state.shape
        {
            self.shape = Some(state.shape_number);
            if let Some(message) = shape_message(state.shape_number, shape) {
                messages.push(message);
            }
        }
        let inside = (0.0..=1.0).contains(&state.x) && (0.0..=1.0).contains(&state.y);
        let shown = if !state.visible {
            "hidden"
        } else if inside {
            "shown"
        } else {
            "away"
        };
        let step = |fraction: f64| (fraction.clamp(0.0, 1.0) * POSITION_STEPS).round() as i64;
        let at = (step(state.x), step(state.y), shown, state.shape_number);
        if self.at != Some(at) {
            self.at = Some(at);
            messages.push(json!({
                "type": "pointerAt",
                "x": at.0 as f64 / POSITION_STEPS,
                "y": at.1 as f64 / POSITION_STEPS,
                "state": shown,
                "shape": state.shape_number,
            }));
        }
        messages
    }
}

pub(super) async fn pointer_loop(
    gateway: Arc<RemoteScreenGateway>,
    port: Arc<dyn ScreenPort>,
    abilities: InputAbilities,
    sender: SocketSender,
    mut in_viewer: tokio::sync::watch::Receiver<bool>,
) {
    let mut drawn = *in_viewer.borrow_and_update();
    sender.send_text(abilities_message(&gateway.platform, &abilities, drawn).to_string());
    let mut tick = tokio::time::interval(POINTER_POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut teller = PointerTeller::default();
    let mut display: Option<(tokio::time::Instant, String)> = None;
    while sender.is_open() {
        tokio::select! {
            changed = in_viewer.changed() => {
                if changed.is_err() {
                    return;
                }
                let now = *in_viewer.borrow_and_update();
                if now != drawn {
                    drawn = now;
                    teller = PointerTeller::default();
                    sender.send_text(abilities_message(&gateway.platform, &abilities, drawn).to_string());
                }
            }
            _ = tick.tick() => {
                if !drawn {
                    continue;
                }
                if display.as_ref().is_none_or(|(read, _)| read.elapsed() >= DISPLAY_AGE) {
                    display = gateway.display_id().await.map(|id| (tokio::time::Instant::now(), id));
                }
                let Some((_, id)) = &display else { continue };
                let Some(state) = port.pointer(id.clone()).await else { continue };
                for message in teller.tell(&state) {
                    sender.send_text(message.to_string());
                }
            }
        }
    }
}

pub mod play {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Button {
        Left,
        Right,
        Middle,
        Back,
        Forward,
    }

    impl Button {
        pub fn of(name: &str) -> Option<Self> {
            Some(match name {
                "left" => Self::Left,
                "right" => Self::Right,
                "middle" => Self::Middle,
                "back" => Self::Back,
                "forward" => Self::Forward,
                _ => return None,
            })
        }

        pub fn number(self) -> u32 {
            match self {
                Self::Left => 0,
                Self::Right => 1,
                Self::Middle => 2,
                Self::Back => 3,
                Self::Forward => 4,
            }
        }
    }

    #[derive(Debug, Default)]
    pub struct Buttons {
        down: Vec<Button>,
    }

    impl Buttons {
        pub fn press(&mut self, button: Button) -> bool {
            if self.down.contains(&button) {
                return false;
            }
            self.down.push(button);
            true
        }

        pub fn release(&mut self, button: Button) -> bool {
            let before = self.down.len();
            self.down.retain(|held| *held != button);
            self.down.len() != before
        }

        pub fn release_all(&mut self) -> Vec<Button> {
            std::mem::take(&mut self.down)
        }

        pub fn drag(&self) -> Option<Button> {
            [Button::Left, Button::Right].into_iter().find(|button| self.down.contains(button)).or_else(|| self.down.first().copied())
        }
    }

    #[derive(Debug, Default)]
    pub struct Carry {
        rest: (f64, f64),
    }

    impl Carry {
        pub fn take(&mut self, delta_x: f64, delta_y: f64) -> (i32, i32) {
            let whole = |rest: &mut f64, add: f64| {
                let add = if add.is_finite() { add.clamp(-10_000.0, 10_000.0) } else { 0.0 };
                if add != 0.0 && *rest != 0.0 && rest.signum() != add.signum() {
                    *rest = 0.0;
                }
                *rest += add;
                let whole = rest.trunc();
                *rest -= whole;
                whole as i32
            };
            (whole(&mut self.rest.0, delta_x), whole(&mut self.rest.1, delta_y))
        }

        pub fn clear(&mut self) {
            self.rest = (0.0, 0.0);
        }
    }

    #[derive(Debug, Default)]
    pub struct Track {
        at: Option<(f64, f64)>,
        carry: Carry,
    }

    impl Track {
        pub fn at(&self) -> Option<(f64, f64)> {
            self.at
        }

        pub fn move_to(&mut self, x: f64, y: f64) -> (i32, i32) {
            let delta = match self.at {
                Some((before_x, before_y)) => self.carry.take(x - before_x, y - before_y),
                None => (0, 0),
            };
            self.at = Some((x, y));
            delta
        }

        pub fn move_by(&mut self, delta_x: f64, delta_y: f64, desk: (f64, f64, f64, f64)) -> ((f64, f64), (i32, i32)) {
            let (left, top, width, height) = desk;
            let (before_x, before_y) = self.at.unwrap_or((left + width / 2.0, top + height / 2.0));
            let x = (before_x + delta_x).clamp(left, left + (width - 1.0).max(0.0));
            let y = (before_y + delta_y).clamp(top, top + (height - 1.0).max(0.0));
            self.at = Some((x, y));
            ((x, y), (delta_x.round() as i32, delta_y.round() as i32))
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Magnify {
        Begin,
        Change(f64),
        End,
    }

    #[derive(Debug, Default)]
    pub struct Pinch {
        active: bool,
    }

    impl Pinch {
        pub fn step(&mut self, phase: &str, scale: f64) -> Vec<Magnify> {
            let mut steps = Vec::new();
            match phase {
                "start" => {
                    if self.active {
                        steps.push(Magnify::End);
                    }
                    self.active = true;
                    steps.push(Magnify::Begin);
                }
                "change" => {
                    if !self.active {
                        self.active = true;
                        steps.push(Magnify::Begin);
                    }
                    let change = if scale.is_finite() { scale.clamp(0.5, 2.0) - 1.0 } else { 0.0 };
                    if change != 0.0 {
                        steps.push(Magnify::Change(change));
                    }
                }
                _ => steps.extend(self.end()),
            }
            steps
        }

        pub fn end(&mut self) -> Option<Magnify> {
            std::mem::take(&mut self.active).then_some(Magnify::End)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::play::{Button, Buttons, Carry, Magnify, Pinch, Track};
    use super::*;

    const ALL: InputAbilities =
        InputAbilities { pointer: true, move_by: true, extra_buttons: true, wheel_steps: true, pinch: true, secure_attention: true };
    const NONE: InputAbilities =
        InputAbilities { pointer: false, move_by: false, extra_buttons: false, wheel_steps: false, pinch: false, secure_attention: false };

    #[test]
    fn the_old_input_is_taken_as_before() {
        let press = json!({"type": "pointer", "action": "down", "x": 0.5, "y": 1, "button": "left"});
        assert_eq!(
            checked_input(&press, &NONE),
            Some(json!({"type": "pointer", "action": "down", "x": 0.5, "y": 1.0, "button": "left", "clickCount": 1, "deltaX": 0.0, "deltaY": 0.0, "modifiers": 0}))
        );
        assert_eq!(checked_input(&press, &ALL), checked_input(&press, &NONE));
        assert!(checked_input(&json!({"type": "pointer", "action": "down", "x": 2, "y": 1}), &ALL).is_none());
        assert!(checked_input(&json!({"type": "key", "action": "down", "key": "a", "code": "KeyA"}), &NONE).is_some());
        assert!(checked_input(&json!({"type": "eval"}), &ALL).is_none());
    }

    #[test]
    fn a_new_input_is_taken_only_when_the_computer_can_play_it() {
        let by = json!({"type": "pointer", "action": "moveBy", "deltaX": -3.7, "deltaY": 1e9, "modifiers": 2});
        assert_eq!(checked_input(&by, &NONE), None);
        assert_eq!(checked_input(&by, &ALL), Some(json!({"type": "pointer", "action": "moveBy", "deltaX": -3.0, "deltaY": 10000.0, "modifiers": 2})));
        let back = json!({"type": "pointer", "action": "down", "x": 0, "y": 0, "button": "back"});
        assert_eq!(checked_input(&back, &NONE), None);
        assert_eq!(checked_input(&back, &ALL).expect("taken")["button"], "back");
        assert_eq!(checked_input(&json!({"type": "pointer", "action": "down", "x": 0, "y": 0, "button": "sixth"}), &ALL), None);
        let pinch = json!({"type": "pointer", "action": "pinch", "x": 0.5, "y": 0.5, "phase": "change", "scale": 9});
        assert_eq!(checked_input(&pinch, &NONE), None);
        assert_eq!(checked_input(&pinch, &ALL).expect("taken")["scale"], 2.0);
        assert_eq!(checked_input(&json!({"type": "pointer", "action": "pinch", "x": 0.5, "y": 0.5, "phase": "boom"}), &ALL), None);
        let wheel = json!({"type": "pointer", "action": "wheel", "x": 0.5, "y": 0.5, "deltaY": 100, "stepY": 1});
        assert_eq!(checked_input(&wheel, &NONE).expect("taken").get("stepY"), None);
        assert_eq!(checked_input(&wheel, &ALL).expect("taken")["stepY"], 1);
        let attention = json!({"type": "key", "action": "secureAttention"});
        assert_eq!(checked_input(&attention, &NONE), None);
        assert_eq!(checked_input(&attention, &ALL), Some(attention.clone()));
        assert_eq!(checked_input(&json!({"type": "key", "action": "hold", "key": "a"}), &ALL), None);
    }

    #[test]
    fn waiting_moves_join_and_other_input_keeps_its_place() {
        let to = |x: f64| json!({"type": "pointer", "action": "move", "x": x, "y": 0.5});
        let by = |x: f64| json!({"type": "pointer", "action": "moveBy", "deltaX": x, "deltaY": 1.0, "modifiers": 0});
        let mut waiting = None;
        assert_eq!(join_move(&mut waiting, to(0.1)), None);
        assert_eq!(join_move(&mut waiting, to(0.2)), None);
        assert_eq!(waiting, Some(to(0.2)), "of two positions the newer one stays");
        assert_eq!(join_move(&mut waiting, by(3.0)), Some(to(0.2)), "a position goes out before a relative move");
        assert_eq!(join_move(&mut waiting, by(4.0)), None);
        assert_eq!(waiting.as_ref().map(|joined| (joined["deltaX"].as_f64(), joined["deltaY"].as_f64())), Some((Some(7.0), Some(2.0))), "relative moves add up");
        assert!(is_move(&by(1.0)) && is_move(&to(0.0)));
        assert!(!is_move(&json!({"type": "pointer", "action": "down"})) && !is_move(&json!({"type": "key", "action": "move"})));
    }

    #[test]
    fn the_viewer_asks_for_the_new_input_in_its_hello() {
        assert_eq!(wanted(&json!({"type": "hello", "video": ["h264"]})), (false, false));
        assert_eq!(wanted(&json!({"type": "hello", "input": 2})), (true, false));
        assert_eq!(wanted(&json!({"type": "hello", "input": 2, "pointer": true})), (true, true));
        assert_eq!(wanted(&json!({"type": "hello", "pointer": true})), (false, false));
        let told = abilities_message("win32", &NONE, false);
        assert_eq!((told["pointer"].as_str(), told["pinch"].as_str(), told["buttons"].as_array().map(Vec::len)), (Some("video"), Some("wheel"), Some(3)));
        let told = abilities_message("darwin", &ALL, true);
        assert_eq!((told["pointer"].as_str(), told["pinch"].as_str(), told["buttons"].as_array().map(Vec::len)), (Some("viewer"), Some("gesture"), Some(5)));
        assert_eq!(abilities_message("darwin", &NONE, false)["pinch"], Value::Null);
    }

    #[test]
    fn the_pointer_is_told_when_it_changes() {
        let shape = Arc::new(PointerShape { width: 2, height: 1, hot_x: 9, hot_y: 0, display_width: 1920, rgba: vec![255, 0, 0, 255, 0, 0, 0, 0], name: None });
        let mut state = PointerState { visible: true, x: 0.25, y: 0.5, shape_number: 1, shape: Some(Arc::clone(&shape)) };
        let mut teller = PointerTeller::default();
        let first = teller.tell(&state);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0], json!({"type": "pointerShape", "id": 1, "width": 2, "height": 1, "hotX": 1, "hotY": 0, "displayWidth": 1920, "rgba": "/wAA/wAAAAA="}));
        assert_eq!(first[1], json!({"type": "pointerAt", "x": 0.25, "y": 0.5, "state": "shown", "shape": 1}));
        assert!(teller.tell(&state).is_empty(), "nothing is told while nothing changes");
        state.x = 0.75;
        assert_eq!(teller.tell(&state), vec![json!({"type": "pointerAt", "x": 0.75, "y": 0.5, "state": "shown", "shape": 1})]);
        state.visible = false;
        assert_eq!(teller.tell(&state)[0]["state"], "hidden");
        state.visible = true;
        state.x = 1.5;
        assert_eq!(teller.tell(&state)[0]["state"], "away");
        state.shape_number = 2;
        state.shape = Some(Arc::new(PointerShape { name: Some("text".into()), rgba: Vec::new(), ..(*shape).clone() }));
        let named = teller.tell(&state);
        assert_eq!(named[0], json!({"type": "pointerShape", "id": 2, "name": "text"}));
        state.shape_number = 3;
        state.shape = Some(Arc::new(PointerShape { width: 4000, ..(*shape).clone() }));
        assert!(teller.tell(&state).iter().all(|message| message["type"] != "pointerShape"), "a picture that is too large is not sent");
    }

    struct Recorder {
        abilities: InputAbilities,
        inputs: std::sync::Mutex<Vec<Value>>,
        released: std::sync::atomic::AtomicU32,
        pointers: std::sync::Mutex<Vec<bool>>,
        at: std::sync::Mutex<PointerState>,
    }

    impl Recorder {
        fn new(abilities: InputAbilities) -> Arc<Self> {
            let shape = Arc::new(PointerShape { width: 1, height: 1, hot_x: 0, hot_y: 0, display_width: 1280, rgba: vec![1, 2, 3, 255], name: None });
            Arc::new(Self {
                abilities,
                inputs: std::sync::Mutex::default(),
                released: std::sync::atomic::AtomicU32::new(0),
                pointers: std::sync::Mutex::default(),
                at: std::sync::Mutex::new(PointerState { visible: true, x: 0.5, y: 0.5, shape_number: 1, shape: Some(shape) }),
            })
        }
    }

    struct NoControl;

    impl crate::remote_screen::VideoControl for NoControl {
        fn request_key_frame(&self) {}
        fn set_bitrate(&self, _kbps: u32) {}
    }

    impl ScreenPort for Recorder {
        fn displays(&self) -> crate::ports::BoxFuture<'_, Vec<Value>> {
            Box::pin(async { vec![json!({ "id": "1", "label": "Main", "width": 1280, "height": 720, "primary": true })] })
        }
        fn screen_allowed(&self) -> bool {
            true
        }
        fn input_allowed(&self) -> bool {
            true
        }
        fn ask_permissions(&self) {}
        fn capture(&self, _display_id: String, _max_width: u32) -> crate::ports::BoxFuture<'_, Result<crate::remote_screen::CapturedFrame, String>> {
            Box::pin(async { Ok(crate::remote_screen::CapturedFrame { width: 2, height: 2, jpeg: vec![0xFF, 0xD8, 1, 2] }) })
        }
        fn stream(&self, _display_id: String, _max_width: u32, _fps: u32, sink: crate::remote_screen::FrameSink) -> crate::ports::BoxFuture<'_, Result<crate::remote_screen::StreamGuard, String>> {
            let _ = sink.send(Some(Arc::new(crate::remote_screen::CapturedFrame { width: 2, height: 2, jpeg: vec![0xFF, 0xD8, 3, 4] })));
            Box::pin(async move { Ok(Box::new(sink) as crate::remote_screen::StreamGuard) })
        }
        fn video(&self, _display_id: String, options: crate::remote_screen::VideoOptions, sink: crate::remote_screen::VideoSink) -> crate::ports::BoxFuture<'_, Result<crate::remote_screen::VideoStream, String>> {
            self.pointers.lock().unwrap().push(options.show_pointer);
            let _ = sink.send(crate::remote_screen::VideoFrame { width: 1280, height: 720, key: true, description: Some(Arc::new(vec![1, 100, 0, 31])), data: vec![2; 50] });
            Box::pin(async move { Ok(crate::remote_screen::VideoStream { guard: Box::new(sink), control: Arc::new(NoControl) }) })
        }
        fn clipboard_count(&self) -> crate::ports::BoxFuture<'_, i64> {
            Box::pin(async { 0 })
        }
        fn clipboard_text(&self) -> crate::ports::BoxFuture<'_, Option<String>> {
            Box::pin(async { None })
        }
        fn set_clipboard(&self, _text: String) -> crate::ports::BoxFuture<'_, Option<i64>> {
            Box::pin(async { None })
        }
        fn names(&self) -> (String, String) {
            ("Mac".into(), "me".into())
        }
        fn input(&self, _display_id: String, input: Value) -> crate::ports::BoxFuture<'_, Result<(), String>> {
            self.inputs.lock().unwrap().push(input);
            Box::pin(async { Ok(()) })
        }
        fn release_input(&self) {
            self.released.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        fn input_abilities(&self) -> InputAbilities {
            self.abilities
        }
        fn pointer(&self, _display_id: String) -> crate::ports::BoxFuture<'_, Option<PointerState>> {
            let state = self.at.lock().unwrap().clone();
            Box::pin(async move { Some(state) })
        }
        fn confirm(&self, _who: String) -> crate::ports::BoxFuture<'_, bool> {
            Box::pin(async { true })
        }
    }

    struct Upgrades(Arc<RemoteScreenGateway>);

    impl codebot_team::server::Handler for Upgrades {
        fn handle(&self, request: codebot_team::server::HttpRequest) -> codebot_team::server::HandlerFuture {
            let response = match crate::remote_screen::stream_session_id(&request.target) {
                Some(id) => self.0.upgrade(id, &request.headers),
                None => codebot_team::server::HttpResponse::empty(404),
            };
            Box::pin(async move { response })
        }
    }

    type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

    async fn viewer(gateway: &Arc<RemoteScreenGateway>, port: u16, device: &str, hello: Value) -> Socket {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let member = codebot_team::store::MemberSummary {
            id: "m1".into(),
            username: "owner".into(),
            email: None,
            name: None,
            avatar_url: None,
            chat_color: None,
            role: codebot_team::auth::TeamRole::Owner,
            created_at: "2026-01-02T03:04:05.000Z".into(),
            disabled: false,
        };
        let session = gateway.create_session(&member, device, Some("server".into()), "http://host").await.expect("a session");
        let id = session["id"].as_str().expect("an id").to_string();
        let mut request = format!("ws://127.0.0.1:{port}/v1/remote-screen/sessions/{id}/stream").into_client_request().expect("a request");
        request.headers_mut().insert("X-CodeBot-WebRTC-Session", device.parse().expect("a header"));
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the stream socket");
        socket.send(tokio_tungstenite::tungstenite::Message::text(hello.to_string())).await.expect("hello");
        socket
    }

    async fn text_of(socket: &mut Socket, kind: &str) -> Value {
        use futures_util::StreamExt;
        loop {
            let message = tokio::time::timeout(Duration::from_secs(5), socket.next()).await.unwrap_or_else(|_| panic!("no {kind} in time")).expect("open").expect("a message");
            if let tokio_tungstenite::tungstenite::Message::Text(text) = message {
                let value: Value = serde_json::from_str(&text).expect("json");
                if value["type"] == kind {
                    return value;
                }
            }
        }
    }

    async fn say(socket: &mut Socket, value: Value) {
        use futures_util::SinkExt;
        socket.send(tokio_tungstenite::tungstenite::Message::text(value.to_string())).await.expect("sent");
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let limit = tokio::time::Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(tokio::time::Instant::now() < limit, "{what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_new_viewers_draw_the_pointer_and_follow_the_computer() {
        let gateway = RemoteScreenGateway::new("win32", None);
        let port = Recorder::new(ALL);
        gateway.set_port(Arc::clone(&port) as Arc<dyn ScreenPort>);
        let server = codebot_team::server::listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        let hello = json!({ "type": "hello", "video": ["h264"], "input": 2, "pointer": true });
        let mut first = viewer(&gateway, server.port(), "team-1", hello.clone()).await;
        let mut second = viewer(&gateway, server.port(), "team-2", hello).await;
        for socket in [&mut first, &mut second] {
            let mut told = text_of(socket, "input").await;
            if told["pointer"] == "video" {
                told = text_of(socket, "input").await;
            }
            assert_eq!((told["pointer"].as_str(), told["platform"].as_str(), told["moveBy"].as_bool()), (Some("viewer"), Some("win32"), Some(true)));
            assert_eq!(text_of(socket, "pointerShape").await["rgba"], "AQID/w==");
            assert_eq!(text_of(socket, "pointerAt").await["state"], "shown");
        }
        assert_eq!(*port.pointers.lock().unwrap(), vec![false, false], "the video of each viewer has no pointer in it");
        say(&mut first, json!({ "type": "pointer", "action": "moveBy", "deltaX": 4, "deltaY": -2 })).await;
        say(&mut first, json!({ "type": "pointer", "action": "down", "x": 0.1, "y": 0.2, "button": "forward" })).await;
        until("the input reached the computer", || port.inputs.lock().unwrap().len() == 2).await;
        assert_eq!(port.inputs.lock().unwrap()[0], json!({ "type": "pointer", "action": "moveBy", "deltaX": 4.0, "deltaY": -2.0, "modifiers": 0 }));
        port.at.lock().unwrap().x = 0.125;
        for socket in [&mut first, &mut second] {
            let mut at = text_of(socket, "pointerAt").await;
            while at["x"] != 0.125 {
                at = text_of(socket, "pointerAt").await;
            }
        }
        say(&mut first, json!({ "type": "video", "codec": "jpeg" })).await;
        assert_eq!(text_of(&mut first, "input").await["pointer"], "video", "the pointer is in the JPEG picture again");
        drop(first);
        until("the held input is released", || port.released.load(std::sync::atomic::Ordering::SeqCst) == 1).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_old_viewer_keeps_the_pointer_in_the_video_and_gets_no_new_message() {
        use futures_util::StreamExt;
        let gateway = RemoteScreenGateway::new("darwin", None);
        let port = Recorder::new(ALL);
        gateway.set_port(Arc::clone(&port) as Arc<dyn ScreenPort>);
        let server = codebot_team::server::listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        let mut socket = viewer(&gateway, server.port(), "team-1", json!({ "type": "hello", "video": ["h264"] })).await;
        assert_eq!(text_of(&mut socket, "stream").await["codec"], "h264");
        say(&mut socket, json!({ "type": "pointer", "action": "down", "x": 0.5, "y": 0.5, "button": "left" })).await;
        until("the old input still works", || port.inputs.lock().unwrap().len() == 1).await;
        assert_eq!(*port.pointers.lock().unwrap(), vec![true], "the pointer stays in the video");
        port.at.lock().unwrap().x = 0.9;
        say(&mut socket, json!({ "type": "ping", "t": 1 })).await;
        loop {
            let message = tokio::time::timeout(Duration::from_secs(5), socket.next()).await.expect("in time").expect("open").expect("a message");
            let tokio_tungstenite::tungstenite::Message::Text(text) = message else { continue };
            let value: Value = serde_json::from_str(&text).expect("json");
            assert!(!matches!(value["type"].as_str(), Some("input" | "pointerAt" | "pointerShape")), "{value}");
            if value["type"] == "pong" {
                break;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_input_of_a_live_test_does_nothing_on_the_computer() {
        let gateway = RemoteScreenGateway::new("darwin", None);
        let port = Recorder::new(ALL);
        gateway.set_port(Arc::clone(&port) as Arc<dyn ScreenPort>);
        let server = codebot_team::server::listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        let mut socket = viewer(&gateway, server.port(), "team-1", json!({ "type": "hello", "video": ["h264"] })).await;
        let id = gateway.sessions().keys().next().cloned().expect("a session");
        gateway.test(&id, "m1", "start").await.unwrap_or_else(|error| panic!("{}", error.message));
        say(&mut socket, json!({ "type": "pointer", "action": "move", "x": 0.4, "y": 0.5 })).await;
        say(&mut socket, json!({ "type": "pointer", "action": "down", "x": 0.5, "y": 0.5, "button": "left" })).await;
        say(&mut socket, json!({ "type": "key", "action": "down", "key": "1", "code": "Digit1" })).await;
        let mut status = Value::Null;
        for _ in 0..500 {
            status = gateway.test(&id, "m1", "status").await.unwrap_or_else(|error| panic!("{}", error.message));
            if status["mouse"] == true && status["keyboard"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!((&status["mouse"], &status["keyboard"]), (&json!(true), &json!(true)));
        assert_eq!(*port.inputs.lock().unwrap(), Vec::<Value>::new(), "nothing is clicked or typed on the computer");
        gateway.test(&id, "m1", "stop").await.unwrap_or_else(|error| panic!("{}", error.message));
        say(&mut socket, json!({ "type": "key", "action": "down", "key": "a", "code": "KeyA" })).await;
        until("the input works after the test", || port.inputs.lock().unwrap().len() == 1).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_computer_without_the_new_input_drops_it() {
        let gateway = RemoteScreenGateway::new("darwin", None);
        let port = Recorder::new(NONE);
        gateway.set_port(Arc::clone(&port) as Arc<dyn ScreenPort>);
        let server = codebot_team::server::listen_loopback(Arc::new(Upgrades(Arc::clone(&gateway))), None).await.expect("a server");
        let mut socket = viewer(&gateway, server.port(), "team-1", json!({ "type": "hello", "video": ["h264"], "input": 2, "pointer": true })).await;
        let told = text_of(&mut socket, "input").await;
        assert_eq!((told["pointer"].as_str(), told["moveBy"].as_bool(), told["secureAttention"].as_bool()), (Some("video"), Some(false), Some(false)));
        for refused in [
            json!({ "type": "pointer", "action": "moveBy", "deltaX": 4, "deltaY": 1 }),
            json!({ "type": "pointer", "action": "down", "x": 0.5, "y": 0.5, "button": "back" }),
            json!({ "type": "pointer", "action": "pinch", "x": 0.5, "y": 0.5, "phase": "start" }),
            json!({ "type": "key", "action": "secureAttention" }),
        ] {
            say(&mut socket, refused).await;
        }
        say(&mut socket, json!({ "type": "key", "action": "down", "key": "a", "code": "KeyA" })).await;
        until("the key reached the computer", || !port.inputs.lock().unwrap().is_empty()).await;
        assert_eq!(port.inputs.lock().unwrap().len(), 1);
        assert_eq!(port.inputs.lock().unwrap()[0]["type"], "key");
        assert_eq!(*port.pointers.lock().unwrap(), vec![true]);
    }

    #[test]
    fn two_buttons_are_down_together_and_the_drag_has_one_kind() {
        let mut buttons = Buttons::default();
        assert_eq!(buttons.drag(), None);
        assert!(buttons.press(Button::Middle));
        assert_eq!(buttons.drag(), Some(Button::Middle));
        assert!(buttons.press(Button::Right));
        assert!(!buttons.press(Button::Right));
        assert_eq!(buttons.drag(), Some(Button::Right));
        assert!(buttons.press(Button::Left));
        assert_eq!(buttons.drag(), Some(Button::Left));
        assert!(buttons.release(Button::Left));
        assert!(!buttons.release(Button::Left));
        assert_eq!(buttons.release_all(), vec![Button::Middle, Button::Right]);
        assert_eq!((Button::of("back").map(Button::number), Button::of("forward").map(Button::number), Button::of("fourth")), (Some(3), Some(4), None));
    }

    #[test]
    fn a_small_scroll_is_not_lost() {
        let mut carry = Carry::default();
        assert_eq!(carry.take(0.0, 0.4), (0, 0));
        assert_eq!(carry.take(0.0, 0.4), (0, 0));
        assert_eq!(carry.take(0.0, 0.4), (0, 1));
        assert_eq!(carry.take(2.5, -0.4), (2, 0), "a turn the other way starts again");
        assert_eq!(carry.take(f64::NAN, f64::INFINITY), (0, 0));
        let mut sum = 0;
        carry.clear();
        for _ in 0..100 {
            sum += carry.take(0.0, 0.25).1;
        }
        assert_eq!(sum, 25);
    }

    #[test]
    fn a_move_has_the_distance_from_the_last_position() {
        let mut track = Track::default();
        assert_eq!(track.move_to(100.0, 100.0), (0, 0));
        assert_eq!(track.move_to(103.0, 98.0), (3, -2));
        let desk = (0.0, 0.0, 200.0, 150.0);
        assert_eq!(track.move_by(10.0, 10.0, desk), ((113.0, 108.0), (10, 10)));
        assert_eq!(track.move_by(500.0, -500.0, desk), ((199.0, 0.0), (500, -500)), "the position stays on the desk, the distance is whole");
        assert_eq!(Track::default().move_by(1.0, 1.0, desk).0, (101.0, 76.0));
    }

    #[test]
    fn a_pinch_begins_one_time_and_ends_one_time() {
        let mut pinch = Pinch::default();
        assert_eq!(pinch.step("change", 1.1), vec![Magnify::Begin, Magnify::Change(1.1 - 1.0)]);
        assert_eq!(pinch.step("start", 1.0), vec![Magnify::End, Magnify::Begin]);
        assert_eq!(pinch.step("change", 1.0), vec![]);
        assert_eq!(pinch.step("end", 1.0), vec![Magnify::End]);
        assert_eq!(pinch.step("end", 1.0), vec![]);
        assert_eq!(pinch.end(), None);
    }
}
