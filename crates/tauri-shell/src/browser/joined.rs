//! The browser channels while a joined server is open (`routeToServer(remoteServers.activeServerId, ...)` of
//! `src/main/ipc/browser-handlers.ts`): a request goes to the browser of that server, and the live view shows its tab.
use std::sync::Arc;

use codebot_browser::app::inputs::{self, NavigateInput, ViewInput};
use codebot_browser::app::text::{AppError, AppResult};
use codebot_browser::app::{BoxFuture, FilePick};
use codebot_core::channels::servers::{DroppedFiles, Failure, OpenServerBrowser, ViewFrame, ViewWindows};
use serde_json::{Value, json};
use tauri::{Emitter, Manager};

use super::{Browser, DISPLAY_STATE_EVENT, LIVE_VIEW_EVENT, Shared, live_view_message};
use crate::shell;

/// The windows of the app that show the live view of a joined server's tab.
pub(super) struct Windows(pub(super) Arc<Shared>);

impl ViewWindows for Windows {
    fn event(&self, owner: &str, event: Value) {
        if !self.0.send(owner, live_view_message(&event, &[])) {
            let _ = self.0.app.emit_to(owner, shell::IPC_EVENT, json!({ "channel": LIVE_VIEW_EVENT, "value": event }));
        }
    }

    fn frame(&self, owner: &str, tab_id: &str, frame: ViewFrame<'_>) {
        let header = json!({
            "type": "frame", "tabId": tab_id, "sequence": frame.sequence, "width": frame.width, "height": frame.height,
        });
        self.0.send(owner, live_view_message(&header, frame.image));
    }

    fn write_clipboard(&self, text: String) {
        let Some(core) = self.0.app.try_state::<Arc<crate::core::Core>>() else { return };
        let effects = core.app_services().shell();
        tauri::async_runtime::spawn(async move {
            let _ = effects.write_clipboard_text(&text).await;
        });
    }

    fn frame_size(&self, owner: &str) -> Option<(u32, u32)> {
        let size = self.0.app.get_webview_window(owner)?.inner_size().ok()?;
        Some((size.width, size.height))
    }

    fn display_state(&self, state: Value) {
        let _ = shell::emit_to_all_windows(&self.0.app, DISPLAY_STATE_EVENT, state);
    }

    fn pick_files(&self, owner: &str, multiple: bool) -> BoxFuture<Option<Vec<String>>> {
        super::pick_files(&self.0.app, owner, if multiple { FilePick::Files } else { FilePick::File })
    }
}

/// The checked payload of a request that the open server answers, as the body of its route; `None` for a channel that
/// this computer always answers.
fn request(channel: &str, value: &Value) -> Option<AppResult<Value>> {
    let request = match channel {
        "browser:open" => inputs::parse_open(value).map(|open| {
            let mut body = json!({ "url": open.url, "focus": open.focus });
            for (field, owner) in [("ownerThreadId", open.owner_thread_id), ("ownerAgentId", open.owner_agent_id)] {
                if let Some(owner) = owner {
                    body[field] = owner.into();
                }
            }
            body
        }),
        "browser:activate"
        | "browser:reload"
        | "browser:close"
        | "browser:stop"
        | "browser:take-control"
        | "browser:release-control"
        | "browser:teach-start"
        | "browser:capture-preview" => inputs::tab_id(value).map(|tab| json!({ "tabId": tab })),
        "browser:navigate" => inputs::parse_navigate(value).map(|navigate| match navigate {
            NavigateInput::Url { tab_id, url } => json!({ "tabId": tab_id, "url": url }),
            NavigateInput::Direction { tab_id, back } => json!({ "tabId": tab_id, "direction": if back { "back" } else { "forward" } }),
        }),
        "browser:teach-stop" => inputs::parse_teach_stop(value).map(|(tab, save)| json!({ "tabId": tab, "save": save })),
        "browser:answer-permission" => inputs::decode_permission_answer(value).map(|_| value.clone()),
        "browser:http-sign-in-answer" => inputs::parse_http_sign_in_answer(value).map(http_sign_in),
        "browser:list-tabs" | "browser:get-display-state" | "browser:get-control-state" => Ok(Value::Null),
        _ => return None,
    };
    Some(request)
}

fn http_sign_in(answer: inputs::HttpSignInInput) -> Value {
    match answer {
        inputs::HttpSignInInput::Cancel { tab_id } => json!({ "tabId": tab_id, "cancel": true }),
        inputs::HttpSignInInput::Answer { tab_id, username, password } => {
            json!({ "tabId": tab_id, "username": username, "password": password })
        }
    }
}

pub(super) fn app_error(failure: Failure) -> AppError {
    AppError { message: failure.message(), reference: failure.reference() }
}

