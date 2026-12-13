//! `route-browser.ts` (`routeBrowser`): the host's browser for Team API peers (tabs, display state, open, activate,
//! back and forward, load, reload, close, preview) and the live view sessions (`browser-view-v1.ts`, served by
//! [`crate::browser_view`]), over the app's browser ([`TeamBrowser`]).
//!
//! Access as in TS (`hiddenTabTest`): an owner or admin sees every tab; a member does not see the tabs of agents that
//! are hidden from the member (404 `error.backend.browserTabNotFound`). The app's browser has no private tabs.
//!
//! Not served (their capabilities are not advertised): user control, teach, page state, permissions, HTTP sign-in,
//! sign-in import, and the cursor, context menu, page copy, viewport and frame size of the live view.
use std::collections::HashMap;
use std::sync::Arc;

use codebot_team::error::HttpError;
use codebot_team::host::{IDENTIFIER_LIMIT, nullable_string, path_identifier, string_field};
use serde_json::{Value, json};

use super::agent_view::AgentView;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::browser_view::BrowserViewGateway;
use crate::ports::BoxFuture;
use crate::texts::text;

/// `INPUT_LIMITS.browserUrl`.
const URL_LIMIT: usize = 8_192;

/// The capabilities of the served routes: the base browser routes (`browser-control`), `browser-navigation`
/// (`/v1/browser/display`, `/v1/browser/load`) and the live view with frame acknowledgements, the clipboard and page
/// dialogs.
pub const CAPABILITIES: [&str; 6] = [
    "browser-control",
    "browser-navigation",
    "browser-view",
    "browser-view-frame-point",
    "browser-view-clipboard",
    "browser-view-dialog-v1",
];

/// What the live view of a tab gives.
pub enum ViewEvent {
    /// A JPEG frame of `width` x `height` pixels.
    Frame { width: u32, height: u32, image: Arc<dyn AsRef<[u8]> + Send + Sync> },
    /// A page dialog (`{ id, type, message }`), or `None` when it closed.
    Dialog(Option<Value>),
    /// The view ended (the tab closed, the browser stopped), with the reason.
    Ended(String),
}

/// A started view: its id and its events.
pub type StartedView = (u64, tokio::sync::mpsc::UnboundedReceiver<ViewEvent>);

/// One action on a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabAction {
    Activate,
    Back,
    Forward,
    Load(String),
    Reload,
    Close,
    /// `capturePreview`: `{ dataUrl, width, height }`.
    Preview,
}

/// The app's browser (`TeamApiBrowser` and the `browser` of `BrowserViewGatewayOptions`). Errors are redacted
/// texts.
pub trait TeamBrowser: Send + Sync {
    /// `listTabs()`: the `BrowserTabInfo` JSON of each tab (`id`, `ownerAgentId`, ...).
    fn list_tabs(&self) -> BoxFuture<'_, Value>;
    /// `getDisplayState()`: `{ tabs, activeTabId }`.
    fn display_state(&self) -> BoxFuture<'_, Value>;
    /// `getControlState()`: `{ sessions }`.
    fn control_state(&self) -> BoxFuture<'_, Value>;
    /// `open(url, ownerThreadId, ownerAgentId, focus)`: the new tab.
    fn open(&self, url: String, owner_thread_id: Option<String>, owner_agent_id: Option<String>, focus: bool)
    -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// An action on a tab: `null`, or the preview.
    fn tab_action(&self, tab_id: String, action: TabAction) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `startView(tabId, ...)`.
    fn start_view(&self, tab_id: String) -> BoxFuture<'_, Result<StartedView, ServiceFailure>>;
    /// The view's stop function.
    fn stop_view(&self, view_id: u64) -> BoxFuture<'_, ()>;
    /// `decodeBrowserViewInput`: the message is a valid `BrowserViewInput`.
    fn check_view_input(&self, input: &Value) -> bool;
    /// `dispatchViewInput(tabId, input)`: a pointer's fractions are of `frame`, the frame the peer saw.
    fn view_input(&self, view_id: u64, input: Value, frame: Option<(u32, u32)>) -> BoxFuture<'_, Result<(), ServiceFailure>>;
    /// `copyViewSelection(tabId, max)`: `None` when the selection is longer.
    fn view_copy(&self, view_id: u64, max: usize) -> BoxFuture<'_, Result<Option<String>, ServiceFailure>>;
    /// `answerViewDialog(tabId, id, accept)`.
    fn view_dialog(&self, view_id: u64, dialog_id: String, accept: bool) -> BoxFuture<'_, Result<(), ServiceFailure>>;
}

