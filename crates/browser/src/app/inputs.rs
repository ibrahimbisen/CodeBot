//! The payload decoders of the `browser` and `browserInput` channels, with Electron's texts:
//! `src/main/ipc/browser-inputs.ts`, `src/main/ipc/validation.ts`, `decodeBrowserViewInputValue`
//! (`packages/contracts/src/team-protocol/browser-view-v1.ts`), `decodeLiveViewDrop` (`src/main/rust-bridge/browser-drop.ts`)
//! and `decodeBrowserPermissionAnswer` (`browser-permissions-v1.ts`).
use super::text::{AppError, AppResult, BROWSER_COORDINATE_LIMIT, BROWSER_URL_LIMIT, IDENTIFIER_LIMIT, js_len, js_trim, source_text};
use serde_json::{Map, Value, json};

type Record = Map<String, Value>;

fn fail<T>(message: &str) -> AppResult<T> {
    Err(AppError::new(message))
}

/// `isDynamicRecord`.
fn record(value: &Value) -> Option<&Record> {
    value.as_object()
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64()
}

fn is_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0
}

/// `requireString(value, field, maxLength)`.
pub fn require_string(value: &Value, field: &str, max: usize) -> AppResult<String> {
    match value.as_str() {
        Some(text) if !js_trim(text).is_empty() => {
            if js_len(text) > max {
                return Err(AppError::new(format!("{field} is too long.")));
            }
            Ok(text.to_string())
        }
        _ => Err(AppError::new(format!("{field} is required."))),
    }
}

