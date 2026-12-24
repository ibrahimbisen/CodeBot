//! The agents' browser tools (`BrowserHost.handleDynamicTool` and its `#toolHandlers` of src/backend/browser-host.ts)
//! on the tabs of this app. The agent runtime checks the arguments with the tool schemas first; each tool here runs in
//! the tab's queue, on the host tab, and answers a `DynamicToolResult` (`{ success, contentItems }`).
//!
//! Ported: `open`, `list_tabs`, `status`, `snapshot`, `navigate`, `click`, `type`, `press`, `hover`, `scroll`,
//! `select_option`, `set_checked`, `drag`, `wait_for`, `evaluate`, `screenshot`, `handle_dialog`, `close_tab` and
//! `run_script` (the QuickJS sandbox of [`super::script`]). The other tools (`fill_fields`, `fill_card`, `act`,
//! `set_environment`, `recording_*`) answer that this app does not have them yet.
use super::dialogs::Acted;
use super::script::{self, ScriptOptions, StepOutcome, StepParse, StepRequest};
use super::{AppTab, BrowserApp, lock};
use crate::app::inputs::{NavigateInput, OpenInput};
use crate::app::text::{AppError, AppResult};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// `BROWSER_SCRIPT_DEFAULT_TIMEOUT_MS`, `BROWSER_SCRIPT_MAX_STEPS`, `BROWSER_SCRIPT_EVALUATE_MAX_BYTES`.
const SCRIPT_DEFAULT_TIMEOUT_MS: u64 = 60_000;
const SCRIPT_MAX_STEPS: usize = 200;
const SCRIPT_EVALUATE_MAX_BYTES: u64 = 1024 * 1024;
/// `BROWSER_VALUE_TEXT_LIMIT`.
const VALUE_TEXT_LIMIT: usize = 16_000;
/// `THIS_CHAT`, `NO_CHAT`.
const THIS_CHAT: &str = "this chat";
const OTHER_CHAT: &str = "another chat of this agent";

/// One tool call of an agent.
pub struct AgentToolCall {
    pub tool: String,
    /// The arguments, checked with the tool schema.
    pub args: Value,
    pub thread_id: String,
    pub turn_id: String,
    pub owner_agent_id: Option<String>,
    /// `parseBrowserStep` for `run_script`.
    pub parse_step: StepParse,
}

/// `textResult(value)`.
pub(super) fn text_result(value: &Value) -> Value {
    json!({ "success": true, "contentItems": [{ "type": "inputText", "text": value.to_string() }] })
}

fn failed_result(text: &str) -> Value {
    json!({ "success": false, "contentItems": [{ "type": "inputText", "text": text }] })
}

/// `cutModelText(text, limit, more)` on characters.
fn cut_text(text: &str, limit: usize, more: impl Fn(usize) -> String) -> Option<(String, String)> {
    let length = text.chars().count();
    if length <= limit {
        return None;
    }
    let kept: String = text.chars().take(limit).collect();
    Some((kept, format!("[CodeBot cut this result: you got the first {limit} of {length} characters. {}]", more(limit))))
}

fn value_more(end: usize) -> String {
    format!(
        "To read more, return less: select only the fields that you need, filter, or return a slice, such as JSON.stringify(value).slice({end}, {}). In run_script, work on the data in the script and return only the answer.",
        end + 12_000
    )
}

fn string_more(end: usize) -> String {
    format!(
        "To read more, return the same string from its character {end}. When the string was a slice from offset N, the next slice starts at N + {end}."
    )
}

/// `valueTextResult(value)`.
fn value_text_result(value: &Value) -> Value {
    let text = value.to_string();
    let shown = match value {
        Value::String(string) => match cut_text(string, VALUE_TEXT_LIMIT, string_more) {
            Some((kept, note)) => format!("{}\n{note}", Value::String(kept)),
            None => text,
        },
        _ => match cut_text(&text, VALUE_TEXT_LIMIT, value_more) {
            Some((kept, note)) => format!("{kept}\n{note}"),
            None => text,
        },
    };
    json!({ "success": true, "contentItems": [{ "type": "inputText", "text": shown }] })
}