/// `hiddenTabTest`: the tabs the member does not see (the agents hidden from the member own them).
pub fn hidden_tabs(tabs: &Value, view: &AgentView) -> Vec<String> {
    if view.admin {
        return Vec::new();
    }
    owners(tabs)
        .into_iter()
        .filter(|(_, owner)| owner.as_ref().is_some_and(|owner| view.hidden.contains(owner)))
        .map(|(id, _)| id)
        .collect()
}

fn owners(tabs: &Value) -> HashMap<String, Option<String>> {
    tabs.as_array()
        .map(|tabs| {
            tabs.iter()
                .filter_map(|tab| {
                    let id = tab.get("id")?.as_str()?.to_string();
                    Some((id, tab.get("ownerAgentId").and_then(Value::as_str).map(str::to_string)))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The display state without the hidden tabs (`activeTabId` is `null` when it is hidden).
pub fn visible_display(display: &Value, hidden: &dyn Fn(&str) -> bool) -> Value {
    let tabs: Vec<Value> = display
        .get("tabs")
        .and_then(Value::as_array)
        .map(|tabs| tabs.iter().filter(|tab| !tab.get("id").and_then(Value::as_str).is_some_and(hidden)).cloned().collect())
        .unwrap_or_default();
    let active = display.get("activeTabId").and_then(Value::as_str).filter(|id| {
        tabs.iter().any(|tab| tab.get("id").and_then(Value::as_str) == Some(*id))
    });
    json!({ "tabs": tabs, "activeTabId": active })
}

/// `visibleControlState(state, hidden)`.
fn visible_control(state: Value, hidden: &dyn Fn(&str) -> bool) -> Value {
    let Some(sessions) = state.get("sessions").and_then(Value::as_array) else { return state };
    let shown: Vec<Value> = sessions
        .iter()
        .filter(|session| !session.get("tabId").and_then(Value::as_str).is_some_and(hidden))
        .cloned()
        .collect();
    if shown.len() == sessions.len() {
        return state;
    }
    json!({ "sessions": shown })
}

fn failure(error: ServiceFailure) -> HttpError {
    error.into_http_unhandled()
}

/// `routeBrowser`. `None`: not a browser route (or no browser in this app).
pub async fn route_browser(
    request: &RouteRequest<'_>,
    gateway: Option<&Arc<BrowserViewGateway>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if !path.starts_with("/v1/browser/") {
        return Ok(None);
    }
    let Some(gateway) = gateway else { return Ok(None) };
    let browser = gateway.port();
    let method = request.method;
    let known = matches!(
        (method, path),
        ("GET", "/v1/browser/tabs" | "/v1/browser/display" | "/v1/browser/control")
            | (
                "POST",
                "/v1/browser/open"
                    | "/v1/browser/activate"
                    | "/v1/browser/navigate"
                    | "/v1/browser/load"
                    | "/v1/browser/reload"
                    | "/v1/browser/close"
                    | "/v1/browser/preview"
                    | "/v1/browser/visible"
                    | "/v1/browser/view/sessions"
            )
    ) || (method == "DELETE" && session_path(path).is_some());
    if !known {
        return Ok(None);
    }
    let tabs = browser.list_tabs().await;
    let hidden_ids = hidden_tabs(&tabs, view);
    let hidden = |id: &str| hidden_ids.iter().any(|hidden| hidden == id);
    let tab_id = |body: &serde_json::Map<String, Value>| -> Result<String, HttpError> {
        let id = string_field(body, "tabId", false, IDENTIFIER_LIMIT)?;
        if hidden(&id) {
            return Err(HttpError::new(404, text("error.backend.browserTabNotFound")));
        }
        Ok(id)
    };
    match (method, path) {
        ("GET", "/v1/browser/tabs") => {
            let visible: Vec<Value> = tabs
                .as_array()
                .map(|tabs| tabs.iter().filter(|tab| !tab.get("id").and_then(Value::as_str).is_some_and(hidden)).cloned().collect())
                .unwrap_or_default();
            Ok(Some(RouteAnswer::Json(200, Value::Array(visible))))
        }
        ("GET", "/v1/browser/display") => {
            let display = browser.display_state().await;
            Ok(Some(RouteAnswer::Json(200, visible_display(&display, &hidden))))
        }
        ("GET", "/v1/browser/control") => {
            let state = browser.control_state().await;
            Ok(Some(RouteAnswer::Json(200, visible_control(state, &hidden))))
        }
        ("POST", "/v1/browser/open") => {
            let body = request.body()?;
            let focus = match body.get("focus") {
                None => false,
                Some(Value::Bool(focus)) => *focus,
                Some(_) => return Err(HttpError::new(400, "focus must be a boolean.")),
            };
            let owner_agent_id = nullable_string(&body, "ownerAgentId", IDENTIFIER_LIMIT)?;
            if owner_agent_id.as_ref().is_some_and(|owner| view.hidden.contains(owner)) {
                return Err(HttpError::new(404, text("error.team.agentNotFound")));
            }
            let url = string_field(&body, "url", false, URL_LIMIT)?;
            let thread = nullable_string(&body, "ownerThreadId", IDENTIFIER_LIMIT)?;
            let opened = browser.open(url, thread, owner_agent_id, focus).await.map_err(failure)?;
            Ok(Some(RouteAnswer::Json(201, opened)))
        }
        ("POST", "/v1/browser/navigate") => {
            let body = request.body()?;
            let direction = string_field(&body, "direction", false, IDENTIFIER_LIMIT)?;
            let action = match direction.as_str() {
                "back" => TabAction::Back,
                "forward" => TabAction::Forward,
                _ => return Err(HttpError::new(400, "Invalid browser navigation direction.")),
            };
            browser.tab_action(tab_id(&body)?, action).await.map_err(failure)?;
            Ok(Some(RouteAnswer::Empty(204)))
        }
        ("POST", "/v1/browser/load") => {
            let body = request.body()?;
            let id = tab_id(&body)?;
            let url = string_field(&body, "url", false, URL_LIMIT)?;
            browser.tab_action(id, TabAction::Load(url)).await.map_err(failure)?;
            Ok(Some(RouteAnswer::Empty(204)))
        }
        ("POST", "/v1/browser/activate" | "/v1/browser/reload" | "/v1/browser/close") => {
            let body = request.body()?;
            let action = match path {
                "/v1/browser/activate" => TabAction::Activate,
                "/v1/browser/reload" => TabAction::Reload,
                _ => TabAction::Close,
            };
            browser.tab_action(tab_id(&body)?, action).await.map_err(failure)?;
            Ok(Some(RouteAnswer::Empty(204)))
        }
        ("POST", "/v1/browser/preview") => {
            let body = request.body()?;
            let preview = browser.tab_action(tab_id(&body)?, TabAction::Preview).await.map_err(failure)?;
            Ok(Some(RouteAnswer::Json(200, preview)))
        }
        ("POST", "/v1/browser/visible") => {
            // The panel of this computer stays as its user left it: a peer shows the tab in its own live view.
            let body = request.body()?;
            if !body.get("visible").is_some_and(Value::is_boolean) {
                return Err(HttpError::new(400, "visible is required."));
            }
            Ok(Some(RouteAnswer::Empty(204)))
        }
        ("POST", "/v1/browser/view/sessions") => {
            let body = request.body()?;
            let id = tab_id(&body)?;
            if !tabs.as_array().is_some_and(|tabs| tabs.iter().any(|tab| tab.get("id").and_then(Value::as_str) == Some(id.as_str()))) {
                return Err(HttpError::new(404, text("error.backend.browserTabNotFound")));
            }
            let session = request.session_id().unwrap_or_default();
            let created = gateway.create_session(&request.member.id, session, &id).map_err(failure)?;
            Ok(Some(RouteAnswer::Json(201, created)))
        }
        ("DELETE", _) => {
            let raw = session_path(path).unwrap_or_default();
            let id = path_identifier(raw, "sessionId")?;
            if !gateway.close_member_session(&id, &request.member.id) {
                return Err(HttpError::new(404, text("error.team.browserSessionNotFound")));
            }
            Ok(Some(RouteAnswer::Empty(204)))
        }
        _ => Ok(None),
    }
}

/// `^/v1/browser/view/sessions/([^/]+)$`.
fn session_path(path: &str) -> Option<&str> {
    path.strip_prefix("/v1/browser/view/sessions/").filter(|rest| !rest.is_empty() && !rest.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_display_hides_the_tabs_and_their_active_tab() {
        let display = json!({ "tabs": [{ "id": "a" }, { "id": "b" }], "activeTabId": "b" });
        let shown = visible_display(&display, &|id| id == "b");
        assert_eq!(shown, json!({ "tabs": [{ "id": "a" }], "activeTabId": null }));
    }

    #[test]
    fn a_session_path_has_one_part() {
        assert_eq!(session_path("/v1/browser/view/sessions/abc"), Some("abc"));
        assert_eq!(session_path("/v1/browser/view/sessions/abc/stream"), None);
        assert_eq!(session_path("/v1/browser/view/sessions/"), None);
    }
}
