//! Input checks of the island, dock and Picture in Picture channels, ported from the guards in
//! `packages/contracts/src/ipc-dynamic-island.ts`, `ipc-agent-dock.ts`, `ipc-bounded-values.ts` and the parsers in
//! `src/main/ipc/app-inputs.ts` / `browser-inputs.ts`. String lengths count UTF-16 units, as JavaScript does.
//! Presentations get the full contract checks (`checks.rs`), as in Electron; the shell then reads the fields it acts
//! on. Trimmed texts use JavaScript's `trim` (`js_trim`).
use codebot_runtime::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::geometry::{Bounds, DOCK_SIZE_MAX, DOCK_SIZE_MIN, Edge, Extent, Rect};

pub const IDENTIFIER_LIMIT: usize = 128;
pub const DIRECT_MESSAGE_TEXT_LIMIT: usize = 20_000;
pub const MESSAGE_TEXT_LIMIT: usize = 100_000;
pub const BROWSER_URL_LIMIT: usize = 8_192;
pub const AGENTS_LIMIT: usize = 100;
/// `INPUT_LIMITS.attachments`: the draft attachments of one message.
pub const DRAFT_IDS_LIMIT: usize = 10;
pub const PROMPT_QUESTIONS_LIMIT: usize = 32;
pub const PROMPT_ANSWERS_PER_QUESTION: usize = 32;
pub const PROMPT_ANSWER_TEXT_LIMIT: usize = 100_000;
pub const PROMPT_ANSWERS_TOTAL_LIMIT: usize = 100_000;
pub const SERVER_CHOICES_LIMIT: usize = 256;
pub const DOCK_DISPLAYS_LIMIT: usize = 16;
pub const DOCK_DISPLAY_LABEL_LIMIT: usize = 200;
pub const DOCK_INPUT_RECTS_LIMIT: usize = 8;
pub const DOCK_INPUT_EXTENT: i64 = 100_000;
pub const DOCK_SEATS_LIMIT: usize = 24;
pub const DOCK_CHANNELS_LIMIT: usize = 100;
pub const DOCK_RESULTS_LIMIT: usize = 24;
pub const DOCK_BACKUP_MODEL_KEY_LIMIT: usize = 400;
const SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const ISLAND_SHORT_TEXT: usize = 160;

pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn bounded(value: &Value, maximum: usize) -> Option<&str> {
    value.as_str().filter(|text| js_len(text) <= maximum)
}

fn short(value: &Value, maximum: usize) -> Option<&str> {
    bounded(value, maximum).filter(|text| !text.is_empty())
}

fn identifier(value: &Value) -> Option<&str> {
    short(value, IDENTIFIER_LIMIT)
}

fn boolean(value: &Value) -> Option<bool> {
    value.as_bool()
}

fn optional_boolean(record: &Map<String, Value>, key: &str) -> Result<Option<bool>, ()> {
    match record.get(key) {
        None => Ok(None),
        Some(value) => value.as_bool().map(Some).ok_or(()),
    }
}

fn integer_in_range(value: &Value, minimum: i64, maximum: i64) -> Option<i64> {
    let number = value.as_f64()?;
    if number.fract() != 0.0 || number < minimum as f64 || number > maximum as f64 {
        return None;
    }
    Some(number as i64)
}

