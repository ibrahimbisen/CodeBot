use serde_json::Value;

use crate::mouse::Button;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Move { x: f64, y: f64, modifiers: u64 },
    MoveBy { delta_x: i32, delta_y: i32, modifiers: u64 },
    Button { x: f64, y: f64, button: Button, down: bool, modifiers: u64 },
    Wheel { x: f64, y: f64, delta_x: f64, delta_y: f64, step_x: i32, step_y: i32, modifiers: u64 },
    Key { down: bool, key: String, code: String, modifiers: u64 },
    Text(String),
}

pub fn event_of(value: &Value) -> Option<Event> {
    let text = |name: &str| value.get(name).and_then(Value::as_str);
    let number = |name: &str| value.get(name).and_then(Value::as_f64).filter(|number| number.is_finite()).unwrap_or(0.0);
    let modifiers = value.get("modifiers").and_then(Value::as_u64).unwrap_or(0) & 15;
    match text("type")? {
        "pointer" => {
            let (x, y) = (number("x").clamp(0.0, 1.0), number("y").clamp(0.0, 1.0));
            let button = text("button").map_or(Some(Button::Left), Button::of)?;
            Some(match text("action")? {
                "down" => Event::Button { x, y, button, down: true, modifiers },
                "up" => Event::Button { x, y, button, down: false, modifiers },
                "move" => Event::Move { x, y, modifiers },
                "moveBy" => Event::MoveBy { delta_x: number("deltaX").clamp(-10_000.0, 10_000.0) as i32, delta_y: number("deltaY").clamp(-10_000.0, 10_000.0) as i32, modifiers },
                "wheel" => Event::Wheel {
                    x,
                    y,
                    delta_x: number("deltaX"),
                    delta_y: number("deltaY"),
                    step_x: number("stepX").clamp(-100.0, 100.0) as i32,
                    step_y: number("stepY").clamp(-100.0, 100.0) as i32,
                    modifiers,
                },
                _ => return None,
            })
        }
        "key" => {
            let down = match text("action")? {
                "down" => true,
                "up" => false,
                _ => return None,
            };
            Some(Event::Key { down, key: text("key").unwrap_or_default().to_string(), code: text("code").unwrap_or_default().to_string(), modifiers })
        }
        "text" => text("text").filter(|text| !text.is_empty()).map(|text| Event::Text(text.to_string())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_input_of_the_viewer_becomes_an_event() {
        let press = json!({ "type": "pointer", "action": "down", "x": 0.25, "y": 2.0, "button": "middle", "clickCount": 1, "deltaX": 0, "deltaY": 0, "modifiers": 2 });
        assert_eq!(event_of(&press), Some(Event::Button { x: 0.25, y: 1.0, button: Button::Middle, down: true, modifiers: 2 }));
        let turn = json!({ "type": "pointer", "action": "wheel", "x": 0.5, "y": 0.5, "button": "left", "deltaX": 0, "deltaY": -40.5, "modifiers": 0 });
        assert_eq!(event_of(&turn), Some(Event::Wheel { x: 0.5, y: 0.5, delta_x: 0.0, delta_y: -40.5, step_x: 0, step_y: 0, modifiers: 0 }));
        let slide = json!({ "type": "pointer", "action": "move", "x": 0.5, "y": 0.5 });
        assert_eq!(event_of(&slide), Some(Event::Move { x: 0.5, y: 0.5, modifiers: 0 }));
        let turn_view = json!({ "type": "pointer", "action": "moveBy", "deltaX": -3, "deltaY": 7.9 });
        assert_eq!(event_of(&turn_view), Some(Event::MoveBy { delta_x: -3, delta_y: 7, modifiers: 0 }));
        let key = json!({ "type": "key", "action": "up", "key": "a", "code": "KeyA", "modifiers": 8 });
        assert_eq!(event_of(&key), Some(Event::Key { down: false, key: "a".into(), code: "KeyA".into(), modifiers: 8 }));
        assert_eq!(event_of(&json!({ "type": "text", "text": "hi" })), Some(Event::Text("hi".into())));
    }

    #[test]
    fn unknown_input_is_no_event() {
        assert_eq!(event_of(&json!({ "type": "pointer", "action": "down", "x": 0, "y": 0, "button": "sixth" })), None);
        assert_eq!(event_of(&json!({ "type": "pointer", "action": "shake" })), None);
        assert_eq!(event_of(&json!({ "type": "key", "action": "hold", "key": "a" })), None);
        assert_eq!(event_of(&json!({ "type": "text", "text": "" })), None);
        assert_eq!(event_of(&json!({ "type": "run" })), None);
        assert_eq!(event_of(&json!("pointer")), None);
    }

    #[test]
    fn a_wheel_with_notches_keeps_its_steps() {
        let turn = json!({ "type": "pointer", "action": "wheel", "x": 0.5, "y": 0.5, "deltaX": 0, "deltaY": 100, "stepX": 0, "stepY": 1, "modifiers": 2 });
        assert_eq!(event_of(&turn), Some(Event::Wheel { x: 0.5, y: 0.5, delta_x: 0.0, delta_y: 100.0, step_x: 0, step_y: 1, modifiers: 2 }));
        assert_eq!(event_of(&json!({ "type": "key", "action": "secureAttention" })), None);
        let side = json!({ "type": "pointer", "action": "down", "x": 0.1, "y": 0.2, "button": "back" });
        assert_eq!(event_of(&side), Some(Event::Button { x: 0.1, y: 0.2, button: Button::Back, down: true, modifiers: 0 }));
    }
}
