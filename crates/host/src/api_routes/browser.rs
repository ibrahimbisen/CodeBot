//! `route-browser.ts` (`routeBrowser`): the host's browser for Team API peers (tabs, display state, open, activate,
//! back and forward, load, reload, close, preview) and the live view sessions (`browser-view-v1.ts`, served by
//! [`crate::browser_view`]), over the app's browser ([`TeamBrowser`]).
//!
//! Access as in TS (`hiddenTabTest`): an owner or admin sees every tab; a member does not see the tabs of agents that
//! are hidden from the member, or a private tab (404 `error.backend.browserTabNotFound`).
//!
//! Also served: user control, teach, page state, permissions, HTTP sign-in and sign-in import (cookies and local
//! storage), the panel's visibility, and the cursor, context menu, page copy, viewport, frame size and files of the live
//! view.
use std::collections::HashMap;
use std::sync::Arc;

use codebot_team::error::HttpError;
use codebot_team::host::{IDENTIFIER_LIMIT, nullable_string, path_identifier, string_field};
use serde_json::{Value, json};

use super::agent_view::AgentView;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::browser_view::BrowserViewGateway;
use crate::ports::{BoxFuture, ControlHolder};
use crate::texts::text;

/// `INPUT_LIMITS.browserUrl`.
const URL_LIMIT: usize = 8_192;
const FILE_NAME_LIMIT: usize = 1_024;

/// The capabilities of the served routes: the base browser routes (`browser-control`), `browser-navigation`
/// (`/v1/browser/display`, `/v1/browser/load`) and the live view with frame acknowledgements, the clipboard and page
/// dialogs.
pub const CAPABILITIES: [&str; 19] = [
    "browser-control",
    "browser-navigation",
    "browser-view",
    "browser-view-frame-point",
    "browser-view-clipboard",
    "browser-view-dialog-v1",
    "browser-view-cursor",
    "browser-view-context-menu",
    "browser-view-page-copy-v1",
    "browser-view-viewport",
    "browser-view-frame-size",
    "browser-view-files-v1",
    USER_CONTROL,
    TEACH,
    PAGE_STATE,
    PERMISSIONS,
    HTTP_SIGN_IN,
    SIGN_IN,
    SIGN_IN_STORAGE,
];

pub const USER_CONTROL: &str = "browser-user-control";
pub const TEACH: &str = "browser-teach-v1";
pub const PAGE_STATE: &str = "browser-page-state";
pub const PERMISSIONS: &str = "browser-permissions";
pub const HTTP_SIGN_IN: &str = "browser-http-sign-in";
pub const SIGN_IN: &str = "browser-sign-in";
pub const SIGN_IN_STORAGE: &str = "browser-sign-in-storage-v1";
/// `BROWSER_TEACH_MAX_STEPS`.
const TEACH_MAX_STEPS: usize = 200;

/// What a live view asks for in its stream URL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewOptions {
    /// `frame`: the largest frame the peer shows.
    pub frame_box: Option<(u32, u32)>,
    /// `viewport`: the page size the peer wants (a phone-sized page).
    pub viewport: Option<(u32, u32)>,
    /// `cursor=1`.
    pub cursor: bool,
    /// `pageCopy=1`.
    pub page_copy: bool,
    /// `files=1`: the peer can send files of its computer to the page.
    pub files: bool,
}

/// What the live view of a tab gives.
pub enum ViewEvent {
    /// A JPEG frame of `width` x `height` pixels.
    Frame { width: u32, height: u32, image: Arc<dyn AsRef<[u8]> + Send + Sync> },
    /// A page dialog (`{ id, type, message }`), or `None` when it closed.
    Dialog(Option<Value>),
    /// The view ended (the tab closed, the browser stopped), with the reason.
    Ended(String),
    /// The CSS cursor under the pointer.
    Cursor(String),
    /// The person copied this text in the page.
    PageCopied(String),
    /// The person opened the file window of the page; [`TeamBrowser::view_files`] answers it with this id.
    FileChooser { id: String, multiple: bool, folder: bool },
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

/// The member and the team session that control a tab (`BrowserUserControlHolder` of kind `member`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabHolder {
    pub member_id: String,
    pub session_id: String,
}