fn finite(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

fn request_id(value: &Value) -> bool {
    value.is_number() || identifier(value).is_some()
}

fn island_request_id(value: &Value) -> bool {
    short(value, ISLAND_SHORT_TEXT).is_some()
        || value.as_f64().is_some_and(|number| number.fract() == 0.0 && number.abs() <= SAFE_INTEGER)
}

/// `DynamicIslandPreference`.
#[derive(Debug, Clone, PartialEq)]
pub struct IslandPreference {
    pub enabled: bool,
    pub haptics_enabled: bool,
    pub idle_visible: bool,
    pub additional_displays_enabled: bool,
    pub width_percent: i64,
    pub height_percent: i64,
    pub server_visibility: Map<String, Value>,
    pub new_servers_visible: bool,
}

pub const ISLAND_WIDTH_PERCENT: (i64, i64, i64) = (20, 130, 5);
pub const ISLAND_HEIGHT_PERCENT: (i64, i64, i64) = (75, 125, 5);

impl IslandPreference {
    /// `DEFAULT_DYNAMIC_ISLAND_PREFERENCE`; a development run starts with the island off (Electron:
    /// `ELECTRON_RENDERER_URL`), so a developer's screen stays free.
    pub fn defaults(development: bool) -> Self {
        Self {
            enabled: !development,
            haptics_enabled: true,
            idle_visible: true,
            additional_displays_enabled: true,
            width_percent: 100,
            height_percent: 100,
            server_visibility: Map::new(),
            new_servers_visible: true,
        }
    }

    /// `isDynamicIslandPreference`.
    pub fn parse(value: &Value) -> Option<Self> {
        let record = value.as_object()?;
        Some(Self {
            enabled: boolean(record.get("enabled")?)?,
            haptics_enabled: boolean(record.get("hapticsEnabled")?)?,
            idle_visible: boolean(record.get("idleVisible")?)?,
            additional_displays_enabled: boolean(record.get("additionalDisplaysEnabled")?)?,
            width_percent: size_percent(record.get("widthPercent")?, ISLAND_WIDTH_PERCENT)?,
            height_percent: size_percent(record.get("heightPercent")?, ISLAND_HEIGHT_PERCENT)?,
            server_visibility: server_visibility(record.get("serverVisibility")?)?,
            new_servers_visible: boolean(record.get("newServersVisible")?)?,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "hapticsEnabled": self.haptics_enabled,
            "idleVisible": self.idle_visible,
            "additionalDisplaysEnabled": self.additional_displays_enabled,
            "widthPercent": self.width_percent,
            "heightPercent": self.height_percent,
            "serverVisibility": Value::Object(self.server_visibility.clone()),
            "newServersVisible": self.new_servers_visible,
        })
    }

    /// The stored file: `{ version: 3, ...preference }` (`writeDynamicIslandPreference`).
    pub fn to_file_json(&self) -> Value {
        let mut file = Map::new();
        file.insert("version".into(), json!(3));
        if let Value::Object(fields) = self.to_json() {
            file.extend(fields);
        }
        Value::Object(file)
    }

    /// `readDynamicIslandPreference`: versions 1 and 2 keep what they knew, an unknown shape gives the defaults.
    pub fn from_file(parsed: &Value, defaults: &Self) -> Self {
        let Some(record) = parsed.as_object() else { return defaults.clone() };
        let Some(enabled) = record.get("enabled").and_then(Value::as_bool) else { return defaults.clone() };
        let version = record.get("version").and_then(Value::as_f64);
        if version == Some(1.0) {
            return Self { enabled, ..defaults.clone() };
        }
        let haptics = record.get("hapticsEnabled").and_then(Value::as_bool);
        if version == Some(2.0)
            && let Some(haptics_enabled) = haptics
        {
            return Self { enabled, haptics_enabled, ..defaults.clone() };
        }
        let idle = record.get("idleVisible").and_then(Value::as_bool);
        let additional = record.get("additionalDisplaysEnabled").and_then(Value::as_bool);
        let (Some(3.0), Some(haptics_enabled), Some(idle_visible), Some(additional_displays_enabled)) =
            (version, haptics, idle, additional)
        else {
            return defaults.clone();
        };
        let visibility = record.get("serverVisibility").and_then(server_visibility);
        let new_servers = record.get("newServersVisible").and_then(Value::as_bool);
        let (server_visibility, new_servers_visible) = match (visibility, new_servers) {
            (Some(visibility), Some(new_servers)) => (visibility, new_servers),
            _ => (Map::new(), defaults.new_servers_visible),
        };
        Self {
            enabled,
            haptics_enabled,
            idle_visible,
            additional_displays_enabled,
            width_percent: record
                .get("widthPercent")
                .and_then(|value| size_percent(value, ISLAND_WIDTH_PERCENT))
                .unwrap_or(defaults.width_percent),
            height_percent: record
                .get("heightPercent")
                .and_then(|value| size_percent(value, ISLAND_HEIGHT_PERCENT))
                .unwrap_or(defaults.height_percent),
            server_visibility,
            new_servers_visible,
        }
    }
}

/// `isDynamicIslandSizePercent`.
fn size_percent(value: &Value, (minimum, maximum, step): (i64, i64, i64)) -> Option<i64> {
    integer_in_range(value, minimum, maximum).filter(|percent| (percent - minimum) % step == 0)
}

/// `isDynamicIslandServerVisibility`.
fn server_visibility(value: &Value) -> Option<Map<String, Value>> {
    let record = value.as_object()?;
    let valid = record.len() <= SERVER_CHOICES_LIMIT
        && record.iter().all(|(server, visible)| {
            !server.is_empty() && js_len(server) <= IDENTIFIER_LIMIT && visible.is_boolean()
        });
    valid.then(|| record.clone())
}

/// `SetDynamicIslandInteractiveInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IslandInteractive {
    pub interactive: bool,
    pub keyboard: bool,
    pub reveal: bool,
}

pub fn island_interactive(value: &Value) -> Result<IslandInteractive, String> {
    let fail = || "Dynamic Island interaction state is required.".to_owned();
    let record = value.as_object().ok_or_else(fail)?;
    let interactive = record.get("interactive").and_then(Value::as_bool).ok_or_else(fail)?;
    let keyboard = optional_boolean(record, "keyboard").map_err(|()| fail())?;
    let reveal = optional_boolean(record, "reveal").map_err(|()| fail())?;
    Ok(IslandInteractive { interactive, keyboard: keyboard == Some(true), reveal: reveal == Some(true) })
}

