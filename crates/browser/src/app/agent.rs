//! The agents' browser tools (`BrowserHost.handleDynamicTool` and its `#toolHandlers` of src/backend/browser-host.ts)
//! on the tabs of this app. The agent runtime checks the arguments with the tool schemas first; each tool here runs in
//! the tab's queue, on the host tab, and answers a `DynamicToolResult` (`{ success, contentItems }`).
//!
//! `run_script` runs in the QuickJS sandbox of [`super::script`]; the page readings are in `agent_snapshot`, the device
//! sizes and recordings in `environment`, the forms in `forms`, the page dialogs in `page_dialogs`.
use super::agent_snapshot::closed_tab;
use super::chats::{TabOwner, of_another_chat, tabs_out_of_reach};
use super::forms::CardVault;
use super::page_dialogs::PageDialog;
use super::script::{self, ScriptOptions, StepOutcome, StepParse, StepRequest};
use super::{AppTab, BROWSER_PAGE_CRASH_KEPT, BrowserApp, NAVIGATION_MS, TOOL_QUEUE_WAIT, lock};
use crate::app::inputs::{NavigateInput, OpenInput};
use crate::app::text::{AppError, AppResult};
use crate::tab::INPUT_LATE;
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

/// `BROWSER_SCRIPT_DEFAULT_TIMEOUT_MS`, `BROWSER_SCRIPT_MAX_STEPS`, `BROWSER_SCRIPT_EVALUATE_MAX_BYTES`.
const SCRIPT_DEFAULT_TIMEOUT_MS: u64 = 60_000;
const SCRIPT_MAX_STEPS: usize = 200;
const SCRIPT_EVALUATE_MAX_BYTES: u64 = 1024 * 1024;
/// `BROWSER_VALUE_TEXT_LIMIT`.
const VALUE_TEXT_LIMIT: usize = 16_000;
const OTHER_CHAT_NOTE: &str = "A tab whose chat is not \"this chat\" belongs to another chat of this agent, and this chat can use it. When otherChatWorking is true, another chat used the tab in the last 2 minutes and can still work in it: do not navigate, type in, or close it. Open a new tab instead, or wait.";
pub(super) const PROTECTED: &str = "Browser inspection is protected during authentication. Use takeover.";
const SILENT_PAGE_ADVICE: &str = "The page does not answer because a script on it keeps running. Reload the tab with navigate direction=reload, which ends the stuck page first, or close the tab.";
/// The host ends a late input itself; this limit is for what it does before the input.
const INPUT_BACKSTOP: Duration = Duration::from_millis(500);