impl TabHolder {
    /// The holder is the member, or the session, whose access or connection ended.
    pub fn is(&self, ended: &ControlHolder) -> bool {
        match ended {
            ControlHolder::Member(member_id) => self.member_id == *member_id,
            ControlHolder::Session(session_id) => self.session_id == *session_id,
        }
    }
}

/// `true` for a tab and its holder when the control ends.
pub type ControlEnded = Box<dyn Fn(&str, &TabHolder) -> bool + Send + Sync>;

/// The app's browser (`TeamApiBrowser` and the `browser` of `BrowserViewGatewayOptions`). Errors are redacted
/// texts.
pub trait TeamBrowser: Send + Sync {
    /// `listTabs()`: the `BrowserTabInfo` JSON of each tab (`id`, `ownerAgentId`, ...).
    fn list_tabs(&self) -> BoxFuture<'_, Value>;
    /// `isPrivate(tabId)` of each tab: the ids of the private tabs (sign-in pages of the host).
    fn private_tabs(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async { Vec::new() })
    }
    /// `openPrivate(url)`: a private tab (its own browser context, not saved) with a sign-in page of the host; the
    /// tab's id.
    fn open_private(&self, _url: String) -> BoxFuture<'_, Result<String, ServiceFailure>> {
        Box::pin(async { Err(ServiceFailure::Failed("The browser cannot open a private tab.".to_string())) })
    }
    /// `privateTab(tabId)`: the last open tab of the tab's private group (a sign-in page can move to a popup).
    fn private_tab(&self, _tab_id: String) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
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
    fn start_view(&self, tab_id: String, options: ViewOptions) -> BoxFuture<'_, Result<StartedView, ServiceFailure>>;
    /// The context menu (`BrowserViewContextMenu`) of a right click at `fraction` of the frame the peer saw.
    fn view_context_menu(&self, view_id: u64, fraction: (f64, f64), frame: (u32, u32)) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `takeUserControl(tabId, holder)`.
    fn take_user_control(&self, tab_id: String, holder: TabHolder) -> BoxFuture<'_, Result<(), ServiceFailure>>;
    /// `releaseUserControl(tabId)`.
    fn release_user_control(&self, tab_id: String) -> BoxFuture<'_, ()>;
    /// `releaseUserControlHeldBy` and `releaseUserControlRefused`: the agents get back the tabs that `ended` names.
    fn release_member_control(&self, ended: ControlEnded) -> BoxFuture<'_, ()>;
    /// `startTeach(tabId, holder)`.
    fn start_teach(&self, tab_id: String, holder: TabHolder) -> BoxFuture<'_, Result<(), ServiceFailure>>;
    /// `stopTeach(tabId, holder, save)`: the saved steps.
    fn stop_teach(&self, tab_id: String, holder: TabHolder, save: bool) -> BoxFuture<'_, Value>;
    /// `stop(tabId)`: the page stops loading.
    fn stop_loading(&self, tab_id: String) -> BoxFuture<'_, Result<(), ServiceFailure>>;
    /// `answerPermission(answer)` (`BrowserPermissionAnswer` JSON, checked by the browser).
    fn answer_permission(&self, answer: Value) -> BoxFuture<'_, Result<(), ServiceFailure>>;
    /// `answerHttpSignIn(answer)` (`BrowserHttpSignInAnswer` JSON).
    fn answer_http_sign_in(&self, answer: Value) -> BoxFuture<'_, Result<(), ServiceFailure>>;
    /// `importSignIn(tabId, cookies, storage)`: the cookies and the storage entries set.
    fn import_sign_in(&self, tab_id: String, cookies: Vec<Value>, storage: Option<Value>) -> BoxFuture<'_, Result<(u64, u64), ServiceFailure>>;
    /// `setVisible({ visible, bounds })`.
    fn set_visible(&self, request: Value) -> BoxFuture<'_, Result<(), ServiceFailure>>;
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
    /// Keeps a file that the peer sent for the page; the word for it.
    fn view_keep_file(&self, view_id: u64, name: String, bytes: Vec<u8>) -> BoxFuture<'_, Result<String, ServiceFailure>>;
    /// The answer of the file window `chooser_id`: the words of the sent files, none when the person chose no file.
    fn view_files(&self, view_id: u64, chooser_id: String, files: Vec<String>) -> BoxFuture<'_, Result<(), ServiceFailure>>;
    /// The person dropped sent files at `fraction` of `frame`.
    fn view_drop(&self, view_id: u64, fraction: (f64, f64), frame: (u32, u32), files: Vec<String>) -> BoxFuture<'_, Result<(), ServiceFailure>>;
}