/// The checked input of a live view as the wire has it (`BrowserViewInput`).
fn view_input(input: ViewInput) -> Value {
    match input {
        ViewInput::Ack { sequence } => json!({ "type": "ack", "sequence": sequence }),
        ViewInput::Paste { text } => json!({ "type": "paste", "text": text }),
        ViewInput::Cut { text } => json!({ "type": "cut", "text": text }),
        ViewInput::Copy => json!({ "type": "copy" }),
        ViewInput::Ime { text, commit, .. } => json!({ "type": "ime", "text": text, "commit": commit.unwrap_or(false) }),
        ViewInput::Dialog { id, accept } => json!({ "type": "dialog", "id": id, "accept": accept }),
        ViewInput::Pointer { action, x, y, sequence, button, click_count, delta_x, delta_y, modifiers } => {
            let mut pointer = json!({
                "type": "pointer", "action": action, "x": x, "y": y, "button": button, "clickCount": click_count,
                "deltaX": delta_x, "deltaY": delta_y, "modifiers": modifiers,
            });
            if let Some(sequence) = sequence {
                pointer["sequence"] = sequence.into();
            }
            pointer
        }
        ViewInput::Key { action, key, code, text, modifiers } => {
            json!({ "type": "key", "action": action, "key": key, "code": code, "text": text, "modifiers": modifiers })
        }
    }
}

impl Browser {
    /// The answer of the open joined server; `None` when this computer answers the request.
    pub(super) async fn joined_answer(
        &self,
        joined: &OpenServerBrowser,
        sender: &str,
        channel: &str,
        value: &Value,
    ) -> Option<AppResult<Value>> {
        match channel {
            "browser:stop-live-view" => {
                joined.browser().stop_view(Some(sender)).await;
                return None;
            }
            "browser:send-live-view-input" if joined.browser().active() => {
                return Some(inputs::decode_view_input(value).map(|input| {
                    joined.browser().send_input(&view_input(input));
                    Value::Null
                }));
            }
            "browser:drop-live-view-files" if joined.browser().active() => {
                return Some(inputs::decode_live_view_drop(value).and_then(|drop| {
                    let dropped = DroppedFiles { paths: drop.paths, x: drop.x, y: drop.y, sequence: drop.sequence };
                    joined.browser().drop_files(dropped).map(|()| Value::Null).map_err(app_error)
                }));
            }
            _ => {}
        }
        let input = request(channel, value);
        let starts = channel == "browser:start-live-view";
        let shows = channel == "browser:set-visible" && value["visible"] == true;
        if input.is_none() && !starts && !shows {
            return None;
        }
        let Some(server) = joined.server().await else {
            if starts {
                joined.browser().stop_view(None).await;
            }
            return None;
        };
        if starts {
            let tab = match inputs::tab_id(value) {
                Ok(tab) => tab,
                Err(error) => return Some(Err(error)),
            };
            if let Some(service) = self.service.started() {
                service.stop_live_view(sender).await;
            }
            let started = joined.browser().start_view(&server, &tab, sender).await;
            return Some(started.map(|()| Value::Null).map_err(app_error));
        }
        match input {
            Some(Ok(body)) => Some(joined.browser().call(&server, channel, body).await.map_err(app_error)),
            Some(Err(error)) => Some(Err(error)),
            None => Some(Ok(Value::Null)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_checked_and_has_the_body_of_its_route() {
        let body = |channel: &str, value: Value| request(channel, &value).unwrap().map_err(|error| error.message);
        assert_eq!(
            body("browser:open", json!({ "url": "https://a.test/", "ownerAgentId": "a1", "extra": 1 })),
            Ok(json!({ "url": "https://a.test/", "focus": false, "ownerAgentId": "a1" }))
        );
        assert_eq!(body("browser:close", json!("t1")), Ok(json!({ "tabId": "t1" })));
        assert!(body("browser:close", json!({ "tabId": "t1" })).is_err());
        assert_eq!(body("browser:navigate", json!({ "tabId": "t1", "direction": "back" })), Ok(json!({ "tabId": "t1", "direction": "back" })));
        assert_eq!(
            body("browser:navigate", json!({ "tabId": "t1", "url": "https://a.test/" })),
            Ok(json!({ "tabId": "t1", "url": "https://a.test/" }))
        );
        assert_eq!(body("browser:teach-stop", json!({ "tabId": "t1", "save": true })), Ok(json!({ "tabId": "t1", "save": true })));
        assert_eq!(
            body("browser:http-sign-in-answer", json!({ "tabId": "t1", "username": "u", "password": "p", "extra": 1 })),
            Ok(json!({ "tabId": "t1", "username": "u", "password": "p" }))
        );
        for channel in ["browser:window-open", "browser:set-visible", "browser:drop-live-view-files", "browser:start-live-view"] {
            assert!(request(channel, &Value::Null).is_none(), "{channel}");
        }
    }

    #[test]
    fn an_input_of_the_live_view_keeps_its_wire_form() {
        for input in [
            json!({ "type": "ack", "sequence": 4 }),
            json!({ "type": "paste", "text": "a" }),
            json!({ "type": "copy" }),
            json!({ "type": "dialog", "id": "d1", "accept": true }),
            json!({ "type": "key", "action": "down", "key": "a", "code": "KeyA", "text": "a", "modifiers": 1 }),
        ] {
            assert_eq!(view_input(inputs::decode_view_input(&input).unwrap()), input);
        }
        let pointer = json!({ "type": "pointer", "action": "down", "x": 0.5, "y": 1.0, "button": "left", "sequence": 3 });
        let sent = view_input(inputs::decode_view_input(&pointer).unwrap());
        assert_eq!((&sent["x"], &sent["sequence"], &sent["clickCount"]), (&json!(0.5), &json!(3), &json!(1)));
        let composed = view_input(inputs::decode_view_input(&json!({ "type": "ime", "text": "é", "commit": true })).unwrap());
        assert_eq!(composed, json!({ "type": "ime", "text": "é", "commit": true }));
    }
}