/// `isDynamicIslandPresentation`, as far as the shell acts on it: the server, a known mode, a board object.
pub fn island_presentation(value: &Value) -> Result<Value, String> {
    if super::checks::island_presentation(Some(value)) {
        Ok(value.clone())
    } else {
        Err("Dynamic Island presentation is invalid.".to_owned())
    }
}

/// The kinds of `DynamicIslandAction`. The four critical ones reach the agent service; the others go to the main
/// window.
#[derive(Debug, Clone, PartialEq)]
pub struct IslandAction {
    pub kind: String,
    pub value: Value,
}

impl IslandAction {
    pub fn critical(&self) -> bool {
        matches!(self.kind.as_str(), "answer-prompt" | "respond-approval" | "send-message" | "stop-agent")
    }

    /// `criticalActionKey`: one run per action, server, agent and message, turn or request.
    pub fn critical_key(&self) -> String {
        let field = |key: &str| match self.value.get(key) {
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => String::new(),
        };
        let id = match self.kind.as_str() {
            "send-message" => field("clientMessageId"),
            "stop-agent" => field("turnId"),
            _ => field("requestId"),
        };
        [self.kind.clone(), field("serverId"), field("agentId"), id].join("\u{0}")
    }
}

/// `isDynamicIslandAction`.
pub fn island_action(value: &Value) -> Result<IslandAction, String> {
    if island_action_valid(value) {
        let kind = value["type"].as_str().unwrap_or_default().to_owned();
        Ok(IslandAction { kind, value: value.clone() })
    } else {
        Err("Dynamic Island action is invalid.".into())
    }
}

fn island_action_valid(value: &Value) -> bool {
    let Some(record) = value.as_object() else { return false };
    let Some(kind) = record.get("type").and_then(Value::as_str) else { return false };
    if kind == "open-app" {
        return true;
    }
    let field = |key: &str| record.get(key).unwrap_or(&Value::Null);
    if short(field("serverId"), ISLAND_SHORT_TEXT).is_none() || short(field("agentId"), ISLAND_SHORT_TEXT).is_none() {
        return false;
    }
    match kind {
        "open-agent" => true,
        "open-message" => short(field("messageId"), ISLAND_SHORT_TEXT).is_some(),
        "send-message" => {
            short(field("text"), DIRECT_MESSAGE_TEXT_LIMIT).is_some_and(|text| !js_trim(text).is_empty())
                && short(field("clientMessageId"), IDENTIFIER_LIMIT).is_some()
        }
        "stop-agent" | "open-failure" | "dismiss-failure" => short(field("turnId"), ISLAND_SHORT_TEXT).is_some(),
        "review-attention" => island_request_id(field("requestId")),
        "open-browser-takeover" => short(field("tabId"), ISLAND_SHORT_TEXT).is_some(),
        "respond-approval" => {
            island_request_id(field("requestId"))
                && matches!(field("decision").as_str(), Some("accept") | Some("decline"))
        }
        "answer-prompt" => island_request_id(field("requestId")) && island_answers(field("answers")),
        _ => false,
    }
}

/// `isDynamicIslandAnswers`: one answer per question.
fn island_answers(value: &Value) -> bool {
    let Some(record) = value.as_object() else { return false };
    if record.is_empty() || record.len() > PROMPT_QUESTIONS_LIMIT {
        return false;
    }
    let mut total = 0;
    for (question, answers) in record {
        if question.is_empty() || js_len(question) > IDENTIFIER_LIMIT {
            return false;
        }
        let Some(answers) = answers.as_array().filter(|answers| !answers.is_empty() && answers.len() <= PROMPT_ANSWERS_PER_QUESTION) else {
            return false;
        };
        for answer in answers {
            let Some(text) = short(answer, DIRECT_MESSAGE_TEXT_LIMIT) else { return false };
            total += js_len(text);
        }
    }
    total <= PROMPT_ANSWERS_TOTAL_LIMIT
}

/// `isBrowserTakeoverPage`.
pub fn browser_takeover_page(value: &Value) -> Result<Value, String> {
    let valid = value.as_object().is_some_and(|record| {
        ["serverId", "agentId", "tabId"]
            .iter()
            .all(|key| short(record.get(*key).unwrap_or(&Value::Null), ISLAND_SHORT_TEXT).is_some())
    });
    if !valid {
        return Err("Browser takeover page is invalid.".into());
    }
    Ok(json!({ "serverId": value["serverId"], "agentId": value["agentId"], "tabId": value["tabId"] }))
}

/// `isAgentDockInputRegion` (also the island's input region).
pub fn input_region(value: &Value, name: &str) -> Result<Vec<Rect>, String> {
    let fail = || format!("{name} input region is invalid.");
    let items = value.as_array().filter(|items| items.len() <= DOCK_INPUT_RECTS_LIMIT).ok_or_else(fail)?;
    items
        .iter()
        .map(|item| {
            let x = integer_in_range(&item["x"], 0, DOCK_INPUT_EXTENT);
            let y = integer_in_range(&item["y"], 0, DOCK_INPUT_EXTENT);
            let width = integer_in_range(&item["width"], 1, DOCK_INPUT_EXTENT);
            let height = integer_in_range(&item["height"], 1, DOCK_INPUT_EXTENT);
            match (item.is_object(), x, y, width, height) {
                (true, Some(x), Some(y), Some(width), Some(height)) => {
                    Ok(Rect::new(x as i32, y as i32, width as i32, height as i32))
                }
                _ => Err(fail()),
            }
        })
        .collect()
}