/// `hiddenTabTest`: the tabs the member does not see (the agents hidden from the member own them).
pub fn hidden_tabs(tabs: &Value, view: &AgentView) -> Vec<String> {
    if view.admin {
        return Vec::new();
    }
    owners(tabs)
        .into_iter()
        .filter(|(_, owner)| owner.as_ref().is_none_or(|owner| view.hidden.contains(owner) || !view.made(owner)))
        .map(|(id, _)| id)
        .collect()
}

/// `mayOwnThread`: a member opens a tab for a chat that they can see. With an agent (checked before), only the chat of a
/// hidden agent is refused. Without one, the chat must be of an agent or a tab that the member sees.
fn may_own_thread(tabs: &Value, view: &AgentView, hidden: &dyn Fn(&str) -> bool, thread: &str, with_agent: bool) -> bool {
    if view.admin {
        return true;
    }
    let field = |value: &Value, name: &str, wanted: &str| value.get(name).and_then(Value::as_str) == Some(wanted);
    let owner = view.agents.iter().find(|agent| field(agent, "threadId", thread)).and_then(|agent| agent.get("id")?.as_str());
    match owner {
        Some(owner) => !view.hidden.contains(owner),
        None => {
            with_agent
                || tabs.as_array().into_iter().flatten().any(|tab| {
                    field(tab, "ownerThreadId", thread) && !tab.get("id").and_then(Value::as_str).is_some_and(hidden)
                })
        }
    }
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
    error.own_text(500)
}