/// `boundedScriptValue(value)`: the cut value and its note, when the value is too long.
fn bounded_script_value(value: &Value) -> Option<(String, String)> {
    match value {
        Value::String(string) => cut_text(string, VALUE_TEXT_LIMIT, string_more),
        other => cut_text(&other.to_string(), VALUE_TEXT_LIMIT, value_more),
    }
}

/// `ROLE_TAGS` of `elementLine`.
fn role_has_tag(role: &str, tag: &str) -> bool {
    let tags: &[&str] = match role {
        "button" => &["button"],
        "link" => &["a"],
        "textbox" => &["input", "textarea"],
        "searchbox" | "combobox" | "checkbox" | "radio" | "slider" | "spinbutton" => &["input"],
        "option" => &["option"],
        "img" => &["img"],
        _ => &[],
    };
    tags.contains(&tag)
}

/// `elementLine(element)`: one line per element of a snapshot.
fn element_line(element: &Value) -> String {
    let text = |key: &str| element.get(key).and_then(Value::as_str).unwrap_or_default();
    let mut tokens = vec![text("ref").to_string()];
    let (role, tag) = (text("role"), text("tag"));
    if !role.is_empty() {
        tokens.push(role.to_string());
    }
    tokens.push(Value::String(text("name").to_string()).to_string());
    if role.is_empty() || !role_has_tag(role, tag) {
        tokens.push(format!("<{tag}>"));
    }
    if let Some(value) = element.get("value").filter(|value| !value.is_null()) {
        tokens.push(format!("value={value}"));
    }
    if let Some(description) = element.get("description").and_then(Value::as_str).filter(|d| !d.is_empty()) {
        tokens.push(format!("description={}", Value::String(description.to_string())));
    }
    if let Some(states) = element.get("states").and_then(Value::as_array) {
        tokens.extend(states.iter().filter_map(Value::as_str).map(str::to_string));
    }
    if let Some(bounds) = element.get("bounds").filter(|bounds| bounds.is_object()) {
        tokens.push(format!("bounds={},{},{},{}", bounds["x"], bounds["y"], bounds["width"], bounds["height"]));
    }
    if let Some(frame) = element.get("frame").filter(|frame| frame.is_object()) {
        tokens.push(format!("frame={}", frame["id"].as_str().unwrap_or_default()));
        tokens.push(format!("frameUrl={}", frame["url"]));
    }
    tokens.join(" ")
}

/// `withElementLines(snapshot)`.
fn with_element_lines(snapshot: &Value) -> Value {
    let mut snapshot = snapshot.clone();
    if let Some(elements) = snapshot.get("elements").and_then(Value::as_array) {
        let lines: Vec<Value> = elements.iter().map(|element| Value::String(element_line(element))).collect();
        snapshot["elements"] = Value::Array(lines);
    }
    snapshot
}

/// `snapshotTextResult(value)`.
fn snapshot_text_result(value: &Value) -> Value {
    let shown = if value.get("elements").is_some() {
        with_element_lines(value)
    } else if let Some(snapshot) = value.get("snapshot") {
        let mut value = value.clone();
        value["snapshot"] = with_element_lines(snapshot);
        value
    } else {
        value.clone()
    };
    text_result(&shown)
}

/// The CDP modifier bits of the tool's modifier names.
fn modifier_bits(args: &Value) -> u64 {
    args.get("modifiers").and_then(Value::as_array).map_or(0, |names| {
        names.iter().filter_map(Value::as_str).fold(0, |bits, name| {
            bits | match name {
                "Alt" => 1,
                "Control" => 2,
                "Meta" => 4,
                "Shift" => 8,
                _ => 0,
            }
        })
    })
}

fn timeout_ms(args: &Value) -> u64 {
    args.get("timeoutMs").and_then(Value::as_u64).unwrap_or(10_000).max(1)
}