/// `isAgentDockExtent`.
pub fn dock_extent(value: &Value) -> Result<Option<Extent>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let part = |key: &str| integer_in_range(&value[key], 0, DOCK_INPUT_EXTENT);
    match (value.is_object(), part("inward"), part("above"), part("below")) {
        (true, Some(inward), Some(above), Some(below)) => {
            Ok(Some(Extent { inward: inward as i32, above: above as i32, below: below as i32 }))
        }
        _ => Err("Agent dock extent is invalid.".into()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragPhase {
    Start,
    Move,
    End,
}

/// `isAgentDockDragPhase`.
pub fn drag_phase(value: &Value) -> Result<DragPhase, String> {
    match value.as_str() {
        Some("start") => Ok(DragPhase::Start),
        Some("move") => Ok(DragPhase::Move),
        Some("end") => Ok(DragPhase::End),
        _ => Err("Agent dock drag phase is invalid.".into()),
    }
}

/// `isAgentDockXWayland` (also the island's).
pub fn xwayland(value: &Value, name: &str) -> Result<bool, String> {
    value
        .as_object()
        .and_then(|record| record.get("enabled"))
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{name} XWayland state is required."))
}

/// `SetAgentDockInteractiveInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DockInteractive {
    pub interactive: bool,
    pub keyboard: bool,
}

pub fn dock_interactive(value: &Value) -> Result<DockInteractive, String> {
    let fail = || "Agent dock interaction state is required.".to_owned();
    let record = value.as_object().ok_or_else(fail)?;
    let interactive = record.get("interactive").and_then(Value::as_bool).ok_or_else(fail)?;
    let keyboard = optional_boolean(record, "keyboard").map_err(|()| fail())?;
    Ok(DockInteractive { interactive, keyboard: keyboard == Some(true) })
}

/// `AgentDockDisplay`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockDisplayChoice {
    Window,
    Primary,
    All,
    Display(u64),
}

/// `AgentDockOffset`.
#[derive(Debug, Clone, PartialEq)]
pub struct DockOffset {
    pub display_id: u64,
    pub offset: f64,
    pub bounds: Option<Rect>,
}

/// The fields of `AgentDockPresentation` that place the dock windows.
#[derive(Debug, Clone, PartialEq)]
pub struct DockPlacement {
    pub server_id: String,
    pub display: DockDisplayChoice,
    pub edge: Edge,
    pub size_percent: i64,
    pub offsets: Vec<DockOffset>,
}

fn display_id(value: &Value) -> Option<u64> {
    integer_in_range(value, 0, SAFE_INTEGER as i64).map(|id| id as u64)
}

fn dock_display_choice(value: &Value) -> Option<DockDisplayChoice> {
    match value.get("kind")?.as_str()? {
        "window" => Some(DockDisplayChoice::Window),
        "primary" => Some(DockDisplayChoice::Primary),
        "all" => Some(DockDisplayChoice::All),
        "display" => display_id(value.get("id")?).map(DockDisplayChoice::Display),
        _ => None,
    }
}

/// `isAgentDockOffset`.
pub fn dock_offset(value: &Value) -> Option<DockOffset> {
    let record = value.as_object()?;
    let display_id = display_id(record.get("displayId")?)?;
    let offset = finite(record.get("offset")?).filter(|offset| (0.0..=1.0).contains(offset))?;
    let bounds = match record.get("bounds") {
        None => None,
        Some(bounds) => {
            let extent = DOCK_INPUT_EXTENT;
            let x = integer_in_range(&bounds["x"], -extent, extent)?;
            let y = integer_in_range(&bounds["y"], -extent, extent)?;
            let width = integer_in_range(&bounds["width"], 1, extent)?;
            let height = integer_in_range(&bounds["height"], 1, extent)?;
            Some(Rect::new(x as i32, y as i32, width as i32, height as i32))
        }
    };
    Some(DockOffset { display_id, offset, bounds })
}

/// `isAgentDockPresentation`, as far as the shell acts on it.
pub fn dock_presentation(value: &Value) -> Result<Option<DockPlacement>, String> {
    if value.is_null() {
        return Ok(None);
    }
    parse_dock_presentation(value).map(Some).ok_or_else(|| "Agent dock presentation is invalid.".to_owned())
}