fn check_owner_agent(view: &AgentView, agent: Option<&str>) -> Result<(), HttpError> {
    if agent.is_some_and(|owner| view.hidden.contains(owner)) {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    if !view.admin && !agent.is_some_and(|owner| view.made(owner)) {
        return Err(HttpError::new(403, text("error.team.browserOwnAgentOnly")));
    }
    Ok(())
}

fn check_owner_thread(tabs: &Value, view: &AgentView, hidden: &dyn Fn(&str) -> bool, thread: Option<&str>, with_agent: bool) -> Result<(), HttpError> {
    if thread.is_some_and(|thread| !may_own_thread(tabs, view, hidden, thread, with_agent)) {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    Ok(())
}

pub async fn open_page(
    browser: &Arc<dyn TeamBrowser>,
    view: &AgentView,
    url: String,
    agent: Option<String>,
    thread: Option<String>,
) -> Result<String, HttpError> {
    let tabs = browser.list_tabs().await;
    let hidden_ids = hidden_tabs(&tabs, view);
    let hidden = |id: &str| hidden_ids.iter().any(|hidden| hidden == id);
    check_owner_agent(view, agent.as_deref())?;
    check_owner_thread(&tabs, view, &hidden, thread.as_deref(), agent.is_some())?;
    let same = |tab: &&Value| {
        tab["url"] == url.as_str() && tab["ownerAgentId"].as_str() == agent.as_deref() && tab["ownerThreadId"].as_str() == thread.as_deref()
    };
    let open = tabs.as_array().and_then(|tabs| tabs.iter().find(same)).and_then(|tab| tab["id"].as_str()).map(str::to_string);
    if let Some(id) = open {
        browser.tab_action(id.clone(), TabAction::Activate).await.map_err(failure)?;
        return Ok(id);
    }
    let tab = browser.open(url, thread, agent, true).await.map_err(failure)?;
    tab["id"].as_str().map(str::to_string).ok_or_else(|| HttpError::new(500, text("error.team.requestFailed")))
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
                    | "/v1/browser/view/files"
                    | "/v1/browser/user-control"
                    | "/v1/browser/user-control/take"
                    | "/v1/browser/user-control/release"
                    | "/v1/browser/teach/start"
                    | "/v1/browser/teach/stop"
                    | "/v1/browser/page-state"
                    | "/v1/browser/stop"
                    | "/v1/browser/permissions"
                    | "/v1/browser/permissions/answer"
                    | "/v1/browser/http-sign-in"
                    | "/v1/browser/http-sign-in/answer"
                    | "/v1/browser/sign-in"
                    | "/v1/browser/sign-in/storage"
            )
    ) || (method == "DELETE" && session_path(path).is_some());
    if !known {
        return Ok(None);
    }
    let tabs = browser.list_tabs().await;
    let mut hidden_ids = hidden_tabs(&tabs, view);
    if !view.admin {
        hidden_ids.extend(browser.private_tabs().await);
    }
    let hidden = |id: &str| hidden_ids.iter().any(|hidden| hidden == id);
    let holder = || TabHolder { member_id: request.member.id.clone(), session_id: request.session_id().unwrap_or_default().to_string() };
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
            check_owner_agent(view, owner_agent_id.as_deref())?;
            let url = string_field(&body, "url", false, URL_LIMIT)?;
            let thread = nullable_string(&body, "ownerThreadId", IDENTIFIER_LIMIT)?;
            check_owner_thread(&tabs, view, &hidden, thread.as_deref(), owner_agent_id.is_some())?;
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
            let body = request.body()?;
            if !body.get("visible").is_some_and(Value::is_boolean) {
                return Err(HttpError::new(400, "visible is required."));
            }
            let mut visibility = json!({ "visible": body["visible"] });
            if let Some(bounds) = body.get("bounds") {
                visibility["bounds"] = bounds.clone();
            }
            browser.set_visible(visibility).await.map_err(failure)?;
            Ok(Some(RouteAnswer::Empty(204)))
        }
        ("POST", "/v1/browser/user-control" | "/v1/browser/user-control/take" | "/v1/browser/user-control/release") => {
            if !request.has(USER_CONTROL) {
                return Err(HttpError::new(400, text("error.backend.browserUserControlUnsupported")));
            }
            let body = request.body()?;
            match path {
                "/v1/browser/user-control/take" => browser.take_user_control(tab_id(&body)?, holder()).await.map_err(failure)?,
                "/v1/browser/user-control/release" => browser.release_user_control(tab_id(&body)?).await,
                _ => {}
            }
            let tabs = browser.list_tabs().await;
            Ok(Some(RouteAnswer::Json(200, json!({ "tabIds": user_control_ids(&tabs, &hidden) }))))
        }
        ("POST", "/v1/browser/teach/start" | "/v1/browser/teach/stop") => {
            if !request.has(TEACH) {
                return Err(HttpError::new(400, text("error.backend.browserTeachUnsupported")));
            }
            let body = request.body()?;
            if path.ends_with("start") {
                browser.start_teach(tab_id(&body)?, holder()).await.map_err(failure)?;
                return Ok(Some(RouteAnswer::Json(200, json!({}))));
            }
            let Some(save) = body.get("save").and_then(Value::as_bool) else {
                return Err(HttpError::new(400, "save is required."));
            };
            let steps = browser.stop_teach(tab_id(&body)?, holder(), save).await;
            let steps: Vec<Value> = steps.as_array().map(|steps| steps.iter().take(TEACH_MAX_STEPS).cloned().collect()).unwrap_or_default();
            Ok(Some(RouteAnswer::Json(200, json!({ "steps": steps }))))
        }
        ("POST", "/v1/browser/page-state" | "/v1/browser/stop") => {
            if !request.has(PAGE_STATE) {
                return Err(HttpError::new(400, text("error.backend.browserStopUnsupported")));
            }
            let body = request.body()?;
            if path == "/v1/browser/stop" {
                browser.stop_loading(tab_id(&body)?).await.map_err(failure)?;
            }
            let tabs = browser.list_tabs().await;
            Ok(Some(RouteAnswer::Json(200, json!({ "tabs": page_states(&tabs, &hidden) }))))
        }
        ("POST", "/v1/browser/permissions" | "/v1/browser/permissions/answer") => {
            if !request.has(PERMISSIONS) {
                return Err(HttpError::new(400, text("error.backend.browserPermissionsUnsupported")));
            }
            let body = request.body()?;
            if path.ends_with("answer") {
                let id = tab_id(&body)?;
                let mut answer = Value::Object(body.clone());
                answer["tabId"] = Value::String(id);
                if answer.get("allow") == Some(&Value::Bool(true)) && answer.get("location").is_none_or(Value::is_null) {
                    return Err(HttpError::new(400, text("error.backend.browserLocationRequired")));
                }
                browser.answer_permission(answer).await.map_err(failure)?;
            }
            let tabs = browser.list_tabs().await;
            Ok(Some(RouteAnswer::Json(200, json!({ "requests": permission_requests(&tabs, &hidden) }))))
        }
        ("POST", "/v1/browser/http-sign-in" | "/v1/browser/http-sign-in/answer") => {
            if !request.has(HTTP_SIGN_IN) {
                return Err(HttpError::new(400, text("error.backend.browserHttpSignInUnsupported")));
            }
            let body = request.body()?;
            if path.ends_with("answer") {
                let id = tab_id(&body)?;
                let answer = http_sign_in_answer(&body, id).ok_or_else(|| HttpError::new(400, "Invalid browser HTTP sign-in answer."))?;
                browser.answer_http_sign_in(answer).await.map_err(failure)?;
            }
            let tabs = browser.list_tabs().await;
            Ok(Some(RouteAnswer::Json(200, json!({ "tabs": http_sign_in_prompts(&tabs, &hidden) }))))
        }
        ("POST", "/v1/browser/sign-in" | "/v1/browser/sign-in/storage") => {
            let storage_route = path.ends_with("storage");
            if !request.has(if storage_route { SIGN_IN_STORAGE } else { SIGN_IN }) {
                return Err(HttpError::new(400, text("error.backend.browserSignInUnsupported")));
            }
            let body = request.body()?;
            let id = tab_id(&body)?;
            let cookies = sign_in_cookies(body.get("cookies")).ok_or_else(|| HttpError::new(400, "Invalid browser sign-in request."))?;
            let storage = if storage_route {
                sign_in_storage(body.get("storage").unwrap_or(&Value::Null)).ok_or_else(|| HttpError::new(400, "Invalid browser sign-in storage."))?
            } else {
                if body.keys().any(|key| key != "tabId" && key != "cookies") {
                    return Err(HttpError::new(400, "Invalid browser sign-in request."));
                }
                None
            };
            let (cookies, stored) = browser.import_sign_in(id, cookies, storage).await.map_err(failure)?;
            let answer = if storage_route { json!({ "cookies": cookies, "storage": stored }) } else { json!({ "cookies": cookies }) };
            Ok(Some(RouteAnswer::Json(200, answer)))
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
        // `?session=<id>&name=<name>`; the body is the file.
        ("POST", "/v1/browser/view/files") => {
            let query = |key: &str| request.query.iter().find(|(name, _)| name == key).map(|(_, value)| value.trim()).unwrap_or_default();
            let name = query("name");
            if name.is_empty() || name.len() > FILE_NAME_LIMIT {
                return Err(HttpError::new(400, text("error.team.attachmentNameRequired")));
            }
            let bytes = request.raw_body().ok_or_else(|| HttpError::new(413, text("error.remote.fileTooLarge")))?;
            let kept = gateway.keep_file(query("session"), &request.member.id, name, bytes).await.map_err(failure)?;
            let file = kept.ok_or_else(|| HttpError::new(404, text("error.team.browserSessionNotFound")))?;
            Ok(Some(RouteAnswer::Json(201, json!({ "id": file }))))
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

fn tab_list(tabs: &Value) -> impl Iterator<Item = &Value> {
    tabs.as_array().into_iter().flatten()
}

/// The `{ tabId, canGoBack, canGoForward }` of each visible tab.
pub fn page_states(tabs: &Value, hidden: &dyn Fn(&str) -> bool) -> Vec<Value> {
    tab_list(tabs)
        .filter_map(|tab| {
            let id = tab.get("id")?.as_str()?;
            (!hidden(id)).then(|| {
                json!({
                    "tabId": id,
                    "canGoBack": tab.get("canGoBack") == Some(&Value::Bool(true)),
                    "canGoForward": tab.get("canGoForward") == Some(&Value::Bool(true)),
                })
            })
        })
        .collect()
}

/// `browserPermissionRequests(tabs)` of the visible tabs.
pub fn permission_requests(tabs: &Value, hidden: &dyn Fn(&str) -> bool) -> Vec<Value> {
    tab_list(tabs)
        .filter_map(|tab| {
            let id = tab.get("id")?.as_str()?;
            let request = tab.get("permissionRequest")?.as_object()?;
            if hidden(id) {
                return None;
            }
            let mut state = serde_json::Map::new();
            state.insert("tabId".into(), Value::String(id.to_string()));
            state.extend(request.iter().map(|(key, value)| (key.clone(), value.clone())));
            Some(Value::Object(state))
        })
        .collect()
}

/// `browserHttpSignInPrompts(tabs)` of the visible tabs.
pub fn http_sign_in_prompts(tabs: &Value, hidden: &dyn Fn(&str) -> bool) -> Vec<Value> {
    tab_list(tabs)
        .filter_map(|tab| {
            let id = tab.get("id")?.as_str()?;
            let prompt = tab.get("httpSignIn")?;
            if hidden(id) {
                return None;
            }
            Some(json!({
                "tabId": id,
                "origin": prompt.get("origin").and_then(Value::as_str).unwrap_or_default(),
                "refused": prompt.get("refused") == Some(&Value::Bool(true)),
            }))
        })
        .collect()
}

/// The user control tab ids of the visible tabs.
pub fn user_control_ids(tabs: &Value, hidden: &dyn Fn(&str) -> bool) -> Vec<Value> {
    tab_list(tabs)
        .filter(|tab| tab.get("userControl") == Some(&Value::Bool(true)))
        .filter_map(|tab| tab.get("id").and_then(Value::as_str))
        .filter(|id| !hidden(id))
        .map(|id| Value::String(id.to_string()))
        .collect()
}

/// `decodeBrowserHttpSignInAnswer`: `{ tabId, cancel: true }` or `{ tabId, username, password }`.
fn http_sign_in_answer(body: &serde_json::Map<String, Value>, tab_id: String) -> Option<Value> {
    if body.get("cancel") == Some(&Value::Bool(true)) && body.keys().all(|key| key == "tabId" || key == "cancel") {
        return Some(json!({ "tabId": tab_id, "cancel": true }));
    }
    if body.keys().any(|key| key != "tabId" && key != "username" && key != "password") {
        return None;
    }
    let username = body.get("username")?.as_str().filter(|text| text.encode_utf16().count() <= 1024)?;
    let password = body.get("password")?.as_str().filter(|text| text.encode_utf16().count() <= 4096)?;
    Some(json!({ "tabId": tab_id, "username": username, "password": password }))
}

/// `decodeBrowserSignInImport`: at most 150 cookies of the `browser-sign-in-v1` shape.
fn sign_in_cookies(value: Option<&Value>) -> Option<Vec<Value>> {
    let cookies = value?.as_array().filter(|cookies| cookies.len() <= 150)?;
    cookies
        .iter()
        .map(|cookie| {
            let text = |name: &str, max: usize| cookie.get(name)?.as_str().filter(|text| text.encode_utf16().count() <= max).map(str::to_string);
            let flag = |name: &str| cookie.get(name)?.as_bool();
            let same_site = text("sameSite", 32).filter(|kind| matches!(kind.as_str(), "unspecified" | "no_restriction" | "lax" | "strict"))?;
            let expiration = match cookie.get("expirationDate") {
                None | Some(Value::Null) => Value::Null,
                Some(Value::Number(number)) if number.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0) => Value::Number(number.clone()),
                Some(_) => return None,
            };
            Some(json!({
                "name": text("name", 4096)?,
                "value": text("value", 4096)?,
                "domain": text("domain", 253)?,
                "path": text("path", 1024)?,
                "secure": flag("secure")?,
                "httpOnly": flag("httpOnly")?,
                "sameSite": same_site,
                "expirationDate": expiration,
            }))
        })
        .collect()
}

/// `decodeBrowserSignInStorageImport`'s storage: `null`, or `{ origin, entries }` of an http(s) origin.
fn sign_in_storage(value: &Value) -> Option<Option<Value>> {
    if value.is_null() {
        return Some(None);
    }
    let origin = value.get("origin")?.as_str().filter(|origin| origin.len() <= 300)?;
    let parsed = url::Url::parse(origin).ok().filter(|url| matches!(url.scheme(), "http" | "https"))?;
    if parsed.origin().ascii_serialization() != origin {
        return None;
    }
    let entries = value.get("entries")?.as_array().filter(|entries| entries.len() <= 1000)?;
    let mut total = 0usize;
    let mut kept = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry.get("name")?.as_str()?;
        let text = entry.get("value")?.as_str()?;
        total += name.encode_utf16().count() + text.encode_utf16().count();
        kept.push(json!({ "name": name, "value": text }));
    }
    (total <= 256 * 1024).then(|| Some(json!({ "origin": origin, "entries": kept })))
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
