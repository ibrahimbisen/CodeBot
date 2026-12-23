//! Pane input: the UI shows the page as screencast frames and sends what the user does as
//! `BrowserViewportInput` (port of `dispatchViewportInput` and `viewportSelectionText` in browser-cdp.ts).
//! Frame coordinates are page CSS pixels. Paste and cut keep the TS order: the page's own paste
//! handler first, then `Input.insertText` unless the page took over.
use crate::{
    Res, err,
    input::{Button, SHIFT, Sess, named_key, printable_key_code},
};
use serde_json::{Value, json};

const COMMAND_MODIFIERS: u64 = 2 | 4;
pub const MAX_PANE_TEXT: usize = 1_000_000;

const FOCUSED_SELECTION: &str = r#"
  let doc = document;
  let active = doc.activeElement;
  for (;;) {
    if (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
    else if (active?.tagName === "IFRAME" && active.contentDocument?.activeElement) {
      doc = active.contentDocument;
      active = doc.activeElement;
    } else break;
  }
  const isField = active?.tagName === "TEXTAREA" || active?.tagName === "INPUT";
  const selected = () => {
    if (active?.tagName === "INPUT" && active.type === "password") return "";
    if (isField) {
      const start = active.selectionStart;
      const end = active.selectionEnd;
      return typeof start === "number" && typeof end === "number" ? active.value.slice(start, end) : "";
    }
    const root = active?.getRootNode() ?? doc;
    const selection = typeof root.getSelection === "function" ? root.getSelection() : doc.getSelection();
    return selection?.toString() ?? "";
  };"#;

fn selection_text_script(max: usize) -> String {
    format!(
        "((max) => {{{FOCUSED_SELECTION}\n  const text = selected();\n  return text.length > max ? null : text;\n}})({max})"
    )
}

fn cut_script(expected: &str) -> String {
    format!(
        "((expected) => {{{FOCUSED_SELECTION}\n  const editable = isField ? !active.readOnly && !active.disabled : active?.isContentEditable === true;\n  if (!editable || selected() !== expected) return false;\n  return doc.execCommand(\"delete\");\n}})({})",
        json!(expected)
    )
}

fn paste_script(text: &str) -> String {
    format!(
        "((text) => {{{FOCUSED_SELECTION}\n  const data = new DataTransfer();\n  data.setData(\"text/plain\", text);\n  const event = new ClipboardEvent(\"paste\", {{ clipboardData: data, bubbles: true, cancelable: true, composed: true }});\n  return (active ?? doc.body).dispatchEvent(event);\n}})({})",
        json!(text)
    )
}

#[derive(Clone, Debug, PartialEq)]
pub enum PaneInput {
    Pointer {
        action: PointerAction,
        x: f64,
        y: f64,
        button: Button,
        click_count: u32,
        delta_x: f64,
        delta_y: f64,
        modifiers: u64,
    },
    Key {
        action: KeyAction,
        key: String,
        code: String,
        text: String,
        modifiers: u64,
    },
    Paste {
        text: String,
    },
    Cut {
        text: String,
    },
    /// IME composition: `text` is the composing string (empty ends it); a finished string is sent as `Paste`-free `insertText`.
    Ime {
        text: String,
        selection_start: i64,
        selection_end: i64,
        commit: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerAction {
    Move,
    Down,
    Up,
    Wheel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyAction {
    Down,
    Up,
    Char,
}

fn num(v: &Value, k: &str) -> f64 {
    v[k].as_f64().filter(|n| n.is_finite()).unwrap_or(0.0)
}

impl PaneInput {
    /// Parse and bound the UI message (same field names as the TS union).
    pub fn parse(v: &Value) -> Res<PaneInput> {
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let modifiers = v["modifiers"].as_u64().unwrap_or(0) & 0xf;
        Ok(match v["type"].as_str() {
            Some("pointer") => PaneInput::Pointer {
                action: match v["action"].as_str() {
                    Some("move") => PointerAction::Move,
                    Some("down") => PointerAction::Down,
                    Some("up") => PointerAction::Up,
                    Some("wheel") => PointerAction::Wheel,
                    _ => return err("Unknown pointer action."),
                },
                x: num(v, "x"),
                y: num(v, "y"),
                button: match v["button"].as_str() {
                    Some("right") => Button::Right,
                    Some("middle") => Button::Middle,
                    _ => Button::Left,
                },
                click_count: v["clickCount"].as_u64().unwrap_or(1).min(3) as u32,
                delta_x: num(v, "deltaX"),
                delta_y: num(v, "deltaY"),
                modifiers,
            },
            Some("key") => PaneInput::Key {
                action: match v["action"].as_str() {
                    Some("down") => KeyAction::Down,
                    Some("up") => KeyAction::Up,
                    Some("char") => KeyAction::Char,
                    _ => return err("Unknown key action."),
                },
                key: text("key"),
                code: text("code"),
                text: text("text"),
                modifiers,
            },
            Some(t @ ("paste" | "cut")) => {
                let s = text("text");
                if s.len() > MAX_PANE_TEXT {
                    return err("The text is too long.");
                }
                if t == "paste" {
                    PaneInput::Paste { text: s }
                } else {
                    PaneInput::Cut { text: s }
                }
            }
            Some("ime") => PaneInput::Ime {
                text: text("text"),
                selection_start: v["selectionStart"].as_i64().unwrap_or(0),
                selection_end: v["selectionEnd"].as_i64().unwrap_or(0),
                commit: v["commit"] == json!(true),
            },
            _ => return err("Unknown pane input."),
        })
    }
}

fn shortcut_letter(key: &str, code: &str) -> String {
    let mut it = key.chars();
    if let (Some(c), None) = (it.next(), it.next())
        && c.is_ascii_alphabetic()
    {
        return c.to_ascii_lowercase().to_string();
    }
    match code.strip_prefix("Key") {
        Some(l) if l.len() == 1 && l.as_bytes()[0].is_ascii_uppercase() => l.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn editing_command(action: KeyAction, key: &str, code: &str, modifiers: u64) -> Option<&'static str> {
    let shift = modifiers & u64::from(SHIFT) != 0;
    let rest = modifiers & !u64::from(SHIFT);
    if action != KeyAction::Down || rest & COMMAND_MODIFIERS == 0 || rest & !COMMAND_MODIFIERS != 0 {
        return None;
    }
    match (shortcut_letter(key, code).as_str(), shift) {
        ("a", false) => Some("selectAll"),
        ("z", false) => Some("undo"),
        ("z", true) | ("y", false) => Some("redo"),
        _ => None,
    }
}

/// The CDP calls for a key event of the pane (also used by tests).
pub fn key_event_params(
    action: KeyAction,
    key: &str,
    code: &str,
    text_in: &str,
    modifiers: u64,
) -> Value {
    if action == KeyAction::Char {
        return json!({"type": "char", "modifiers": modifiers, "key": key, "code": code, "text": text_in});
    }
    let named = named_key(key);
    let unmodified = modifiers & !u64::from(SHIFT) == 0;
    let character = if action == KeyAction::Down && unmodified {
        named.as_ref().and_then(|n| n.text.clone())
    } else {
        None
    };
    let printable = if (unmodified || action == KeyAction::Up)
        && named.as_ref().is_none_or(|n| n.vk.is_none())
    {
        printable_key_code(key, code)
    } else {
        None
    };
    let editing_command = editing_command(action, key, code, modifiers);
    let mut m = serde_json::Map::new();
    m.insert(
        "type".into(),
        json!(if action == KeyAction::Up {
            "keyUp"
        } else if character.is_none() {
            "rawKeyDown"
        } else {
            "keyDown"
        }),
    );
    m.insert("modifiers".into(), json!(modifiers));
    m.insert("key".into(), json!(key));
    m.insert("code".into(), json!(code));
    if let Some(n) = &named {
        if let Some(v) = n.vk {
            m.insert("windowsVirtualKeyCode".into(), json!(v));
        }
        if let Some(v) = n.native {
            m.insert("nativeVirtualKeyCode".into(), json!(v));
        }
    }
    if let Some(v) = printable {
        m.insert("windowsVirtualKeyCode".into(), json!(v));
    }
    if let Some(c) = character {
        m.insert("text".into(), json!(c));
        m.insert("unmodifiedText".into(), json!(c));
    }
    if let Some(command) = editing_command {
        m.insert("commands".into(), json!([command]));
    }
    Value::Object(m)
}

#[allow(clippy::too_many_arguments)]
/// Mouse params of a pane pointer event; `held` is the button that is down (for moves).
pub fn mouse_event_params(
    action: PointerAction,
    x: f64,
    y: f64,
    button: Button,
    click_count: u32,
    dx: f64,
    dy: f64,
    modifiers: u64,
    held: Option<Button>,
) -> Value {
    if action == PointerAction::Wheel {
        return json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy, "modifiers": modifiers});
    }
    let (kind, name, buttons, clicks) = match action {
        PointerAction::Move => (
            "mouseMoved",
            held.map_or("none", Button::name),
            held.map_or(0, Button::mask),
            0,
        ),
        PointerAction::Down => ("mousePressed", button.name(), button.mask(), click_count),
        _ => ("mouseReleased", button.name(), 0, click_count),
    };
    json!({"type": kind, "x": x, "y": y, "button": name, "buttons": buttons, "clickCount": clicks, "modifiers": modifiers})
}

/// The document that holds the focus: the page, or a frame (also in another process) down the focus chain (TS `#focusedWorld`).
pub struct World {
    pub sess: Sess,
    pub ctx: i64,
}

const FOCUSED_FRAME_SCRIPT_TAIL: &str = "\n  return active?.tagName === \"IFRAME\" || active?.tagName === \"FRAME\" ? active : null;\n})()";
pub const MAX_FOCUSED_FRAME_DEPTH: usize = 8;

pub(crate) fn focused_frame_script() -> String {
    format!("(() => {{{FOCUSED_SELECTION}{FOCUSED_FRAME_SCRIPT_TAIL}")
}

pub async fn selection_text(w: &World, max: usize) -> Res<Option<String>> {
    let (s, ctx) = (&w.sess, w.ctx);
    let r = s
        .call("Runtime.evaluate", json!({"expression": selection_text_script(max), "contextId": ctx, "returnByValue": true}))
        .await?;
    Ok(r["result"]["value"].as_str().map(String::from))
}

/// Send one pane input. `held` is the pointer button that is down (kept by the caller between events).
/// `world` is the focused document (looked up by the caller for paste and cut only); events go to the page session.
pub async fn dispatch(s: &Sess, input: &PaneInput, held: Option<Button>, world: Option<&World>) -> Res<()> {
    match input {
        PaneInput::Paste { text } => {
            let w = world.ok_or("no focused document")?;
            let r = w.sess
                .call("Runtime.evaluate", json!({"expression": paste_script(text), "contextId": w.ctx, "returnByValue": true}))
                .await?;
            if r["result"]["value"] != json!(false) {
                s.call("Input.insertText", json!({"text": text})).await?;
            }
        }
        PaneInput::Cut { text } => {
            let w = world.ok_or("no focused document")?;
            w.sess.call(
                "Runtime.evaluate",
                json!({"expression": cut_script(text), "contextId": w.ctx, "returnByValue": true}),
            )
            .await?;
        }
        PaneInput::Key {
            action,
            key,
            code,
            text,
            modifiers,
        } => {
            s.call(
                "Input.dispatchKeyEvent",
                key_event_params(*action, key, code, text, *modifiers),
            )
            .await?;
        }
        PaneInput::Pointer {
            action,
            x,
            y,
            button,
            click_count,
            delta_x,
            delta_y,
            modifiers,
        } => {
            s.call(
                "Input.dispatchMouseEvent",
                mouse_event_params(
                    *action,
                    *x,
                    *y,
                    *button,
                    *click_count,
                    *delta_x,
                    *delta_y,
                    *modifiers,
                    held,
                ),
            )
            .await?;
        }
        PaneInput::Ime {
            text,
            selection_start,
            selection_end,
            commit,
        } => {
            if *commit {
                s.call("Input.insertText", json!({"text": text})).await?;
            } else {
                s.call("Input.imeSetComposition", json!({"text": text, "selectionStart": selection_start, "selectionEnd": selection_end})).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_events_follow_ts() {
        // Enter: keyDown with text, key codes
        let v = key_event_params(KeyAction::Down, "Enter", "Enter", "", 0);
        assert_eq!(
            (
                v["type"].as_str(),
                v["text"].as_str(),
                v["windowsVirtualKeyCode"].as_u64()
            ),
            (Some("keyDown"), Some("\r"), Some(13))
        );
        // plain letter: rawKeyDown with printable code, no text (the char event follows)
        let v = key_event_params(KeyAction::Down, "a", "KeyA", "a", 0);
        assert_eq!(
            (
                v["type"].as_str(),
                v["windowsVirtualKeyCode"].as_u64(),
                v.get("text")
            ),
            (Some("rawKeyDown"), Some(65), None)
        );
        // ctrl+a selects all
        let v = key_event_params(KeyAction::Down, "a", "KeyA", "", 2);
        assert_eq!(v["commands"], json!(["selectAll"]));
        for (key, modifiers, command) in [("z", 4, "undo"), ("Z", 12, "redo"), ("y", 2, "redo")] {
            let v = key_event_params(KeyAction::Down, key, "", "", modifiers);
            assert_eq!(v["commands"], json!([command]), "{key}");
        }
        assert!(v.get("windowsVirtualKeyCode").is_none());
        // key up and char
        assert_eq!(
            key_event_params(KeyAction::Up, "a", "KeyA", "", 0)["type"],
            "keyUp"
        );
        assert_eq!(
            key_event_params(KeyAction::Char, "a", "KeyA", "a", 0)["text"],
            "a"
        );
    }

    #[test]
    fn mouse_events_follow_ts() {
        let v = mouse_event_params(
            PointerAction::Move,
            1.0,
            2.0,
            Button::Left,
            1,
            0.0,
            0.0,
            0,
            Some(Button::Right),
        );
        assert_eq!(
            (
                v["type"].as_str(),
                v["button"].as_str(),
                v["buttons"].as_u64(),
                v["clickCount"].as_u64()
            ),
            (Some("mouseMoved"), Some("right"), Some(2), Some(0))
        );
        let v = mouse_event_params(
            PointerAction::Down,
            1.0,
            2.0,
            Button::Middle,
            2,
            0.0,
            0.0,
            0,
            None,
        );
        assert_eq!(
            (
                v["type"].as_str(),
                v["buttons"].as_u64(),
                v["clickCount"].as_u64()
            ),
            (Some("mousePressed"), Some(4), Some(2))
        );
        let v = mouse_event_params(
            PointerAction::Wheel,
            1.0,
            2.0,
            Button::Left,
            1,
            3.0,
            4.0,
            8,
            None,
        );
        assert_eq!(
            (v["type"].as_str(), v["deltaY"].as_f64()),
            (Some("mouseWheel"), Some(4.0))
        );
    }

    #[test]
    fn parse_bounds_input() {
        let p = PaneInput::parse(&json!({"type": "pointer", "action": "down", "x": 5, "y": 6, "button": "right", "clickCount": 9, "modifiers": 255})).unwrap();
        assert!(matches!(
            p,
            PaneInput::Pointer {
                click_count: 3,
                modifiers: 15,
                button: Button::Right,
                ..
            }
        ));
        assert!(PaneInput::parse(&json!({"type": "nope"})).is_err());
        assert!(PaneInput::parse(&json!({"type": "pointer", "action": "fly"})).is_err());
    }
}