fn parse_dock_presentation(value: &Value) -> Option<DockPlacement> {
    if !super::checks::dock_presentation(Some(value)) {
        return None;
    }
    let record = value.as_object()?;
    let server_id = identifier(record.get("serverId")?)?.to_owned();
    let display = dock_display_choice(record.get("display")?)?;
    let edge = match record.get("edge")?.as_str()? {
        "left" => Edge::Left,
        "right" => Edge::Right,
        _ => return None,
    };
    record.get("autoHide")?.as_bool()?;
    record.get("edgeStrip")?.as_bool()?;
    let size_percent = integer_in_range(record.get("sizePercent")?, i64::from(DOCK_SIZE_MIN), i64::from(DOCK_SIZE_MAX))?;
    let offsets = record.get("offsets")?.as_array().filter(|items| items.len() <= DOCK_DISPLAYS_LIMIT)?;
    let offsets = offsets.iter().map(dock_offset).collect::<Option<Vec<_>>>()?;
    let lists = [
        ("seats", DOCK_SEATS_LIMIT),
        ("available", AGENTS_LIMIT),
        ("availableChannels", DOCK_CHANNELS_LIMIT),
        ("agents", AGENTS_LIMIT),
        ("chats", DOCK_SEATS_LIMIT),
        ("results", DOCK_RESULTS_LIMIT),
    ];
    for (key, limit) in lists {
        let items = record.get(key)?.as_array()?;
        if items.len() > limit || !items.iter().all(Value::is_object) {
            return None;
        }
    }
    Some(DockPlacement { server_id, display, edge, size_percent, offsets })
}

fn seat_ref(value: &Value) -> bool {
    value.as_object().is_some_and(|record| {
        matches!(record.get("kind").and_then(Value::as_str), Some("agent") | Some("channel"))
            && identifier(record.get("id").unwrap_or(&Value::Null)).is_some()
    })
}

/// `isPromptAnswers` (ipc-browser-dock.ts).
pub(super) fn prompt_answers(value: &Value) -> bool {
    let Some(record) = value.as_object() else { return false };
    if record.len() > PROMPT_QUESTIONS_LIMIT {
        return false;
    }
    let mut total = 0;
    for (question, answers) in record {
        let Some(answers) = answers.as_array() else { return false };
        if js_len(question) > IDENTIFIER_LIMIT || answers.len() > PROMPT_ANSWERS_PER_QUESTION {
            return false;
        }
        for answer in answers {
            let Some(text) = bounded(answer, PROMPT_ANSWER_TEXT_LIMIT) else { return false };
            total += js_len(text);
        }
    }
    total <= PROMPT_ANSWERS_TOTAL_LIMIT
}

/// `AgentDockAction` after `isAgentDockAction`.
#[derive(Debug, Clone, PartialEq)]
pub struct DockAction {
    pub kind: String,
    pub value: Value,
}

impl DockAction {
    /// `open-chat` with `seat: null` closes the chat.
    pub fn closes_chat(&self) -> bool {
        self.kind == "open-chat" && self.value.get("seat").is_some_and(Value::is_null)
    }

    /// The key of one send (`#send`): server, seat (or agent for a new thread) and the client message id.
    pub fn send_key(&self) -> String {
        let text = |value: &Value| value.as_str().map(str::to_owned).unwrap_or_default();
        let target = if self.kind == "send" {
            [text(&self.value["seat"]["kind"]), text(&self.value["seat"]["id"])]
        } else {
            ["agent".to_owned(), text(&self.value["agentId"])]
        };
        [text(&self.value["serverId"]), target[0].clone(), target[1].clone(), text(&self.value["clientMessageId"])]
            .join("\u{0}")
    }
}

pub fn dock_action(value: &Value) -> Result<DockAction, String> {
    if dock_action_valid(value) {
        Ok(DockAction { kind: value["type"].as_str().unwrap_or_default().to_owned(), value: value.clone() })
    } else {
        Err("Agent dock action is invalid.".into())
    }
}