pub type SiteMemories = Arc<dyn Fn(&str) -> Vec<Value> + Send + Sync>;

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
    pub cards: Option<Arc<dyn CardVault>>,
    pub site_memories: Option<SiteMemories>,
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
pub(super) fn snapshot_text_result(value: &Value) -> Value {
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
    /// `#requireToolTab`: the tab can be used by this call, and no person controls it.
    pub(super) fn require_tool_tab(&self, call: &AgentToolCall, tab_id: &str, dialog_tool: bool) -> AppResult<()> {
        let dialog = self.require_free_tab(&call.thread_id, call.owner_agent_id.as_deref(), tab_id)?;
        self.note_tool_use(call, tab_id);
        match dialog.filter(|_| !dialog_tool) {
            Some(dialog) => Err(AppError::new(dialog.refusal(&call.thread_id, Some(&call.turn_id)))),
            None => Ok(()),
        }
    }

    pub(super) fn require_free_tab(&self, thread_id: &str, owner_agent_id: Option<&str>, tab_id: &str) -> AppResult<Option<PageDialog>> {
        let usable = self.agent_can_use_tab(thread_id, owner_agent_id, tab_id);
        let s = lock(&self.state);
        let Some(tab) = s.tab(tab_id).filter(|_| usable) else {
            let closed = self.closed_tab_message(tab_id);
            return Err(AppError::new(closed.unwrap_or_else(|| format!("Unknown browser tab: {tab_id}"))));
        };
        match s.held_from_agents(tab_id) {
            Some(held) => Err(AppError::new(held)),
            None => Ok(tab.dialog.clone()),
        }
    }

    /// `boundEngineOperation`: the answer of the page within the limit; the text of a late one names a stuck page.
    pub(super) async fn in_time<T>(&self, host_id: &str, limit: Duration, late: &str, work: impl Future<Output = AppResult<T>>) -> AppResult<T> {
        match tokio::time::timeout(limit, work).await {
            Ok(answer) => answer,
            Err(_) => Err(AppError::new(self.late_text(host_id, late, "").await)),
        }
    }

    async fn late_text(&self, host_id: &str, late: &str, advice: &str) -> String {
        let asked = self.host_call("pageAnswers", json!({ "tabId": host_id })).await;
        let silent = asked.is_ok_and(|asked| asked["answers"] == json!(false));
        format!("{late} {}", if silent { SILENT_PAGE_ADVICE } else { advice }).trim_end().to_string()
    }

    fn tab_arg(args: &Value) -> AppResult<String> {
        args.get("tabId").and_then(Value::as_str).map(str::to_string).ok_or_else(|| AppError::new("tabId is required."))
    }

    /// An input action on the tab (`#runInputTool` without its result).
    async fn agent_input(&self, tab_id: &str, tool: &str, args: &Value) -> AppResult<()> {
        let (method, params) = input_action(tool, args)?;
        let limit = Duration::from_millis(timeout_ms(args)) + INPUT_BACKSTOP;
        self.enqueue_tool(tab_id, |host_id| async move {
            let mut params = params;
            params["tabId"] = json!(host_id);
            let late = format!("Browser {tool} timed out.");
            let outcome = match self.in_time(&host_id, limit, &late, self.host_call(method, params)).await {
                Err(error) if error.message == INPUT_LATE => {
                    let late = format!("Browser {tool} {INPUT_LATE}");
                    return Err(AppError::new(self.late_text(&host_id, &late, "Check the page before you repeat the action.").await));
                }
                outcome => outcome?,
            };
            self.dialog_of_input(tab_id, &outcome).await;
            self.refresh_info(tab_id, &host_id).await;
            Ok(())
        })
        .await
    }

    async fn dialog_or<T>(&self, call: &AgentToolCall, tab_id: &str, work: impl Future<Output = AppResult<T>>) -> AppResult<Result<T, PageDialog>> {
        let _watch = self.watch_dialogs(tab_id, call);
        match self.or_dialog(tab_id, work).await {
            Ok(outcome) => outcome.map(Ok),
            Err(dialog) => Ok(Err(dialog)),
        }
    }

    pub(super) async fn agent_action(&self, call: &AgentToolCall, tab_id: &str, tool: &str, args: &Value, snapshot: bool) -> AppResult<Value> {
        let work = async {
            let sent = self.agent_input(tab_id, tool, args).await;
            if lock(&self.state).tab(tab_id).is_none() {
                return Ok(text_result(&closed_tab(tab_id)));
            }
            sent?;
            self.agent_page_result(call, tab_id, snapshot).await
        };
        Ok(match self.dialog_or(call, tab_id, work).await? {
            Ok(result) => result,
            Err(dialog) => text_result(&dialog.result(tab_id)),
        })
    }

    /// `#navigate` of the tool (an address or a direction).
    pub(super) async fn agent_navigate(&self, tab_id: &str, args: &Value) -> AppResult<()> {
        let url = args.get("url").and_then(Value::as_str).map(str::to_string);
        let direction = args.get("direction").and_then(Value::as_str);
        let (limit, wait) = (args.get("timeoutMs").and_then(Value::as_u64).unwrap_or(NAVIGATION_MS), Some(TOOL_QUEUE_WAIT));
        let tab = tab_id.to_string();
        match (url, direction) {
            (Some(url), _) => self.navigate_within(NavigateInput::Url { tab_id: tab, url }, limit, wait).await?,
            (None, Some("reload")) => self.reload_within(tab_id, limit, wait).await?,
            (None, Some(direction)) => self.navigate_within(NavigateInput::Direction { tab_id: tab, back: direction == "back" }, limit, wait).await?,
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
        let limit = Duration::from_millis(timeout_ms(args)) + INPUT_BACKSTOP;
        self.enqueue_tool(tab_id, |host_id| async move {
            params["tabId"] = json!(host_id);
            self.in_time(&host_id, limit, "Browser wait condition timed out.", self.host_call("waitFor", params)).await.map(|_| ())
        })
        .await
    }

    async fn agent_evaluate(&self, tab_id: &str, expression: &str, await_promise: bool, timeout: u64, max_bytes: Option<u64>) -> AppResult<Value> {
        let mut params = json!({
            "expression": expression,
            "awaitPromise": await_promise,
            "timeoutMs": timeout,
            "undefinedAsNull": true,
            "overflowNote": script::BROWSER_VALUE_TOO_LARGE,
            "masked": true,
        });
        if let Some(max) = max_bytes {
            params["maxBytes"] = json!(max);
        }
        let limit = Duration::from_millis(timeout) + INPUT_BACKSTOP;
        self.enqueue_tool(tab_id, |host_id| async move {
            self.require_no_secret_document(tab_id, "Page evaluation")?;
            // Agent code runs in this page: a saved login is not filled into it (the code could read the field).
            self.note_agent_code(tab_id, None);
            params["tabId"] = json!(host_id);
            let answer = self.in_time(&host_id, limit, "Browser evaluate timed out.", self.host_call("evaluate", params)).await;
            let masked = self.host_call("scrubTexts", json!({ "tabId": host_id, "known": answer.is_err(), "texts": match &answer {
                Ok(answer) => answer["value"].clone(),
                Err(error) => json!(error.message),
            } })).await;
            let address = self.host_call("url", json!({ "tabId": host_id })).await.ok();
            self.note_agent_code(tab_id, address.as_ref().and_then(|address| address["url"].as_str()));
            match (answer, masked) {
                (Ok(_), Ok(mut masked)) => Ok(masked["texts"].take()),
                (Ok(_), Err(error)) => Err(error),
                (Err(_), Ok(masked)) => Err(AppError::new(masked["texts"].as_str().unwrap_or("Browser evaluate failed."))),
                (Err(_), Err(_)) => Err(AppError::new("Browser evaluate failed.")),
            }
        })
        .await
    }

    /// The tabs that this call can use (`#toolTabs`).
    async fn agent_tabs(&self, call: &AgentToolCall) -> Value {
        let others = self.other_chats(call);
        let (found, active) = {
            let s = lock(&self.state);
            let found = s.tabs.iter().map(|tab| {
                let mut listed = self.public_tab(&s, tab, false);
                if others.used_lately(tab) {
                    listed["otherChatWorking"] = json!(true);
                }
                if let Some(dialog) = &tab.dialog {
                    listed["dialog"] = dialog.listed();
                }
                (TabOwner::of(tab), tab.host_id.clone(), listed)
            });
            (found.collect::<Vec<_>>(), s.active.clone())
        };
        let mut notes = Vec::new();
        let (mut tabs, out_of_reach) = {
            let chats = self.chats_of(call);
            let (usable, rest): (Vec<_>, Vec<_>) = found.into_iter().partition(|(owner, _, _)| chats.may_use(owner));
            let labelled = usable.into_iter().map(|(owner, host_id, mut listed)| {
                let label = chats.label(&owner);
                if notes.is_empty() && of_another_chat(&label) {
                    notes.push(OTHER_CHAT_NOTE.to_string());
                }
                listed["chat"] = json!(label);
                (host_id, listed)
            });
            (labelled.collect::<Vec<_>>(), rest.iter().filter(|(owner, _, _)| chats.of_agent(owner)).count())
        };
        for (host_id, tab) in &mut tabs {
            for key in ["title", "url"] {
                tab[key] = json!(self.scrub(host_id.as_deref(), tab[key].as_str().unwrap_or_default()).await);
            }
        }
        let tabs: Vec<Value> = tabs.into_iter().map(|(_, tab)| tab).collect();
        let active = active.map(Value::from).filter(|active| tabs.iter().any(|tab| tab["id"] == *active));
        let active = active.or_else(|| tabs.last().map(|tab| tab["id"].clone()));
        let mut listed = json!({ "tabs": tabs, "activeTabId": active });
        if out_of_reach > 0 {
            listed["otherChatTabs"] = json!(out_of_reach);
            notes.push(tabs_out_of_reach(out_of_reach));
        }
        if !notes.is_empty() {
            listed["note"] = json!(notes.join(" "));
        }
        listed
    }

    /// `handleDynamicTool(params)`: a failure of the operation is a failed result, as in the TS host.
    pub async fn handle_agent_tool(self: &Arc<Self>, call: AgentToolCall) -> Value {
        let _running = self.begin_call(&call);
        let result = match self.agent_tool(&call).await {
            Ok(result) => result,
            Err(error) => failed_result(&self.shell.redact(&error.message)),
        };
        self.with_download_notes(&call, result)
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
                let reused = self.reuse_agent_tab(call, &input.url).await?;
                let tab = match reused {
                    Some(tab) => tab,
                    None => self.open_tab(input, false).await?,
                };
                let tab_id = tab["id"].as_str().unwrap_or_default().to_string();
                self.note_tool_use(call, &tab_id);
                match self.agent_snapshot(call, &tab_id, None).await {
                    Ok(snapshot) => Ok(snapshot_text_result(&snapshot)),
                    Err(error) => Ok(text_result(&json!({ "tab": tab, "snapshotError": self.shell.redact(&error.message) }))),
                }
            }
            "list_tabs" => Ok(text_result(&self.agent_tabs(call).await)),
            "status" => {
                let mut tabs = self.agent_tabs(call).await;
                tabs["control"] = json!({ "sessions": self.sessions_of(|thread| thread == call.thread_id) });
                Ok(text_result(&tabs))
            }
            "close_tab" => {
                let tab_id = Self::tab_arg(args)?;
                if lock(&self.state).tab(&tab_id).is_some() {
                    self.require_tool_tab(call, &tab_id, true)?;
                }
                self.close(&tab_id).await?;
                Ok(text_result(&json!({ "closed": true })))
            }
            "submit_secret" | "request_takeover" | "list_logins" | "list_vault_items" | "save_vault_item" | "request_vault_item"
            | "delete_vault_item" => Err(AppError::new("This tool is answered by the takeover and Vault flows.")),
            tool => {
                let tab_id = Self::tab_arg(args)?;
                self.require_tool_tab(call, &tab_id, tool == "handle_dialog")?;
                let crashes = self.crashes_of(&tab_id);
                let answer = Box::pin(self.agent_tab_tool(call, tool, &tab_id)).await;
                match self.crash_since(&tab_id, crashes) {
                    Some(text) if answer.is_err() => Err(AppError::new(text)),
                    _ => answer,
                }
            }
        }
    }

    fn crashes_of(&self, tab_id: &str) -> u64 {
        lock(&self.state).tab(tab_id).map_or(0, |tab| tab.crashes)
    }

    fn crash_since(&self, tab_id: &str, crashes: u64) -> Option<&'static str> {
        lock(&self.state).tab(tab_id).filter(|tab| tab.crashes != crashes).map(AppTab::crash_text)
    }

    async fn agent_tab_tool(self: &Arc<Self>, call: &AgentToolCall, tool: &str, tab_id: &str) -> AppResult<Value> {
        let args = &call.args;
        match tool {
            "snapshot" => self.agent_snapshot_tool(call, tab_id).await,
            "navigate" => {
                self.unless_dialog(call, tab_id, self.agent_navigate(tab_id, args)).await?;
                self.agent_page_result(call, tab_id, true).await
            }
            "click" | "type" | "press" | "hover" | "scroll" | "select_option" | "set_checked" | "drag" | "upload_files" => {
                self.agent_action(call, tab_id, tool, args, args.get("snapshot") == Some(&json!(true))).await
            }
            "wait_for" => {
                self.unless_dialog(call, tab_id, self.agent_wait_for(tab_id, args)).await?;
                Ok(snapshot_text_result(&self.agent_snapshot(call, tab_id, None).await?))
            }
            "evaluate" => {
                let expression = args.get("expression").and_then(Value::as_str).unwrap_or_default();
                let await_promise = args.get("awaitPromise").and_then(Value::as_bool).unwrap_or(true);
                let work = self.agent_evaluate(tab_id, expression, await_promise, timeout_ms(args), None);
                Ok(match self.dialog_or(call, tab_id, work).await? {
                    Ok(value) => value_text_result(&value),
                    Err(dialog) => text_result(&dialog.result(tab_id)),
                })
            }
            "screenshot" => {
                let target = args.get("ref").and_then(Value::as_str).map(|reference| json!({ "kind": "ref", "ref": reference }));
                let image = self.agent_screenshot(call, tab_id, target).await?;
                Ok(json!({ "success": true, "contentItems": [{ "type": "inputImage", "imageUrl": image }] }))
            }
            "handle_dialog" => {
                let id = args.get("dialogId").and_then(Value::as_str).unwrap_or_default();
                let answered = self.answer_agent_dialog(call, tab_id, id, args.get("accept") == Some(&json!(true))).await?;
                Ok(text_result(&answered))
            }
            "fill_fields" => self.agent_fill_fields(call, tab_id).await,
            "fill_card" => self.agent_fill_card(call, tab_id).await,
            "act" => self.agent_act(call, tab_id).await,
            "set_environment" => Ok(snapshot_text_result(&self.agent_set_environment(call, tab_id).await?)),
            "recording_start" => Ok(text_result(&self.agent_recording_start(call, tab_id).await?)),
            "recording_stop" => Ok(text_result(&self.agent_recording_stop(call, tab_id).await?)),
            "run_script" => self.agent_run_script(call, tab_id).await,
            other => Err(AppError::new(format!("Unknown browser tool: {other}"))),
        }
    }

    /// `#runStep`: one step of a `run_script` script.
    async fn agent_step(&self, call: &AgentToolCall, tab_id: &str, step: &Value, crashes: u64) -> StepOutcome {
        if self.crash_since(tab_id, crashes).is_some() {
            return StepOutcome::PageCrashed;
        }
        if let Err(error) = self.require_tool_tab(call, tab_id, false) {
            return self.ended_step(tab_id).unwrap_or_else(|| StepOutcome::Error(self.shell.redact(&error.message)));
        }
        let work = async {
            match step["action"].as_str().unwrap_or_default() {
                "navigate" => self.agent_navigate(tab_id, step).await.map(|_| None),
                "wait_for" => self.agent_wait_for(tab_id, step).await.map(|_| None),
                "evaluate" => {
                    let expression = step["expression"].as_str().unwrap_or_default();
                    let await_promise = step["awaitPromise"].as_bool().unwrap_or(true);
                    self.agent_evaluate(tab_id, expression, await_promise, timeout_ms(step), Some(SCRIPT_EVALUATE_MAX_BYTES)).await.map(Some)
                }
                "snapshot" => self.agent_snapshot(call, tab_id, None).await.map(Some),
                action @ ("click" | "type" | "press" | "hover" | "scroll" | "select_option" | "set_checked") => {
                    self.agent_input(tab_id, action, step).await.map(|_| None)
                }
                other => Err(AppError::new(format!("Unknown browser step: {other}"))),
            }
        };
        let outcome = self.dialog_or(call, tab_id, work).await;
        if let Some(ended) = self.ended_step(tab_id) {
            return ended;
        }
        if self.crash_since(tab_id, crashes).is_some() {
            return StepOutcome::PageCrashed;
        }
        match outcome {
            Ok(Ok(value)) => StepOutcome::Ok(value),
            Ok(Err(dialog)) => {
                let mut result = dialog.result(tab_id);
                StepOutcome::Dialog { dialog: result["dialog"].take(), note: result["note"].as_str().unwrap_or_default().to_string() }
            }
            Err(error) => StepOutcome::Error(self.shell.redact(&error.message)),
        }
    }

    fn ended_step(&self, tab_id: &str) -> Option<StepOutcome> {
        let s = lock(&self.state);
        if s.tab(tab_id).is_none() {
            return Some(StepOutcome::TabClosed);
        }
        (s.user_control.contains_key(tab_id) || s.takeover.contains_key(tab_id)).then_some(StepOutcome::UserControl)
    }

    /// `run_script`: the script in the sandbox, its steps on the tab, then the final snapshot.
    async fn agent_run_script(self: &Arc<Self>, call: &AgentToolCall, tab_id: &str) -> AppResult<Value> {
        let args = &call.args;
        let me = Arc::downgrade(self);
        let url_tab = tab_id.to_string();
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
        let crashes = self.crashes_of(tab_id);
        let (steps, mut requests) = tokio::sync::mpsc::unbounded_channel::<StepRequest>();
        let mut sandbox = tokio::task::spawn_blocking(move || script::run_script_blocking(options, steps));
        let mut open = true;
        let run = loop {
            tokio::select! {
                request = requests.recv(), if open => match request {
                    Some(request) => {
                        let outcome = self.agent_step(call, tab_id, &request.step, crashes).await;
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
        let crash_kept = run.status == "page_crashed" && self.crash_since(tab_id, crashes) == Some(BROWSER_PAGE_CRASH_KEPT);
        if crash_kept {
            payload["error"] = json!(BROWSER_PAGE_CRASH_KEPT);
        } else if let Some(error) = &run.error {
            payload["error"] = json!(self.shell.redact(error));
        }
        if let Some(dialog) = &run.dialog {
            payload["dialog"] = dialog.clone();
        }
        let mut snapshot_error = None;
        if args.get("finalSnapshot") != Some(&json!(false))
            && !crash_kept
            && !matches!(run.status, "user_control" | "tab_closed" | "dialog")
            && lock(&self.state).tab(tab_id).is_some()
        {
            match self.agent_snapshot(call, tab_id, None).await {
                Ok(snapshot) => payload["snapshot"] = snapshot,
                Err(error) => snapshot_error = Some(self.shell.redact(&error.message)),
            }
        }
        if let Some(error) = &snapshot_error {
            payload["snapshotError"] = json!(error);
        }
        if payload.get("snapshot").is_none() && (run.status != "completed" || snapshot_error.is_some()) {
            let page = lock(&self.state).tab(tab_id).map(|tab| (tab.host_id.clone(), tab.current_url()));
            if let Some((host_id, url)) = page {
                payload["url"] = json!(self.scrub(host_id.as_deref(), &url).await);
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

    /// `beginTakeover(tabId)`: the person takes the tab to sign in or to solve a check. The tab shows in the panel, and
    /// the idle close and the tab limit leave it alone until `end_agent_takeover`.
    pub fn begin_agent_takeover(&self, tab_id: &str) -> AppResult<()> {
        {
            let mut s = lock(&self.state);
            if s.tab(tab_id).is_none() {
                return Err(AppError::text("error.backend.browserTabNotFound", &[]));
            }
            s.takeover.insert(tab_id.to_string(), false);
            s.active = Some(tab_id.to_string());
            s.tab_mut(tab_id).into_iter().for_each(|tab| tab.log.clear());
        }
        self.drop_recording(tab_id);
        self.apply_view();
        self.emit_changed();
        Ok(())
    }

    /// `takeoverSignInArrived(tabId)`.
    pub fn agent_takeover_sign_in_arrived(&self, tab_id: &str) -> bool {
        lock(&self.state).takeover.get(tab_id) == Some(&true)
    }

    /// `endTakeover(tabId, completed)`.
    pub fn end_agent_takeover(&self, tab_id: &str, completed: bool) {
        let host_id = {
            let mut s = lock(&self.state);
            if s.takeover.remove(tab_id).is_none() {
                return;
            }
            s.tab_mut(tab_id).and_then(|tab| {
                tab.log.clear();
                tab.host_id.clone()
            })
        };
        if let Some(host_id) = host_id.filter(|_| completed) {
            let me = self.me.clone();
            self.rt.spawn(async move {
                if let Some(app) = me.upgrade() {
                    let _ = app.hosts.handle("challengeTakeover", json!({ "tabId": host_id })).await;
                }
            });
        }
        self.emit_changed();
    }

    /// `userControlTabFor(params)`: the tab of this call that the person controls now. `open`, `list_tabs` and `status`
    /// name no tab: any tab of the call that the person controls counts.
    pub fn agent_user_control_tab(&self, tool: &str, args: &Value, thread_id: &str, owner_agent_id: Option<&str>) -> Option<String> {
        let named = args.get("tabId").and_then(Value::as_str);
        let any = matches!(tool, "open" | "list_tabs" | "status");
        let held: Vec<(String, TabOwner)> = {
            let s = lock(&self.state);
            let held = s.tabs.iter().filter(|tab| s.user_control.contains_key(&tab.id) && (any || named == Some(tab.id.as_str())));
            held.map(|tab| (tab.id.clone(), TabOwner::of(tab))).collect()
        };
        let chats = self.chats(thread_id, owner_agent_id);
        held.into_iter().find(|(_, owner)| chats.may_use(owner)).map(|(id, _)| id)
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