/// `stringPayload("tabId")`.
pub fn tab_id(value: &Value) -> AppResult<String> {
    require_string(value, "tabId", IDENTIFIER_LIMIT)
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenInput {
    pub url: String,
    pub owner_thread_id: Option<String>,
    pub owner_agent_id: Option<String>,
    pub focus: bool,
}

pub fn parse_open(value: &Value) -> AppResult<OpenInput> {
    let Some(r) = record(value) else { return fail("Invalid browser open request.") };
    let focus = r.get("focus");
    if focus.is_some_and(|f| !f.is_boolean()) {
        return fail("Invalid browser focus request.");
    }
    let owner = |name: &str| -> AppResult<Option<String>> {
        match r.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => require_string(v, name, IDENTIFIER_LIMIT).map(Some),
        }
    };
    Ok(OpenInput {
        url: require_string(r.get("url").unwrap_or(&Value::Null), "url", BROWSER_URL_LIMIT)?,
        owner_thread_id: owner("ownerThreadId")?,
        owner_agent_id: owner("ownerAgentId")?,
        focus: focus.and_then(Value::as_bool).unwrap_or(false),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum NavigateInput {
    Url { tab_id: String, url: String },
    Direction { tab_id: String, back: bool },
}

fn starts_with_http(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub fn parse_navigate(value: &Value) -> AppResult<NavigateInput> {
    let r = record(value);
    let field = |name: &str| r.and_then(|r| r.get(name));
    if r.is_some() && field("direction").is_some() && field("url").is_some() {
        return fail("Invalid browser navigation request.");
    }
    if r.is_some() && field("direction").is_none() && field("url").is_some() {
        let url = require_string(field("url").unwrap_or(&Value::Null), "url", BROWSER_URL_LIMIT)?;
        if !starts_with_http(&url) {
            return Err(AppError::new(source_text("error.backend.browserUrlProtocol", &[])));
        }
        return Ok(NavigateInput::Url { tab_id: tab_id(field("tabId").unwrap_or(&Value::Null))?, url });
    }
    let direction = field("direction").and_then(Value::as_str);
    if r.is_none() || !matches!(direction, Some("back" | "forward")) {
        return fail("Invalid browser navigation request.");
    }
    Ok(NavigateInput::Direction { tab_id: tab_id(field("tabId").unwrap_or(&Value::Null))?, back: direction == Some("back") })
}

pub fn parse_teach_stop(value: &Value) -> AppResult<(String, bool)> {
    let Some(save) = record(value).and_then(|r| r.get("save")).and_then(Value::as_bool) else {
        return fail("Invalid browser teach request.");
    };
    Ok((tab_id(&value["tabId"])?, save))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewTarget {
    Main,
    PictureInPicture,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VisibilityInput {
    pub visible: bool,
    pub bounds: Option<Bounds>,
    pub target: Option<ViewTarget>,
}

pub fn parse_visibility(value: &Value) -> AppResult<VisibilityInput> {
    let Some(r) = record(value) else { return fail("Invalid browser visibility request.") };
    let Some(visible) = r.get("visible").and_then(Value::as_bool) else { return fail("Invalid browser visibility request.") };
    let bounds = match r.get("bounds") {
        None => None,
        Some(b) => Some(parse_bounds(b)?),
    };
    let target = match r.get("target") {
        None => None,
        Some(t) => Some(match t.as_str() {
            Some("main") => ViewTarget::Main,
            Some("picture-in-picture") => ViewTarget::PictureInPicture,
            _ => return fail("Invalid browser view target."),
        }),
    };
    Ok(VisibilityInput { visible, bounds, target })
}

/// `parseBrowserBounds`.
pub fn parse_bounds(value: &Value) -> AppResult<Bounds> {
    let Some(r) = record(value) else { return fail("Invalid browser bounds.") };
    let bound = |field: &str| -> AppResult<f64> {
        match r.get(field).and_then(number) {
            Some(v) if v.is_finite() => Ok(v),
            _ => Err(AppError::new(format!("Invalid browser bound: {field}."))),
        }
    };
    Ok(Bounds { x: bound("x")?, y: bound("y")?, width: bound("width")?, height: bound("height")? })
}

/// `validateBounds` of BrowserHost: whole pixels inside `INPUT_LIMITS`.
pub fn validate_bounds(b: Bounds) -> Bounds {
    Bounds {
        x: b.x.floor().clamp(0.0, BROWSER_COORDINATE_LIMIT),
        y: b.y.floor().clamp(0.0, BROWSER_COORDINATE_LIMIT),
        width: b.width.ceil().clamp(1.0, super::text::BROWSER_DIMENSION_LIMIT),
        height: b.height.ceil().clamp(1.0, super::text::BROWSER_DIMENSION_LIMIT),
    }
}

/// `parseLocalSignIn`: `{tabId, url}`.
pub fn parse_local_sign_in(value: &Value) -> AppResult<(String, String)> {
    let Some(r) = record(value) else { return fail("Invalid browser sign-in request.") };
    let url = require_string(r.get("url").unwrap_or(&Value::Null), "url", BROWSER_URL_LIMIT)?;
    if !starts_with_http(&url) {
        return Err(AppError::new(source_text("error.backend.browserUrlProtocol", &[])));
    }
    Ok((tab_id(r.get("tabId").unwrap_or(&Value::Null))?, url))
}

/// `parseLocalSignInFinish`: `{send, check}`.
pub fn parse_local_sign_in_finish(value: &Value) -> AppResult<(bool, bool)> {
    let Some(send) = record(value).and_then(|r| r.get("send")).and_then(Value::as_bool) else {
        return fail("Invalid browser sign-in request.");
    };
    let check = &value["check"];
    if record(value).is_some_and(|r| r.contains_key("check")) && !check.is_boolean() {
        return fail("Invalid browser sign-in request.");
    }
    Ok((send, check == &json!(true)))
}

pub const HTTP_SIGN_IN_USERNAME_LIMIT: usize = 1024;
pub const HTTP_SIGN_IN_PASSWORD_LIMIT: usize = 4096;

#[derive(Debug, Clone, PartialEq)]
pub enum HttpSignInInput {
    Cancel { tab_id: String },
    Answer { tab_id: String, username: String, password: String },
}

pub fn parse_http_sign_in_answer(value: &Value) -> AppResult<HttpSignInInput> {
    let Some(r) = record(value) else { return fail("Invalid browser sign-in answer.") };
    let tab_id = tab_id(r.get("tabId").unwrap_or(&Value::Null))?;
    if r.get("cancel") == Some(&json!(true)) {
        return Ok(HttpSignInInput::Cancel { tab_id });
    }
    match (r.get("username").and_then(Value::as_str), r.get("password").and_then(Value::as_str)) {
        (Some(u), Some(p)) if js_len(u) <= HTTP_SIGN_IN_USERNAME_LIMIT && js_len(p) <= HTTP_SIGN_IN_PASSWORD_LIMIT => {
            Ok(HttpSignInInput::Answer { tab_id, username: u.to_string(), password: p.to_string() })
        }
        _ => fail("Invalid browser sign-in answer."),
    }
}

/// A location the person shares with a page (`BrowserLocation`).
#[derive(Debug, Clone, PartialEq)]
pub struct PermissionAnswer {
    pub tab_id: String,
    pub request_id: String,
    pub allow: bool,
    pub always: bool,
    pub location: Option<Value>,
}

fn admin_identifier(value: Option<&Value>) -> AppResult<String> {
    match value.and_then(Value::as_str) {
        Some(v) if !v.is_empty() && js_len(v) <= 128 => Ok(v.to_string()),
        _ => fail("Invalid admin identifier."),
    }
}

const BROWSER_LOCATION_ACCURACY_LIMIT: f64 = 100_000.0;

/// `decodeBrowserLocation`.
fn decode_location(value: &Value) -> AppResult<Value> {
    let bounded = |v: Option<&Value>, min: f64, max: f64| v.and_then(number).is_some_and(|n| n.is_finite() && n >= min && n <= max);
    let ok = record(value).is_some_and(|r| {
        r.keys().all(|k| matches!(k.as_str(), "latitude" | "longitude" | "accuracyMeters"))
            && bounded(r.get("latitude"), -90.0, 90.0)
            && bounded(r.get("longitude"), -180.0, 180.0)
            && (r.get("accuracyMeters") == Some(&Value::Null) || bounded(r.get("accuracyMeters"), 0.0, BROWSER_LOCATION_ACCURACY_LIMIT))
    });
    if !ok {
        return fail("Invalid browser location.");
    }
    Ok(json!({"latitude": value["latitude"], "longitude": value["longitude"], "accuracyMeters": value["accuracyMeters"]}))
}

/// `decodeBrowserPermissionAnswer`.
pub fn decode_permission_answer(value: &Value) -> AppResult<PermissionAnswer> {
    const KEYS: [&str; 5] = ["tabId", "requestId", "allow", "always", "location"];
    let Some(r) = record(value) else { return fail("Invalid browser permission answer.") };
    let Some(allow) = r.get("allow").and_then(Value::as_bool).filter(|_| r.keys().all(|k| KEYS.contains(&k.as_str()))) else {
        return fail("Invalid browser permission answer.");
    };
    let tab_id = admin_identifier(r.get("tabId"))?;
    let request_id = admin_identifier(r.get("requestId"))?;
    if r.contains_key("location") && !allow {
        return fail("Invalid browser permission answer.");
    }
    if let Some(always) = r.get("always")
        && (!always.is_boolean() || (always == &json!(true) && !allow))
    {
        return fail("Invalid browser permission answer.");
    }
    let location = match r.get("location") {
        None => None,
        Some(l) => Some(decode_location(l)?),
    };
    Ok(PermissionAnswer { tab_id, request_id, allow, always: r.get("always") == Some(&json!(true)), location })
}

/// `BROWSER_VIEW_MAX_CLIPBOARD_TEXT` and `BROWSER_VIEW_MAX_COMPOSITION_TEXT`.
pub const VIEW_MAX_CLIPBOARD_TEXT: usize = 100_000;
pub const VIEW_MAX_COMPOSITION_TEXT: usize = 1_000;

/// `BrowserViewInput`.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewInput {
    Ack { sequence: u64 },
    Paste { text: String },
    Cut { text: String },
    Copy,
    Ime { text: String, selection_start: Option<u64>, selection_end: Option<u64>, commit: Option<bool> },
    Dialog { id: String, accept: bool },
    Pointer { action: String, x: f64, y: f64, sequence: Option<u64>, button: String, click_count: u64, delta_x: f64, delta_y: f64, modifiers: u64 },
    Key { action: String, key: String, code: String, text: String, modifiers: u64 },
}

const INVALID_VIEW_INPUT: &str = "Invalid browser view input.";

fn view_sequence(value: Option<&Value>) -> AppResult<u64> {
    match value.and_then(number) {
        Some(n) if is_integer(n) && (1.0..=4_294_967_295.0).contains(&n) => Ok(n as u64),
        _ => fail(INVALID_VIEW_INPUT),
    }
}

fn fraction(value: Option<&Value>, message: &str) -> AppResult<f64> {
    match value.and_then(number) {
        Some(n) if n.is_finite() && (0.0..=1.0).contains(&n) => Ok(n),
        _ => fail(message),
    }
}

fn scroll_delta(value: Option<&Value>) -> AppResult<f64> {
    match value {
        None => Ok(0.0),
        Some(v) => match number(v) {
            Some(n) if n.is_finite() && n.abs() <= BROWSER_COORDINATE_LIMIT => Ok(n),
            _ => fail(INVALID_VIEW_INPUT),
        },
    }
}

/// `decodeBrowserViewInputValue`.
pub fn decode_view_input(value: &Value) -> AppResult<ViewInput> {
    let Some(r) = record(value) else { return fail(INVALID_VIEW_INPUT) };
    let kind = r.get("type").and_then(Value::as_str);
    let bounded = |v: Option<&Value>, max: usize| v.and_then(Value::as_str).filter(|t| js_len(t) <= max).map(String::from);
    match kind {
        Some("ack") => return Ok(ViewInput::Ack { sequence: view_sequence(r.get("sequence"))? }),
        Some(k @ ("paste" | "cut")) => {
            let Some(text) = bounded(r.get("text"), VIEW_MAX_CLIPBOARD_TEXT).filter(|t| !t.is_empty()) else { return fail(INVALID_VIEW_INPUT) };
            return Ok(if k == "paste" { ViewInput::Paste { text } } else { ViewInput::Cut { text } });
        }
        Some("copy") => return Ok(ViewInput::Copy),
        Some("ime") => {
            let Some(text) = bounded(r.get("text"), VIEW_MAX_COMPOSITION_TEXT) else { return fail(INVALID_VIEW_INPUT) };
            let length = js_len(&text) as f64;
            let position = |v: Option<&Value>| -> AppResult<Option<u64>> {
                match v {
                    None => Ok(None),
                    Some(v) => match number(v) {
                        Some(n) if is_integer(n) && n >= 0.0 && n <= length => Ok(Some(n as u64)),
                        _ => fail(INVALID_VIEW_INPUT),
                    },
                }
            };
            let selection_start = position(r.get("selectionStart"))?;
            let selection_end = position(r.get("selectionEnd"))?;
            if r.get("commit").is_some_and(|c| !c.is_boolean()) {
                return fail(INVALID_VIEW_INPUT);
            }
            return Ok(ViewInput::Ime { text, selection_start, selection_end, commit: r.get("commit").and_then(Value::as_bool) });
        }
        Some("dialog") => {
            let id = r.get("id").and_then(Value::as_str).filter(|i| !i.is_empty() && js_len(i) <= IDENTIFIER_LIMIT);
            return match (id, r.get("accept").and_then(Value::as_bool)) {
                (Some(id), Some(accept)) => Ok(ViewInput::Dialog { id: id.to_string(), accept }),
                _ => fail(INVALID_VIEW_INPUT),
            };
        }
        _ => {}
    }
    let modifiers = r.get("modifiers").and_then(number).unwrap_or(0.0);
    if !is_integer(modifiers) || !(0.0..=15.0).contains(&modifiers) {
        return fail(INVALID_VIEW_INPUT);
    }
    let modifiers = modifiers as u64;
    match kind {
        Some("pointer") => {
            let action = r.get("action").and_then(Value::as_str).filter(|a| matches!(*a, "move" | "down" | "up" | "wheel"));
            let Some(action) = action else { return fail(INVALID_VIEW_INPUT) };
            let button = r.get("button").and_then(Value::as_str).filter(|b| matches!(*b, "left" | "middle" | "right"));
            let Some(button) = button else { return fail(INVALID_VIEW_INPUT) };
            let click_count = r.get("clickCount").and_then(number).unwrap_or(1.0);
            if !is_integer(click_count) || !(1.0..=3.0).contains(&click_count) {
                return fail(INVALID_VIEW_INPUT);
            }
            let x = fraction(r.get("x"), INVALID_VIEW_INPUT)?;
            let y = fraction(r.get("y"), INVALID_VIEW_INPUT)?;
            let sequence = match r.get("sequence") {
                None => None,
                Some(s) => Some(view_sequence(Some(s))?),
            };
            Ok(ViewInput::Pointer {
                action: action.to_string(),
                x,
                y,
                sequence,
                button: button.to_string(),
                click_count: click_count as u64,
                delta_x: scroll_delta(r.get("deltaX"))?,
                delta_y: scroll_delta(r.get("deltaY"))?,
                modifiers,
            })
        }
        Some("key") => {
            let action = r.get("action").and_then(Value::as_str).filter(|a| matches!(*a, "down" | "up" | "char"));
            let Some(action) = action else { return fail(INVALID_VIEW_INPUT) };
            let text = r.get("text").and_then(Value::as_str).unwrap_or("").to_string();
            let key = r.get("key").and_then(Value::as_str).filter(|k| js_len(k) <= 32);
            let code = r.get("code").and_then(Value::as_str).filter(|c| js_len(c) <= 32);
            let (Some(key), Some(code)) = (key, code) else { return fail(INVALID_VIEW_INPUT) };
            if js_len(&text) > 8 {
                return fail(INVALID_VIEW_INPUT);
            }
            Ok(ViewInput::Key { action: action.to_string(), key: key.to_string(), code: code.to_string(), text, modifiers })
        }
        _ => fail(INVALID_VIEW_INPUT),
    }
}

const MAX_DROPPED_FILES: usize = 1_000;
const MAX_PATH_LENGTH: usize = 4_096;

#[derive(Debug, Clone, PartialEq)]
pub struct LiveViewDrop {
    pub paths: Vec<String>,
    pub x: f64,
    pub y: f64,
    pub sequence: Option<u64>,
}

/// `decodeLiveViewDrop`.
pub fn decode_live_view_drop(value: &Value) -> AppResult<LiveViewDrop> {
    const INVALID: &str = "Invalid dropped files.";
    let Some(r) = record(value) else { return fail(INVALID) };
    let (Some(paths), true, true) = (r.get("paths").and_then(Value::as_array), r.get("x").is_some_and(Value::is_number), r.get("y").is_some_and(Value::is_number)) else {
        return fail(INVALID);
    };
    if paths.is_empty() || paths.len() > MAX_DROPPED_FILES {
        return fail(INVALID);
    }
    let paths = paths
        .iter()
        .map(|p| p.as_str().filter(|p| !p.is_empty() && js_len(p) <= MAX_PATH_LENGTH).map(String::from).ok_or_else(|| AppError::new(INVALID)))
        .collect::<AppResult<Vec<_>>>()?;
    let sequence = match r.get("sequence") {
        None => None,
        Some(s) => match number(s) {
            Some(n) if is_integer(n) && n >= 0.0 => Some(n as u64),
            _ => return fail(INVALID),
        },
    };
    Ok(LiveViewDrop { paths, x: fraction(r.get("x"), INVALID)?, y: fraction(r.get("y"), INVALID)?, sequence })
}

const WINDOW_LIST_LIMIT: usize = 1_000;
/// `Math.ceil((AVATAR_IMAGE_LIMITS.storedBytes * 4) / 3) + INPUT_LIMITS.avatarUrl`.
const WINDOW_AVATAR_URL_LIMIT: usize = (512_usize * 1024 * 4).div_ceil(3) + 2_048;
const CONTROL_ACTIONS: [&str; 12] = ["open", "list-tabs", "snapshot", "click", "type", "key", "scroll", "back", "forward", "reload", "screenshot", "close-tab"];
const CONTROL_DETAIL_ACTIONS: [&str; 13] = [
    "status", "navigate", "press", "hover", "select-option", "set-checked", "drag", "upload-files", "wait-for", "evaluate", "set-environment", "recording-start", "recording-stop",
];
const AVATAR_HUES: [f64; 10] = [0.0, 30.0, 55.0, 100.0, 150.0, 185.0, 215.0, 245.0, 280.0, 320.0];

fn bounded_list<'a>(value: Option<&'a Value>, field: &str) -> AppResult<&'a Vec<Value>> {
    match value.and_then(Value::as_array) {
        Some(list) if list.len() <= WINDOW_LIST_LIMIT => Ok(list),
        _ => Err(AppError::new(format!("Invalid browser window {field}."))),
    }
}

fn nullable_identifier(value: Option<&Value>, field: &str) -> AppResult<Value> {
    match value {
        Some(Value::Null) => Ok(Value::Null),
        v => require_string(v.unwrap_or(&Value::Null), field, IDENTIFIER_LIMIT).map(Value::from),
    }
}

/// `decodeBrowserTabs` of remote-device-decoding.ts: the tabs as they are, when each has the base fields.
pub fn decode_browser_tabs(value: Option<&Value>) -> AppResult<Value> {
    let ok = value.and_then(Value::as_array).is_some_and(|tabs| {
        tabs.iter().all(|t| {
            record(t).is_some_and(|r| {
                r.get("id").is_some_and(Value::is_string)
                    && r.get("title").is_some_and(Value::is_string)
                    && r.get("url").is_some_and(Value::is_string)
                    && r.get("loading").is_some_and(Value::is_boolean)
                    && r.get("ownerThreadId").is_some_and(|v| v.is_null() || v.is_string())
                    && r.get("ownerAgentId").is_some_and(|v| v.is_null() || v.is_string())
            })
        })
    });
    if !ok {
        return fail("Invalid remote browser tabs.");
    }
    Ok(value.cloned().unwrap_or(Value::Null))
}

fn avatar_hue(value: Option<&Value>) -> AppResult<Value> {
    match value {
        Some(Value::Null) => Ok(Value::Null),
        Some(v) if v.as_f64().is_some_and(|h| AVATAR_HUES.contains(&h)) => Ok(v.clone()),
        _ => fail("Invalid avatar hue."),
    }
}

fn is_avatar_color(value: &Value) -> bool {
    value.as_str().is_some_and(|c| c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch)))
}

fn parse_tab_agent(value: &Value) -> AppResult<Value> {
    let Some(r) = record(value) else { return fail("Invalid browser tab agent.") };
    if let Some(color) = r.get("avatarColor")
        && !color.is_null()
        && !is_avatar_color(color)
    {
        return fail("Invalid browser tab agent color.");
    }
    let mut out = Record::new();
    out.insert("id".into(), require_string(r.get("id").unwrap_or(&Value::Null), "id", IDENTIFIER_LIMIT)?.into());
    out.insert("name".into(), require_string(r.get("name").unwrap_or(&Value::Null), "name", BROWSER_URL_LIMIT)?.into());
    out.insert("avatarSeed".into(), require_string(r.get("avatarSeed").unwrap_or(&Value::Null), "avatarSeed", IDENTIFIER_LIMIT)?.into());
    out.insert("avatarHue".into(), avatar_hue(r.get("avatarHue"))?);
    if let Some(color) = r.get("avatarColor") {
        out.insert("avatarColor".into(), color.clone());
    }
    let avatar_url = match r.get("avatarUrl") {
        Some(Value::Null) => Value::Null,
        v => require_string(v.unwrap_or(&Value::Null), "avatarUrl", WINDOW_AVATAR_URL_LIMIT)?.into(),
    };
    out.insert("avatarUrl".into(), avatar_url);
    Ok(Value::Object(out))
}

fn parse_control_session(value: &Value) -> AppResult<Value> {
    let r = record(value).filter(|r| matches!(r.get("phase").and_then(Value::as_str), Some("acting" | "waiting")));
    let Some(r) = r else { return fail("Invalid browser control session.") };
    let action = r.get("action").and_then(Value::as_str).filter(|a| CONTROL_ACTIONS.contains(a));
    let Some(action) = action else { return fail("Invalid browser control action.") };
    let detail = r.get("detailAction");
    if detail.is_some_and(|d| !d.as_str().is_some_and(|d| CONTROL_DETAIL_ACTIONS.contains(&d))) {
        return fail("Invalid browser control action.");
    }
    let field = |name: &str| require_string(r.get(name).unwrap_or(&Value::Null), name, IDENTIFIER_LIMIT);
    let mut out = Record::new();
    out.insert("id".into(), field("id")?.into());
    out.insert("threadId".into(), field("threadId")?.into());
    out.insert("turnId".into(), field("turnId")?.into());
    out.insert("callId".into(), field("callId")?.into());
    out.insert("tabId".into(), nullable_identifier(r.get("tabId"), "tabId")?);
    out.insert("action".into(), action.into());
    if let Some(d) = detail {
        out.insert("detailAction".into(), d.clone());
    }
    out.insert("phase".into(), r["phase"].clone());
    out.insert("startedAt".into(), field("startedAt")?.into());
    Ok(Value::Object(out))
}

fn parse_tab_label(value: &Value) -> AppResult<Value> {
    let Some(r) = record(value) else { return fail("Invalid browser tab profile.") };
    let mut out = Record::new();
    out.insert("tabId".into(), tab_id(r.get("tabId").unwrap_or(&Value::Null))?.into());
    let name = match r.get("name") {
        Some(Value::Null) => Value::Null,
        v => require_string(v.unwrap_or(&Value::Null), "name", BROWSER_URL_LIMIT)?.into(),
    };
    out.insert("name".into(), name);
    out.insert("hue".into(), avatar_hue(r.get("hue"))?);
    if let Some(proxy) = r.get("proxy") {
        out.insert("proxy".into(), require_string(proxy, "proxy", BROWSER_URL_LIMIT)?.into());
    }
    Ok(Value::Object(out))
}

fn parse_tab_details(value: &Value) -> AppResult<Value> {
    let Some(r) = record(value) else { return fail("Invalid browser tab details.") };
    let mut out = Record::new();
    out.insert("tabId".into(), tab_id(r.get("tabId").unwrap_or(&Value::Null))?.into());
    if let Some(c) = r.get("control") {
        out.insert("control".into(), parse_control_session(c)?);
    }
    if let Some(c) = r.get("controller") {
        out.insert("controller".into(), parse_tab_agent(c)?);
    }
    if let Some(o) = r.get("owner") {
        out.insert("owner".into(), parse_tab_agent(o)?);
    }
    if let Some(p) = r.get("profile") {
        out.insert("profile".into(), parse_tab_label(p)?);
    }
    Ok(Value::Object(out))
}

fn parse_history_entry(value: &Value) -> AppResult<Value> {
    let Some(r) = record(value).filter(|r| r.get("visits").is_some_and(Value::is_number)) else {
        return fail("Invalid browser history entry.");
    };
    let url = require_string(r.get("url").unwrap_or(&Value::Null), "url", BROWSER_URL_LIMIT)?;
    let title = match r.get("title").and_then(Value::as_str) {
        Some(t) if js_len(t) <= BROWSER_URL_LIMIT => t.to_string(),
        _ => return fail("Invalid title."),
    };
    Ok(json!({"url": url, "title": title, "visits": r["visits"]}))
}

/// `parseBrowserWindowModel`: the decoded model (fields in Electron's order, unknown fields dropped).
pub fn parse_window_model(value: &Value) -> AppResult<Value> {
    let Some(r) = record(value) else { return fail("Invalid browser window model.") };
    let flag = |name: &str| r.get(name).and_then(Value::as_bool);
    let (Some(can_reopen), Some(can_close_tabs), Some(clipboard)) = (flag("canReopen"), flag("canCloseTabs"), flag("liveViewClipboard")) else {
        return fail("Invalid browser window model.");
    };
    let shortcuts = r.get("shortcuts").cloned().unwrap_or(Value::Null);
    let shortcuts_ok = r.contains_key("shortcuts") && (shortcuts.is_null() || shortcuts == json!("mac") || shortcuts == json!("pc"));
    if !shortcuts_ok {
        return fail("Invalid browser window shortcuts.");
    }
    let tabs = decode_browser_tabs(r.get("tabs"))?;
    let active = nullable_identifier(r.get("activeTabId"), "activeTabId")?;
    let details = bounded_list(r.get("details"), "details")?.iter().map(parse_tab_details).collect::<AppResult<Vec<_>>>()?;
    let history = bounded_list(r.get("history"), "history")?.iter().map(parse_history_entry).collect::<AppResult<Vec<_>>>()?;
    let live = nullable_identifier(r.get("liveViewTabId"), "liveViewTabId")?;
    Ok(json!({
        "tabs": tabs,
        "activeTabId": active,
        "details": details,
        "history": history,
        "canReopen": can_reopen,
        "canCloseTabs": can_close_tabs,
        "liveViewTabId": live,
        "liveViewClipboard": clipboard,
        "shortcuts": shortcuts,
    }))
}

/// `parseBrowserWindowAction`.
pub fn parse_window_action(value: &Value) -> AppResult<Value> {
    let Some(r) = record(value) else { return fail("Invalid browser window action.") };
    let id = |name: &str| require_string(r.get(name).unwrap_or(&Value::Null), name, IDENTIFIER_LIMIT);
    match r.get("type").and_then(Value::as_str) {
        Some(t @ ("activate" | "duplicate" | "reload" | "stop")) => Ok(json!({"type": t, "tabId": id("tabId")?})),
        Some("close") => {
            let ids = bounded_list(r.get("tabIds"), "tabIds")?.iter().map(tab_id).collect::<AppResult<Vec<_>>>()?;
            Ok(json!({"type": "close", "tabIds": ids}))
        }
        Some("new-tab") => match r.get("afterId") {
            None => Ok(json!({"type": "new-tab"})),
            Some(a) => Ok(json!({"type": "new-tab", "afterId": require_string(a, "afterId", IDENTIFIER_LIMIT)?})),
        },
        Some("move") => {
            let index_ok = r.get("index").and_then(number).is_some_and(|i| is_integer(i) && (0.0..=9_007_199_254_740_991.0).contains(&i));
            if !index_ok {
                return fail("Invalid browser tab index.");
            }
            Ok(json!({"type": "move", "tabId": id("tabId")?, "index": r["index"].clone()}))
        }
        Some("reopen") => Ok(json!({"type": "reopen"})),
        Some("navigate") => {
            let direction = r.get("direction").and_then(Value::as_str).filter(|d| matches!(*d, "back" | "forward"));
            let Some(direction) = direction else { return fail("Invalid browser navigation request.") };
            Ok(json!({"type": "navigate", "tabId": id("tabId")?, "direction": direction}))
        }
        Some("open-address") => {
            let url = require_string(r.get("url").unwrap_or(&Value::Null), "url", BROWSER_URL_LIMIT)?;
            match r.get("tabId") {
                None => Ok(json!({"type": "open-address", "url": url})),
                Some(t) => Ok(json!({"type": "open-address", "url": url, "tabId": tab_id(t)?})),
            }
        }
        _ => fail("Invalid browser window action."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message<T: std::fmt::Debug>(r: AppResult<T>) -> String {
        r.unwrap_err().message
    }

    #[test]
    fn open_requests() {
        assert_eq!(message(parse_open(&json!(null))), "Invalid browser open request.");
        assert_eq!(message(parse_open(&json!({"url": "a", "focus": 1}))), "Invalid browser focus request.");
        assert_eq!(message(parse_open(&json!({"url": "  "}))), "url is required.");
        assert_eq!(message(parse_open(&json!({"url": "a", "ownerThreadId": 3}))), "ownerThreadId is required.");
        assert_eq!(
            parse_open(&json!({"url": "a.com", "ownerAgentId": "b"})).unwrap(),
            OpenInput { url: "a.com".into(), owner_thread_id: None, owner_agent_id: Some("b".into()), focus: false }
        );
    }

    #[test]
    fn navigation_requests() {
        assert_eq!(message(parse_navigate(&json!({"tabId": "t", "url": "x", "direction": "back"}))), "Invalid browser navigation request.");
        assert_eq!(message(parse_navigate(&json!({"tabId": "t", "url": "ftp://x"}))), "Only HTTP(S) browser URLs are allowed.");
        assert_eq!(message(parse_navigate(&json!({"tabId": "t", "direction": "up"}))), "Invalid browser navigation request.");
        assert_eq!(parse_navigate(&json!({"tabId": "t", "url": "HTTPS://a"})).unwrap(), NavigateInput::Url { tab_id: "t".into(), url: "HTTPS://a".into() });
        assert_eq!(parse_navigate(&json!({"tabId": "t", "direction": "forward"})).unwrap(), NavigateInput::Direction { tab_id: "t".into(), back: false });
    }

    #[test]
    fn visibility_requests() {
        assert_eq!(message(parse_visibility(&json!({"visible": "yes"}))), "Invalid browser visibility request.");
        assert_eq!(message(parse_visibility(&json!({"visible": true, "bounds": {"x": 1, "y": 2, "width": "w", "height": 1}}))), "Invalid browser bound: width.");
        assert_eq!(message(parse_visibility(&json!({"visible": true, "target": "side"}))), "Invalid browser view target.");
        let v = parse_visibility(&json!({"visible": true, "target": "main", "bounds": {"x": 1.5, "y": -2, "width": 10.2, "height": 0}})).unwrap();
        assert_eq!(validate_bounds(v.bounds.unwrap()), Bounds { x: 1.0, y: 0.0, width: 11.0, height: 1.0 });
    }

    #[test]
    fn view_inputs() {
        assert_eq!(decode_view_input(&json!({"type": "ack", "sequence": 4})).unwrap(), ViewInput::Ack { sequence: 4 });
        assert_eq!(message(decode_view_input(&json!({"type": "ack", "sequence": 0}))), INVALID_VIEW_INPUT);
        assert_eq!(message(decode_view_input(&json!({"type": "paste", "text": ""}))), INVALID_VIEW_INPUT);
        assert_eq!(
            decode_view_input(&json!({"type": "pointer", "action": "down", "button": "left", "x": 0.5, "y": 1})).unwrap(),
            ViewInput::Pointer { action: "down".into(), x: 0.5, y: 1.0, sequence: None, button: "left".into(), click_count: 1, delta_x: 0.0, delta_y: 0.0, modifiers: 0 }
        );
        assert_eq!(message(decode_view_input(&json!({"type": "pointer", "action": "down", "button": "left", "x": 2, "y": 1}))), INVALID_VIEW_INPUT);
        assert_eq!(message(decode_view_input(&json!({"type": "key", "action": "down", "key": "a", "code": "KeyA", "modifiers": 16}))), INVALID_VIEW_INPUT);
        assert_eq!(
            decode_view_input(&json!({"type": "ime", "text": "ab", "selectionStart": 2, "commit": true})).unwrap(),
            ViewInput::Ime { text: "ab".into(), selection_start: Some(2), selection_end: None, commit: Some(true) }
        );
    }

    #[test]
    fn drops_and_permissions() {
        assert_eq!(message(decode_live_view_drop(&json!({"paths": [], "x": 0, "y": 0}))), "Invalid dropped files.");
        assert_eq!(decode_live_view_drop(&json!({"paths": ["/a"], "x": 0.5, "y": 0, "sequence": 0})).unwrap().sequence, Some(0));
        assert_eq!(message(decode_permission_answer(&json!({"tabId": "t", "requestId": "r", "allow": true, "extra": 1}))), "Invalid browser permission answer.");
        assert_eq!(message(decode_permission_answer(&json!({"tabId": "", "requestId": "r", "allow": true}))), "Invalid admin identifier.");
        assert_eq!(message(decode_permission_answer(&json!({"tabId": "t", "requestId": "r", "allow": false, "always": true}))), "Invalid browser permission answer.");
        assert_eq!(message(decode_permission_answer(&json!({"tabId": "t", "requestId": "r", "allow": true, "location": {"latitude": 99, "longitude": 0, "accuracyMeters": null}}))), "Invalid browser location.");
    }

    #[test]
    fn window_models_and_actions() {
        let model = json!({"tabs": [], "activeTabId": null, "details": [], "history": [{"url": "https://a", "title": "A", "visits": 2, "x": 1}], "canReopen": true, "canCloseTabs": false, "liveViewTabId": null, "liveViewClipboard": true, "shortcuts": "mac", "extra": 1});
        let decoded = parse_window_model(&model).unwrap();
        assert!(decoded.get("extra").is_none());
        assert_eq!(decoded["history"][0], json!({"url": "https://a", "title": "A", "visits": 2}));
        assert_eq!(message(parse_window_model(&json!({"canReopen": true, "canCloseTabs": true, "liveViewClipboard": true}))), "Invalid browser window shortcuts.");
        assert_eq!(parse_window_action(&json!({"type": "move", "tabId": "t", "index": 2})).unwrap(), json!({"type": "move", "tabId": "t", "index": 2}));
        assert_eq!(message(parse_window_action(&json!({"type": "move", "tabId": "t", "index": -1}))), "Invalid browser tab index.");
        assert_eq!(message(parse_window_action(&json!({"type": "zoom"}))), "Invalid browser window action.");
    }
}