fn dock_action_valid(value: &Value) -> bool {
    let Some(record) = value.as_object() else { return false };
    let Some(kind) = record.get("type").and_then(Value::as_str) else { return false };
    let field = |key: &str| record.get(key).unwrap_or(&Value::Null);
    let id = |key: &str| identifier(field(key)).is_some();
    let flag = |key: &str| record.get(key).is_none_or(Value::is_boolean);
    let text = |key: &str| bounded(field(key), MESSAGE_TEXT_LIMIT).is_some_and(|text| !js_trim(text).is_empty());
    // `x === null`: a missing field is `undefined`, not null.
    let present_null = |key: &str| record.get(key).is_some_and(Value::is_null);
    let nullable_id = |key: &str| present_null(key) || id(key);
    // `attachmentDraftIds` of a message: missing, or a list of identifiers (at most `INPUT_LIMITS.attachments`).
    let draft_ids = || {
        record.get("attachmentDraftIds").is_none_or(|ids| {
            ids.as_array().is_some_and(|ids| ids.len() <= DRAFT_IDS_LIMIT && ids.iter().all(|id| identifier(id).is_some()))
        })
    };
    match kind {
        "open-link" => bounded(field("url"), BROWSER_URL_LIMIT).is_some_and(|url| !url.is_empty()),
        "open-settings" | "hide" => true,
        _ if !id("serverId") => false,
        "open-chat" => present_null("seat") || seat_ref(field("seat")),
        "add" | "remove" => seat_ref(field("seat")),
        "set-seats" => field("seats")
            .as_array()
            .is_some_and(|seats| seats.len() <= super::checks::DOCK_SAVED_SEATS && seats.iter().all(seat_ref)),
        "move" => seat_ref(field("seat")) && (present_null("before") || seat_ref(field("before"))),
        "open-agent" => id("agentId") && flag("confirmModel"),
        "open-window" | "new-thread" | "usage-limit-wait" => id("agentId"),
        "open-thread" => id("agentId") && id("threadId") && flag("started"),
        "start-thread" => id("agentId") && text("text") && draft_ids() && id("clientMessageId"),
        "open-browser-takeover" => id("agentId") && id("tabId"),
        "open-channel" => {
            id("channelId")
                && record.get("confirmAgentIds").is_none_or(|ids| {
                    ids.as_array().is_some_and(|ids| ids.len() <= AGENTS_LIMIT && ids.iter().all(|id| identifier(id).is_some()))
                })
        }
        "respond-approval" => {
            id("agentId") && request_id(field("requestId")) && matches!(field("decision").as_str(), Some("accept" | "decline"))
        }
        "answer-prompt" => {
            id("agentId") && nullable_id("threadId") && request_id(field("requestId")) && prompt_answers(field("answers"))
        }
        "respond-takeover" => {
            id("agentId")
                && nullable_id("threadId")
                && request_id(field("requestId"))
                && matches!(field("decision").as_str(), Some("complete" | "cancel"))
        }
        "usage-limit-send" => {
            id("agentId")
                && bounded(field("optionKey"), DOCK_BACKUP_MODEL_KEY_LIMIT).is_some_and(|key| !key.is_empty())
                && field("remember").is_boolean()
        }
        "send" => {
            let seat = field("seat");
            seat_ref(seat)
                && record.get("taskId").is_none_or(|task| seat["kind"] == "agent" && identifier(task).is_some())
                && text("text")
                && draft_ids()
                && id("clientMessageId")
        }
        _ => false,
    }
}