/// A host call of an input action: the method and its parameters (without the tab).
fn input_action(tool: &str, args: &Value) -> AppResult<(&'static str, Value)> {
    let mut p = json!({ "timeoutMs": timeout_ms(args) });
    let mut set = |key: &str, value: Option<&Value>| {
        if let Some(value) = value.filter(|value| !value.is_null()) {
            p[key] = value.clone();
        }
    };
    let method = match tool {
        "click" => {
            set("target", args.get("target"));
            set("button", args.get("button"));
            set("clickCount", args.get("clickCount"));
            p["modifiers"] = json!(modifier_bits(args));
            "click"
        }
        "type" => {
            let target = args.get("target").filter(|target| !target.is_null());
            if target.is_none() && args.get("mode").is_some_and(|mode| !mode.is_null()) {
                return Err(AppError::new("type mode requires a target."));
            }
            set("target", target);
            set("text", args.get("text"));
            if target.is_some() {
                p["mode"] = args.get("mode").filter(|mode| !mode.is_null()).cloned().unwrap_or_else(|| json!("replace"));
            }
            p["submit"] = json!(args.get("submit") == Some(&json!(true)));
            "type"
        }
        "press" => {
            set("key", args.get("key"));
            set("target", args.get("target"));
            "press"
        }
        "hover" => {
            set("target", args.get("target"));
            "hover"
        }
        "scroll" => {
            let dx = args.get("deltaX").and_then(Value::as_f64).unwrap_or(0.0);
            let dy = args.get("deltaY").and_then(Value::as_f64).unwrap_or(0.0);
            if dx == 0.0 && dy == 0.0 {
                return Err(AppError::new("scroll requires deltaX or deltaY."));
            }
            set("target", args.get("target"));
            p["dx"] = json!(dx);
            p["dy"] = json!(dy);
            "scroll"
        }
        "select_option" => {
            set("target", args.get("target"));
            set("values", args.get("values"));
            "select"
        }
        "set_checked" => {
            set("target", args.get("target"));
            set("checked", args.get("checked"));
            "setChecked"
        }
        "upload_files" => {
            set("target", args.get("target"));
            set("paths", args.get("paths"));
            "uploadFiles"
        }
        "drag" => {
            set("from", args.get("source"));
            set("to", args.get("target"));
            "drag"
        }
        other => return Err(AppError::new(format!("Unknown browser action: {other}"))),
    };
    Ok((method, p))
}

impl BrowserApp {
    /// `#canUseToolTab`: the tab of this chat, a tab shared with this chat, or a tab of the same agent.
    fn tool_can_use(tab: &AppTab, call: &AgentToolCall) -> bool {
        Self::tab_usable(tab, &call.thread_id, call.owner_agent_id.as_deref())
    }

    pub(super) fn tab_usable(tab: &AppTab, thread_id: &str, owner_agent_id: Option<&str>) -> bool {
        if tab.private.is_some() {
            return false;
        }
        if tab.owner_thread_id.as_deref() == Some(thread_id) {
            return tab.owner_agent_id.is_none() || tab.owner_agent_id.as_deref() == owner_agent_id;
        }
        let Some(owner) = &tab.owner_agent_id else { return false };
        Some(owner.as_str()) == owner_agent_id
    }

    /// `#requireToolTab`: the tab can be used by this call, and no person controls it.
    fn require_free_tab(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<()> {
        let s = lock(&self.state);
        let tab = s.tab(tab_id).filter(|tab| Self::tool_can_use(tab, call));
        if tab.is_none() {
            if let Some(message) = self.closed_tab_message(tab_id) {
                return Err(AppError::new(message));
            }
            return Err(AppError::new(format!("Unknown browser tab: {tab_id}")));
        }
        if s.takeover.contains(tab_id) {
            return Err(AppError::new(format!("Browser tab is under user takeover: {tab_id}")));
        }
        if s.user_control.contains_key(tab_id) {
            return Err(AppError::new(format!(
                "A person controls the browser tab {tab_id} now. Wait until they give it back, then take a fresh snapshot."
            )));
        }
        Ok(())
    }

    fn require_tool_tab(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<()> {
        self.require_free_tab(call, tab_id)?;
        self.require_no_dialog(call, tab_id)
    }

    fn tab_arg(args: &Value) -> AppResult<String> {
        args.get("tabId").and_then(Value::as_str).map(str::to_string).ok_or_else(|| AppError::new("tabId is required."))
    }

    /// The host's snapshot of the tab (`readTabSnapshot`), as `BrowserSnapshot`.
    async fn agent_snapshot(&self, tab_id: &str) -> AppResult<Value> {
        let id = tab_id.to_string();
        self.enqueue(tab_id, |host_id| async move {
            let mut snapshot = self.host_call("snapshot", json!({ "tabId": host_id, "settle": true, "timeoutMs": 10_000 })).await?;
            let revision = snapshot["elements"]
                .as_array()
                .and_then(|elements| elements.first())
                .and_then(|element| element["ref"].as_str())
                .and_then(|reference| reference.split(':').next())
                .and_then(|revision| revision.parse::<u64>().ok());
            let mut out = Map::new();
            out.insert("tabId".into(), json!(id));
            if let Some(revision) = revision {
                out.insert("revision".into(), json!(revision));
            }
            if let Some(fields) = snapshot.as_object_mut() {
                for (key, value) in std::mem::take(fields) {
                    out.insert(key, value);
                }
            }
            Ok(Value::Object(out))
        })
        .await
    }

    /// `readActionStatus`: the page status after an action.
    pub(super) async fn agent_status(&self, tab_id: &str) -> AppResult<Value> {
        let id = tab_id.to_string();
        self.enqueue(tab_id, |host_id| async move {
            let page = self.host_call("url", json!({ "tabId": host_id })).await?;
            Ok(json!({ "tabId": id, "url": page["url"], "title": page["title"] }))
        })
        .await
    }

    /// An input action on the tab (`#runInputTool` without its result).
    async fn agent_input(&self, tab_id: &str, tool: &str, args: &Value) -> AppResult<()> {
        let (method, params) = input_action(tool, args)?;
        let id = tab_id.to_string();
        self.enqueue(tab_id, |host_id| async move {
            let mut params = params;
            params["tabId"] = json!(host_id);
            let outcome = self.host_call(method, params).await?;
            self.dialog_of_action(&outcome).await;
            if outcome.get("navigated") == Some(&json!(true))
                && let Some(tab) = lock(&self.state).tab_mut(&id)
            {
                tab.documents += 1;
            }
            self.refresh_info(&id, &host_id).await;
            Ok(())
        })
        .await
    }

    /// `#navigate` of the tool (an address or a direction).
    async fn agent_navigate(&self, tab_id: &str, args: &Value) -> AppResult<()> {
        let url = args.get("url").and_then(Value::as_str).map(str::to_string);
        let direction = args.get("direction").and_then(Value::as_str);
        match (url, direction) {
            (Some(url), _) => self.navigate(NavigateInput::Url { tab_id: tab_id.to_string(), url }).await?,
            (None, Some("reload")) => self.reload(tab_id).await?,
            (None, Some(direction)) => {
                self.navigate(NavigateInput::Direction { tab_id: tab_id.to_string(), back: direction == "back" }).await?
            }
            (None, None) => return Err(AppError::new("navigate requires url or direction.")),
        }
        let host_id = lock(&self.state).tab(tab_id).and_then(|tab| tab.host_id.clone());
        if let Some(host_id) = host_id {
            self.refresh_info(tab_id, &host_id).await;
        }
        Ok(())
    }

    async fn agent_wait_for(&self, tab_id: &str, args: &Value) -> AppResult<()> {
        let mut params = json!({ "timeoutMs": timeout_ms(args) });
        let mut any = false;
        for key in ["target", "text", "url", "state"] {
            if let Some(value) = args.get(key).filter(|value| !value.is_null()) {
                params[key] = value.clone();
                any = true;
            }
        }
        if !any {
            return Err(AppError::new("wait_for requires a condition."));
        }
        self.enqueue(tab_id, |host_id| async move {
            params["tabId"] = json!(host_id);
            self.host_call("waitFor", params).await.map(|_| ())
        })
        .await
    }

    async fn agent_evaluate(&self, tab_id: &str, expression: &str, await_promise: bool, timeout: u64, max_bytes: Option<u64>) -> AppResult<Value> {
        let mut params = json!({ "expression": expression, "awaitPromise": await_promise, "timeoutMs": timeout, "undefinedAsNull": true });
        if let Some(max) = max_bytes {
            params["maxBytes"] = json!(max);
        }
        // Agent code runs in this page: a saved login is not filled into it (the code could read the field).
        if let Some(tab) = lock(&self.state).tab_mut(tab_id) {
            let origin = super::secret::web_origin(&tab.current_url()).unwrap_or_default();
            tab.agent_code = Some((origin, tab.documents));
        }
        self.enqueue(tab_id, |host_id| async move {
            params["tabId"] = json!(host_id);
            let answer = self.host_call("evaluate", params).await?;
            Ok(answer.get("value").cloned().unwrap_or(Value::Null))
        })
        .await
    }

    /// The tabs that this call can use (`#toolTabs`).
    fn agent_tabs(&self, call: &AgentToolCall) -> Value {
        let s = lock(&self.state);
        let tabs: Vec<Value> = s
            .tabs
            .iter()
            .filter(|tab| Self::tool_can_use(tab, call))
            .map(|tab| {
                let mut listed = self.public_tab(&s, tab, false);
                let chat = if tab.owner_thread_id.as_deref() == Some(call.thread_id.as_str()) { THIS_CHAT } else { OTHER_CHAT };
                listed["chat"] = json!(chat);
                listed
            })
            .collect();
        let ids: Vec<&str> = tabs.iter().filter_map(|tab| tab["id"].as_str()).collect();
        let active = s
            .active
            .as_deref()
            .filter(|active| ids.contains(active))
            .map(str::to_string)
            .or_else(|| ids.last().map(|id| id.to_string()));
        json!({ "tabs": tabs, "activeTabId": active })
    }

    /// `handleDynamicTool(params)`: a failure of the operation is a failed result, as in the TS host.
    pub async fn handle_agent_tool(self: &Arc<Self>, call: AgentToolCall) -> Value {
        let _running = self.begin_call(&call);
        match self.agent_tool(&call).await {
            Ok(result) => result,
            Err(error) => failed_result(&self.shell.redact(&error.message)),
        }
    }

    async fn agent_tool(self: &Arc<Self>, call: &AgentToolCall) -> AppResult<Value> {
        let args = &call.args;
        match call.tool.as_str() {
            "open" => {
                let url = args.get("url").and_then(Value::as_str).unwrap_or_default().to_string();
                let input = OpenInput {
                    url,
                    owner_thread_id: Some(call.thread_id.clone()),
                    owner_agent_id: call.owner_agent_id.clone(),
                    focus: false,
                };
                // The agent's tab at this address opens again instead of a second one.
                let reused = self.reuse_agent_tab(&call.thread_id, call.owner_agent_id.as_deref(), &input.url).await;
                let tab = match reused {
                    Some(tab) => tab,
                    None => self.open_tab(input, false).await?,
                };
                let tab_id = tab["id"].as_str().unwrap_or_default().to_string();
                match self.agent_snapshot(&tab_id).await {
                    Ok(snapshot) => Ok(snapshot_text_result(&snapshot)),
                    Err(error) => Ok(text_result(&json!({ "tab": tab, "snapshotError": self.shell.redact(&error.message) }))),
                }
            }
            "list_tabs" => Ok(text_result(&self.agent_tabs(call))),
            "status" => {
                let mut tabs = self.agent_tabs(call);
                tabs["control"] = self.control_state();
                Ok(text_result(&tabs))
            }
            "snapshot" => {
                let tab_id = Self::tab_arg(args)?;
                self.require_tool_tab(call, &tab_id)?;
                let snapshot = self.agent_snapshot(&tab_id).await?;
                let mut result = snapshot_text_result(&snapshot);
                if args.get("image").and_then(Value::as_str) == Some("always") {
                    let image = self.agent_screenshot(&tab_id, None).await?;
                    if let Some(items) = result["contentItems"].as_array_mut() {
                        items.push(json!({ "type": "inputImage", "imageUrl": image }));
                    }
                }
                Ok(result)
            }
            "navigate" => {
                let tab_id = Self::tab_arg(args)?;
                self.require_tool_tab(call, &tab_id)?;
                let work = async {
                    self.agent_navigate(&tab_id, args).await?;
                    Ok(snapshot_text_result(&self.agent_snapshot(&tab_id).await?))
                };
                self.answer_with_dialogs(call, &tab_id, work).await
            }
            "click" | "type" | "press" | "hover" | "scroll" | "select_option" | "set_checked" | "drag" | "upload_files" => {
                let tab_id = Self::tab_arg(args)?;
                self.require_tool_tab(call, &tab_id)?;
                let work = async {
                    self.agent_input(&tab_id, &call.tool, args).await?;
                    if lock(&self.state).tab(&tab_id).is_none() {
                        return Ok(text_result(&json!({ "tabId": tab_id, "closed": true })));
                    }
                    if args.get("snapshot") == Some(&json!(true)) {
                        Ok(snapshot_text_result(&self.agent_snapshot(&tab_id).await?))
                    } else {
                        Ok(text_result(&self.agent_status(&tab_id).await?))
                    }
                };
                self.answer_with_dialogs(call, &tab_id, work).await
            }
            "wait_for" => {
                let tab_id = Self::tab_arg(args)?;
                self.require_tool_tab(call, &tab_id)?;
                let work = async {
                    self.agent_wait_for(&tab_id, args).await?;
                    Ok(snapshot_text_result(&self.agent_snapshot(&tab_id).await?))
                };
                self.answer_with_dialogs(call, &tab_id, work).await
            }
            "evaluate" => {
                let tab_id = Self::tab_arg(args)?;
                self.require_tool_tab(call, &tab_id)?;
                let expression = args.get("expression").and_then(Value::as_str).unwrap_or_default();
                let await_promise = args.get("awaitPromise").and_then(Value::as_bool).unwrap_or(true);
                let work = async {
                    let value = self.agent_evaluate(&tab_id, expression, await_promise, timeout_ms(args), None).await?;
                    Ok(value_text_result(&value))
                };
                self.answer_with_dialogs(call, &tab_id, work).await
            }
            "screenshot" => {
                let tab_id = Self::tab_arg(args)?;
                self.require_tool_tab(call, &tab_id)?;
                let target = args.get("ref").and_then(Value::as_str).map(|reference| json!({ "kind": "ref", "ref": reference }));
                let image = self.agent_screenshot(&tab_id, target).await?;
                Ok(json!({ "success": true, "contentItems": [{ "type": "inputImage", "imageUrl": image }] }))
            }
            "handle_dialog" => {
                let tab_id = Self::tab_arg(args)?;
                self.require_free_tab(call, &tab_id)?;
                Ok(text_result(&self.agent_answer_dialog(call, &tab_id).await?))
            }
            "close_tab" => {
                let tab_id = Self::tab_arg(args)?;
                if lock(&self.state).tab(&tab_id).is_some() {
                    self.require_free_tab(call, &tab_id)?;
                }
                self.close(&tab_id).await?;
                Ok(text_result(&json!({ "closed": true })))
            }
            "run_script" => self.agent_run_script(call).await,
            "submit_secret" | "request_takeover" | "list_logins" | "list_vault_items" | "save_vault_item" | "request_vault_item"
            | "delete_vault_item" => Err(AppError::new("This tool is answered by the takeover and Vault flows.")),
            other => Err(AppError::new(format!(
                "The browser tool {other} is not available in this app yet. Use run_script, or the other browser tools."
            ))),
        }
    }

    /// `screenshot(tabId, target)`: the image as a data URL.
    async fn agent_screenshot(&self, tab_id: &str, target: Option<Value>) -> AppResult<String> {
        self.enqueue(tab_id, |host_id| async move {
            let mut params = json!({ "tabId": host_id, "format": "png" });
            if let Some(target) = target {
                params["target"] = target;
            }
            let shot = self.host_call("screenshot", params).await?;
            let data = shot["data"].as_str().unwrap_or_default();
            Ok(format!("data:image/png;base64,{data}"))
        })
        .await
    }

    /// `#runStep`: one step of a `run_script` script.
    async fn agent_step(&self, call: &AgentToolCall, tab_id: &str, step: &Value) -> StepOutcome {
        if let Err(error) = self.require_tool_tab(call, tab_id) {
            if lock(&self.state).tab(tab_id).is_none() {
                return StepOutcome::TabClosed;
            }
            if lock(&self.state).user_control.contains_key(tab_id) {
                return StepOutcome::UserControl;
            }
            return StepOutcome::Error(self.shell.redact(&error.message));
        }
        match self.with_dialogs(call, tab_id, self.run_step(tab_id, step)).await {
            Ok(Acted::Dialog(dialog)) => StepOutcome::Dialog { note: dialog.note.to_string(), dialog: dialog.dialog },
            Ok(Acted::Done(value)) if lock(&self.state).tab(tab_id).is_some() => StepOutcome::Ok(value),
            Ok(Acted::Done(_)) => StepOutcome::TabClosed,
            Err(_) if lock(&self.state).tab(tab_id).is_none() => StepOutcome::TabClosed,
            Err(error) => StepOutcome::Error(self.shell.redact(&error.message)),
        }
    }

    async fn run_step(&self, tab_id: &str, step: &Value) -> AppResult<Option<Value>> {
        let action = step["action"].as_str().unwrap_or_default();
        match action {
            "navigate" => self.agent_navigate(tab_id, step).await.map(|_| None),
            "wait_for" => self.agent_wait_for(tab_id, step).await.map(|_| None),
            "evaluate" => {
                let expression = step["expression"].as_str().unwrap_or_default();
                let await_promise = step["awaitPromise"].as_bool().unwrap_or(true);
                self.agent_evaluate(tab_id, expression, await_promise, timeout_ms(step), Some(SCRIPT_EVALUATE_MAX_BYTES)).await.map(Some)
            }
            "snapshot" => self.agent_snapshot(tab_id).await.map(Some),
            "click" | "type" | "press" | "hover" | "scroll" | "select_option" | "set_checked" => {
                self.agent_input(tab_id, action, step).await.map(|_| None)
            }
            other => Err(AppError::new(format!("Unknown browser step: {other}"))),
        }
    }

    /// `run_script`: the script in the sandbox, its steps on the tab, then the final snapshot.
    async fn agent_run_script(self: &Arc<Self>, call: &AgentToolCall) -> AppResult<Value> {
        let args = &call.args;
        let tab_id = Self::tab_arg(args)?;
        self.require_tool_tab(call, &tab_id)?;
        let me = Arc::downgrade(self);
        let url_tab = tab_id.clone();
        let options = ScriptOptions {
            script: args.get("script").and_then(Value::as_str).unwrap_or_default().to_string(),
            timeout_ms: args.get("timeoutMs").and_then(Value::as_u64).unwrap_or(SCRIPT_DEFAULT_TIMEOUT_MS),
            max_steps: SCRIPT_MAX_STEPS,
            parse_step: call.parse_step.clone(),
            current_url: Box::new(move || {
                let app = me.upgrade()?;
                let s = lock(&app.state);
                s.tab(&url_tab).map(AppTab::current_url)
            }),
        };
        let (steps, mut requests) = tokio::sync::mpsc::unbounded_channel::<StepRequest>();
        let mut sandbox = tokio::task::spawn_blocking(move || script::run_script_blocking(options, steps));
        let mut open = true;
        let run = loop {
            tokio::select! {
                request = requests.recv(), if open => match request {
                    Some(request) => {
                        let outcome = self.agent_step(call, &tab_id, &request.step).await;
                        let _ = request.reply.send(outcome);
                    }
                    None => open = false,
                },
                ended = &mut sandbox => break ended.map_err(|error| AppError::new(error.to_string()))?,
            }
        };
        let mut payload = json!({ "tabId": tab_id, "status": run.status, "steps": run.steps });
        if !run.log.is_empty() {
            payload["log"] = json!(run.log);
        }
        if let Some(value) = &run.value {
            payload["value"] = value.clone();
            if let Some((kept, note)) = bounded_script_value(value) {
                payload["value"] = json!(kept);
                payload["valueCut"] = json!(note);
            }
        }
        if let Some(error) = &run.error {
            payload["error"] = json!(self.shell.redact(error));
        }
        if let Some(dialog) = &run.dialog {
            payload["dialog"] = dialog.clone();
        }
        let mut snapshot_error = None;
        if args.get("finalSnapshot") != Some(&json!(false))
            && !matches!(run.status, "user_control" | "tab_closed" | "dialog")
            && lock(&self.state).tab(&tab_id).is_some()
        {
            match self.agent_snapshot(&tab_id).await {
                Ok(snapshot) => payload["snapshot"] = snapshot,
                Err(error) => snapshot_error = Some(self.shell.redact(&error.message)),
            }
        }
        if let Some(error) = &snapshot_error {
            payload["snapshotError"] = json!(error);
        }
        if payload.get("snapshot").is_none() && (run.status != "completed" || snapshot_error.is_some()) {
            let url = lock(&self.state).tab(&tab_id).map(AppTab::current_url);
            if let Some(url) = url {
                payload["url"] = json!(url);
            }
        }
        let mut result = snapshot_text_result(&payload);
        result["success"] = json!(run.status == "completed");
        Ok(result)
    }

    /// `listTabs()` for the attention registry: every tab, as the app lists it (owner, address, user control).
    pub fn agent_list_tabs(&self) -> Vec<Value> {
        let s = lock(&self.state);
        self.list_with(&s)
    }

    /// `toolCanUseTab(params, tabId)`.
    pub fn agent_can_use_tab(&self, thread_id: &str, owner_agent_id: Option<&str>, tab_id: &str) -> bool {
        lock(&self.state).tab(tab_id).is_some_and(|tab| Self::tab_usable(tab, thread_id, owner_agent_id))
    }

    /// `beginTakeover(tabId)`: the person takes the tab to sign in or to solve a check. The tab shows in the panel, and
    /// the idle close and the tab limit leave it alone until `end_agent_takeover`.
    pub fn begin_agent_takeover(&self, tab_id: &str) -> AppResult<()> {
        {
            let mut s = lock(&self.state);
            if s.tab(tab_id).is_none() {
                return Err(AppError::text("error.backend.browserTabNotFound", &[]));
            }
            s.takeover.insert(tab_id.to_string());
            s.active = Some(tab_id.to_string());
        }
        self.apply_view();
        self.emit_changed();
        Ok(())
    }

    /// `endTakeover(tabId)`.
    pub fn end_agent_takeover(&self, tab_id: &str) {
        let had = lock(&self.state).takeover.remove(tab_id);
        if had {
            self.emit_changed();
        }
    }

    /// `userControlTabFor(params)`: the tab of this call that the person controls now. `open`, `list_tabs` and `status`
    /// name no tab: any tab of the call that the person controls counts.
    pub fn agent_user_control_tab(&self, tool: &str, args: &Value, thread_id: &str, owner_agent_id: Option<&str>) -> Option<String> {
        let s = lock(&self.state);
        if matches!(tool, "open" | "list_tabs" | "status") {
            return s
                .tabs
                .iter()
                .find(|tab| s.user_control.contains_key(&tab.id) && Self::tab_usable(tab, thread_id, owner_agent_id))
                .map(|tab| tab.id.clone());
        }
        let tab_id = args.get("tabId").and_then(Value::as_str)?;
        let tab = s.tab(tab_id)?;
        (s.user_control.contains_key(tab_id) && Self::tab_usable(tab, thread_id, owner_agent_id)).then(|| tab_id.to_string())
    }

    /// `awaitUserControlRelease(tabId)`: ends when the person gives the tab back or the tab closes.
    pub async fn await_agent_control_release(&self, tab_id: &str) {
        while lock(&self.state).user_control.contains_key(tab_id) {
            let released = self.control_released.notified();
            if !lock(&self.state).user_control.contains_key(tab_id) {
                return;
            }
            // The timeout covers a release between the check and the wait.
            let _ = tokio::time::timeout(std::time::Duration::from_millis(500), released).await;
        }
    }

}