/// `parseBrowserBounds` (optional: no payload, `undefined` or `null` means none).
pub fn browser_bounds(value: &Value) -> Result<Option<Bounds>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let record = value.as_object().ok_or("Invalid browser bounds.")?;
    let part = |key: &str| finite(record.get(key).unwrap_or(&Value::Null)).ok_or(format!("Invalid browser bound: {key}."));
    Ok(Some(Bounds { x: part("x")?, y: part("y")?, width: part("width")?, height: part("height")? }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preference() -> Value {
        json!({
            "enabled": true,
            "hapticsEnabled": false,
            "idleVisible": true,
            "additionalDisplaysEnabled": false,
            "widthPercent": 85,
            "heightPercent": 110,
            "serverVisibility": { "local": true, "team-a": false },
            "newServersVisible": false
        })
    }

    #[test]
    fn a_preference_round_trips_and_bad_ones_are_refused() {
        let parsed = IslandPreference::parse(&preference()).unwrap();
        assert_eq!(parsed.width_percent, 85);
        assert_eq!(parsed.to_json(), preference());
        for (key, bad) in [
            ("widthPercent", json!(87)),
            ("widthPercent", json!(135)),
            ("widthPercent", json!(85.5)),
            ("heightPercent", json!(70)),
            ("enabled", json!("yes")),
            ("serverVisibility", json!({ "": true })),
            ("serverVisibility", json!({ "a": 1 })),
            ("newServersVisible", Value::Null),
        ] {
            let mut value = preference();
            value[key] = bad.clone();
            assert!(IslandPreference::parse(&value).is_none(), "{key} = {bad}");
        }
        let many: Map<String, Value> = (0..257).map(|n| (format!("s{n}"), json!(true))).collect();
        let mut value = preference();
        value["serverVisibility"] = Value::Object(many);
        assert!(IslandPreference::parse(&value).is_none(), "at most 256 servers");
        let long = "x".repeat(129);
        value["serverVisibility"] = json!({ long: true });
        assert!(IslandPreference::parse(&value).is_none());
        value["serverVisibility"] = json!({ "é".repeat(128): true });
        assert!(IslandPreference::parse(&value).is_some(), "lengths count UTF-16 units");
    }

    #[test]
    fn stored_preferences_of_every_version_are_read() {
        let defaults = IslandPreference::defaults(false);
        let v1 = json!({ "version": 1, "enabled": false });
        assert_eq!(IslandPreference::from_file(&v1, &defaults), IslandPreference { enabled: false, ..defaults.clone() });
        let v2 = json!({ "version": 2, "enabled": true, "hapticsEnabled": false });
        assert!(!IslandPreference::from_file(&v2, &defaults).haptics_enabled);
        let mut v3 = preference();
        v3["version"] = json!(3);
        assert_eq!(IslandPreference::from_file(&v3, &defaults), IslandPreference::parse(&preference()).unwrap());
        v3["widthPercent"] = json!(999);
        v3["serverVisibility"] = json!("bad");
        let read = IslandPreference::from_file(&v3, &defaults);
        assert_eq!(read.width_percent, 100, "a bad size falls back to the default");
        assert_eq!(read.server_visibility, Map::new());
        assert!(read.new_servers_visible, "the visibility pair falls back together");
        assert_eq!(IslandPreference::from_file(&json!({ "version": 3, "enabled": true }), &defaults), defaults);
        assert_eq!(IslandPreference::from_file(&json!([1]), &defaults), defaults);
        assert_eq!(IslandPreference::from_file(&json!({ "version": 2, "enabled": true }), &defaults), defaults);
        assert!(!IslandPreference::defaults(true).enabled, "development runs start with the island off");
    }

    #[test]
    fn the_stored_file_starts_with_the_version() {
        let text = serde_json::to_string(&IslandPreference::defaults(false).to_file_json()).unwrap();
        assert!(text.starts_with("{\"version\":3,"), "{text}");
    }

    #[test]
    fn interaction_states_are_checked() {
        assert_eq!(
            island_interactive(&json!({ "interactive": true, "keyboard": true })).unwrap(),
            IslandInteractive { interactive: true, keyboard: true, reveal: false }
        );
        assert!(island_interactive(&json!({ "interactive": true, "reveal": null })).is_err());
        assert!(island_interactive(&json!({})).is_err());
        assert_eq!(dock_interactive(&json!({ "interactive": false })).unwrap(), DockInteractive::default());
        assert!(dock_interactive(&json!({ "interactive": 1 })).is_err());
    }

    #[test]
    fn island_actions_follow_the_contract() {
        let base = json!({ "serverId": "local", "agentId": "a1" });
        let with = |extra: Value| {
            let mut value = base.clone();
            value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            value
        };
        assert!(island_action(&json!({ "type": "open-app" })).is_ok());
        assert!(island_action(&with(json!({ "type": "open-agent" }))).is_ok());
        assert!(island_action(&with(json!({ "type": "send-message", "text": "  ", "clientMessageId": "c" }))).is_err());
        let send = island_action(&with(json!({ "type": "send-message", "text": "hi", "clientMessageId": "c1" }))).unwrap();
        assert!(send.critical());
        assert_eq!(send.critical_key(), "send-message\u{0}local\u{0}a1\u{0}c1");
        let approval = island_action(&with(json!({ "type": "respond-approval", "requestId": 7, "decision": "accept" })));
        assert_eq!(approval.unwrap().critical_key(), "respond-approval\u{0}local\u{0}a1\u{0}7");
        assert!(island_action(&with(json!({ "type": "respond-approval", "requestId": 7.5, "decision": "accept" }))).is_err());
        assert!(island_action(&with(json!({ "type": "answer-prompt", "requestId": "r", "answers": { "q": ["a"] } }))).is_ok());
        assert!(island_action(&with(json!({ "type": "answer-prompt", "requestId": "r", "answers": { "q": ["a", "b"] } }))).is_ok());
        assert!(island_action(&with(json!({ "type": "answer-prompt", "requestId": "r", "answers": { "q": [] } }))).is_err());
        assert!(island_action(&with(json!({ "type": "answer-prompt", "requestId": "r", "answers": {} }))).is_err());
        assert!(!island_action(&with(json!({ "type": "open-agent" }))).unwrap().critical());
        assert!(island_action(&with(json!({ "type": "dance" }))).is_err());
        assert!(island_action(&json!({ "type": "open-agent", "serverId": "local" })).is_err());
        assert!(island_action(&with(json!({ "type": "open-message", "messageId": "x".repeat(161) }))).is_err());
    }

    #[test]
    fn island_presentations_need_a_server_and_a_known_mode() {
        assert!(island_presentation(&json!({ "serverId": "local", "mode": "idle" })).is_ok());
        assert!(island_presentation(&json!({ "serverId": "local", "mode": "nap" })).is_err());
        assert!(island_presentation(&json!({ "serverId": "", "mode": "idle" })).is_err());
        assert!(island_presentation(&json!({ "serverId": "local", "mode": "idle", "board": 3 })).is_err());
    }

    #[test]
    fn regions_extents_and_drags_are_checked() {
        let rects = input_region(&json!([{ "x": 0, "y": 2, "width": 10, "height": 4 }]), "Agent dock").unwrap();
        assert_eq!(rects, vec![Rect::new(0, 2, 10, 4)]);
        assert!(input_region(&json!([{ "x": 0, "y": 0, "width": 0, "height": 4 }]), "Agent dock").is_err());
        assert!(input_region(&json!([{ "x": -1, "y": 0, "width": 1, "height": 4 }]), "Agent dock").is_err());
        let nine: Vec<Value> = (0..9).map(|_| json!({ "x": 0, "y": 0, "width": 1, "height": 1 })).collect();
        assert!(input_region(&Value::Array(nine), "Agent dock").is_err());
        assert_eq!(dock_extent(&Value::Null).unwrap(), None);
        assert_eq!(
            dock_extent(&json!({ "inward": 4, "above": 5, "below": 6 })).unwrap(),
            Some(Extent { inward: 4, above: 5, below: 6 })
        );
        assert!(dock_extent(&json!({ "inward": 4, "above": 5 })).is_err());
        assert_eq!(drag_phase(&json!("move")).unwrap(), DragPhase::Move);
        assert!(drag_phase(&json!("jump")).is_err());
        assert!(xwayland(&json!({ "enabled": true }), "Agent dock").unwrap());
        assert!(xwayland(&json!({}), "Agent dock").is_err());
    }

    fn dock(extra: Value) -> Value {
        let mut value = json!({
            "serverId": "local",
            "display": { "kind": "display", "id": 69733248 },
            "edge": "left",
            "autoHide": false,
            "edgeStrip": true,
            "sizePercent": 120,
            "offsets": [{ "displayId": 1, "offset": 0.25, "bounds": { "x": -1920, "y": 0, "width": 1920, "height": 1080 } }],
            "seats": [], "available": [], "availableChannels": [], "agents": [], "chats": [], "results": []
        });
        value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        value
    }

    #[test]
    fn dock_presentations_give_the_placement() {
        let placement = dock_presentation(&dock(json!({}))).unwrap().unwrap();
        assert_eq!(placement.display, DockDisplayChoice::Display(69733248));
        assert_eq!(placement.edge, Edge::Left);
        assert_eq!(placement.size_percent, 120);
        assert_eq!(placement.offsets[0].bounds, Some(Rect::new(-1920, 0, 1920, 1080)));
        assert_eq!(dock_presentation(&Value::Null).unwrap(), None);
        for bad in [
            json!({ "sizePercent": 141 }),
            json!({ "edge": "top" }),
            json!({ "display": { "kind": "display", "id": -1 } }),
            json!({ "offsets": [{ "displayId": 1, "offset": 1.5 }] }),
            json!({ "seats": [1] }),
            json!({ "autoHide": "no" }),
        ] {
            assert!(dock_presentation(&dock(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn dock_actions_follow_the_contract() {
        let ok = |value: Value| dock_action(&value).is_ok();
        assert!(ok(json!({ "type": "hide" })));
        assert!(ok(json!({ "type": "open-link", "url": "https://example.com" })));
        assert!(!ok(json!({ "type": "open-link", "url": "" })));
        assert!(ok(json!({ "type": "open-chat", "serverId": "local", "seat": null })));
        assert!(ok(json!({ "type": "move", "serverId": "local", "seat": { "kind": "agent", "id": "a" }, "before": null })));
        assert!(!ok(json!({ "type": "add", "serverId": "local", "seat": { "kind": "robot", "id": "a" } })));
        assert!(ok(json!({ "type": "send", "serverId": "local", "seat": { "kind": "agent", "id": "a" }, "taskId": "t", "text": "go", "clientMessageId": "c" })));
        assert!(!ok(json!({ "type": "send", "serverId": "local", "seat": { "kind": "channel", "id": "a" }, "taskId": "t", "text": "go", "clientMessageId": "c" })));
        assert!(ok(json!({ "type": "answer-prompt", "serverId": "local", "agentId": "a", "threadId": null, "requestId": 3, "answers": { "q": ["x", "y"] } })));
        assert!(!ok(json!({ "type": "respond-takeover", "serverId": "local", "agentId": "a", "threadId": null, "requestId": 3, "decision": "accept" })));
        assert!(ok(json!({ "type": "usage-limit-send", "serverId": "local", "agentId": "a", "optionKey": "k", "remember": true })));
        assert!(!ok(json!({ "type": "open-thread", "serverId": "local", "agentId": "a", "threadId": "t", "started": "yes" })));
        let send = dock_action(&json!({ "type": "start-thread", "serverId": "s", "agentId": "a", "text": "go", "clientMessageId": "c" })).unwrap();
        assert_eq!(send.send_key(), "s\u{0}agent\u{0}a\u{0}c");
        assert!(dock_action(&json!({ "type": "open-chat", "serverId": "s", "seat": null })).unwrap().closes_chat());
    }

    #[test]
    fn browser_bounds_are_finite_numbers() {
        assert_eq!(browser_bounds(&Value::Null).unwrap(), None);
        assert_eq!(
            browser_bounds(&json!({ "x": 1.5, "y": 2, "width": 300, "height": 200 })).unwrap(),
            Some(Bounds { x: 1.5, y: 2.0, width: 300.0, height: 200.0 })
        );
        assert_eq!(browser_bounds(&json!({ "x": 1, "y": 2, "width": "3", "height": 4 })).unwrap_err(), "Invalid browser bound: width.");
        assert!(browser_takeover_page(&json!({ "serverId": "s", "agentId": "a", "tabId": "t", "extra": 1 })).unwrap().get("extra").is_none());
    }
}
