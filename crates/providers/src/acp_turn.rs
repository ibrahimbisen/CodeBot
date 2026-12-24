//! ACP `session/update` to Codex-style facade events: the turn state machine of
//! `src/backend/acp-client.ts` (`#sessionUpdate`, `#applyTurnUpdate`, `#completeMessage`,
//! `#completeTurn`) for one turn, without any I/O. Feed it the updates and the prompt answer; it
//! returns the notifications the TS client would emit, in order.
//! Conformance: `tests/acp_updates.rs` against `tests/fixtures/acp-updates.cases.json`
//! (recorded from the TS client with a scripted agent, `tests/ts/record-acp-updates.ts`).
//!
//! Subagent cards (`#foldSubagentTool`, `endSubagentTurn`) go through the client's [`SubagentHook`].
//! The caller does steering, the watch of background tasks and the end of the agent process. Not here: sdk harness
//! flavors (Antigravity), wake and echo turns, media tools and approved edit sweeps.

use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

use crate::acp_config::{EFFORT_CATEGORIES, js_trim, session_settings_snapshot};
use crate::acp_failure::{acp_failure_cause, failure_text};
use crate::acp_flavor::{
    Flavor, FlavorError, ReplyEvent, RequestError, RetryNotice, empty_answer_failure, flavor_flag, flavor_regex, flavor_value,
    model_retry_text, prompt_usage, retry_update, text, turn_failure,
};
use crate::acp_slash::decode_acp_available_commands;
use crate::acp_subagents::{SubagentHook, ToolCall};

/// A facade notification (`method` + `params`) for the app.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub method: String,
    pub params: Value,
}

fn note(method: &str, params: Value) -> Notification {
    Notification { method: method.into(), params }
}

/// Why a turn failed: a JSON-RPC error, or text (a stop reason such as `refusal`, or a message).
#[derive(Debug, Clone, PartialEq)]
pub enum TurnError {
    Request(RequestError),
    Text(String),
}

impl TurnError {
    fn as_flavor_error(&self) -> FlavorError<'_> {
        match self {
            TurnError::Request(e) => FlavorError::Request(e),
            TurnError::Text(t) if t == "refusal" => FlavorError::Refusal,
            TurnError::Text(t) => FlavorError::Other(t),
        }
    }
}

/// What the turn knows about a tool call (see [`TurnMapper::tool_facts`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolFacts {
    pub kind: Option<String>,
    pub title: Option<String>,
    pub locations: Option<Value>,
    pub raw_input: Option<Value>,
}

/// Inputs of one turn.
#[derive(Debug, Clone)]
pub struct TurnOptions {
    pub thread_id: String,
    pub turn_id: String,
    pub flavor: Flavor,
    /// Provider name the user sees in messages.
    pub label: String,
    /// The session's config options (for the settings snapshot).
    pub config_options: Vec<Value>,
    /// Context tokens in use after the last usage update of the thread (to detect compaction).
    pub context_used: Option<f64>,
    /// A turn the agent started on its own: an empty answer is fine.
    pub answer_optional: bool,
}

const STATE_UPDATES: [&str; 4] = ["available_commands_update", "current_mode_update", "session_info_update", "user_message_chunk"];
const COMPACTION_RATIO: f64 = 0.6;
const REPEATED_TOOL_FAILURES: u32 = 5;

/// Who tries again now (`turn.retrying`): the agent asks its own server, or the server of the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retrying {
    Agent,
    Model,
}

fn harness_error_chunk() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    CELL.get_or_init(|| Regex::new(r"^\s*API Error: [^\n]*The response above may be incomplete\.\s*$").expect("regex"))
}

fn num(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 { json!(value as i64) } else { json!(value) }
}

fn non_null(value: Option<&Value>) -> Option<&Value> {
    value.filter(|v| !v.is_null())
}

/// The state of one ACP turn.
pub struct TurnMapper {
    options: TurnOptions,
    text: String,
    thought: String,
    thought_started: bool,
    item_id: String,
    thought_item_id: String,
    messages: Vec<Value>,
    tool_names: Vec<(String, String)>,
    tool_kinds: Vec<(String, String)>,
    tool_items: Vec<(String, Map<String, Value>)>,
    tool_locations: Vec<(String, Value)>,
    received_output: bool,
    reasoned: bool,
    showed_plan_or_compaction: bool,
    answered: bool,
    interrupted_answer: Option<String>,
    provider_error: Option<String>,
    failure_cause: Option<&'static str>,
    sign_in_lost: bool,
    text_message_id: Option<String>,
    message_chunks: u32,
    last_chunk_at: Option<usize>,
    reported_cost: Option<f64>,
    repeated_failure: Option<(String, u32)>,
    tool_loop: bool,
    completing: bool,
    stopped: bool,
    text_message_start: usize,
    unprompted: bool,
    abandoned: bool,
    subagents: Option<SubagentHook>,
    usage_taken: bool,
    opencode: Option<crate::acp_opencode::OpenCodeTurnFacts>,
    opencode_account: Option<crate::opencode_usage::OpenCodeAccount>,
    diagnostics: Vec<String>,
    retrying: Option<Retrying>,
    /// Texts that the agent announced as events and also sends as normal answers (`eventReplies`), with the failure.
    event_replies: Vec<(String, Option<String>)>,
    event_retries: i64,
    /// A failure that the agent sent as an answer: it is one only when the turn ends after it (`replyFailure`).
    reply_failure: Option<(String, String)>,
}

impl TurnMapper {
    pub fn new(options: TurnOptions) -> Self {
        let turn = options.turn_id.clone();
        Self {
            item_id: format!("{turn}:assistant"),
            thought_item_id: format!("{turn}:thought"),
            options,
            text: String::new(),
            thought: String::new(),
            thought_started: false,
            messages: Vec::new(),
            tool_names: Vec::new(),
            tool_kinds: Vec::new(),
            tool_items: Vec::new(),
            tool_locations: Vec::new(),
            received_output: false,
            reasoned: false,
            showed_plan_or_compaction: false,
            answered: false,
            interrupted_answer: None,
            provider_error: None,
            failure_cause: None,
            sign_in_lost: false,
            text_message_id: None,
            message_chunks: 0,
            last_chunk_at: None,
            reported_cost: None,
            repeated_failure: None,
            tool_loop: false,
            completing: false,
            stopped: false,
            text_message_start: 0,
            unprompted: false,
            abandoned: false,
            subagents: None,
            usage_taken: false,
            opencode: None,
            opencode_account: None,
            diagnostics: Vec::new(),
            retrying: None,
            event_replies: Vec::new(),
            event_retries: 0,
            reply_failure: None,
        }
    }

    /// The subagent cards of the client (flavors with `subagentTools` or `childSessionUpdates`).
    pub fn with_subagents(mut self, hook: Option<SubagentHook>) -> Self {
        self.subagents = hook;
        self
    }

    pub fn new_unprompted(options: TurnOptions) -> Self {
        Self { unprompted: true, ..Self::new(options) }
    }

    /// Context tokens after the last usage update, to carry to the next turn of the thread.
    pub fn context_used(&self) -> Option<f64> {
        self.options.context_used
    }

    /// The session config options as the agent last sent them.
    pub fn config_options(&self) -> &[Value] {
        &self.options.config_options
    }

    /// The user stopped the turn (an interrupt was sent).
    pub fn mark_stopped(&mut self) {
        self.stopped = true;
    }

    pub fn take_tool_loop(&mut self) -> bool {
        std::mem::take(&mut self.tool_loop)
    }

    pub fn mark_answered(&mut self) {
        self.answered = true;
    }

    /// True when the agent cancelled before it showed anything: the caller sends the prompt again.
    pub fn cancelled_unstarted(&self, response: &Value) -> bool {
        response.get("stopReason").and_then(Value::as_str) == Some("cancelled")
            && !self.stopped
            && !self.answered
            && self.failure_cause.is_none()
    }

    fn thread(&self) -> &str {
        &self.options.thread_id
    }

    fn turn(&self) -> &str {
        &self.options.turn_id
    }

    fn categories(&self) -> Vec<String> {
        match flavor_value(self.options.flavor, "effortCategories").as_array() {
            Some(list) => list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            None => EFFORT_CATEGORIES.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn settings_event(&self) -> Notification {
        let categories = self.categories();
        let refs: Vec<&str> = categories.iter().map(String::as_str).collect();
        let mut params = session_settings_snapshot(&self.options.config_options, &refs);
        params["threadId"] = json!(self.thread());
        note("codebot/sessionSettings/updated", params)
    }

    pub fn start(&self) -> Vec<Notification> {
        if self.unprompted {
            return vec![note(
                "turn/started",
                json!({"threadId": self.thread(), "turn": {"id": self.turn(), "status": "inProgress"}, "unprompted": true}),
            )];
        }
        vec![
            self.settings_event(),
            note("turn/started", json!({"threadId": self.thread(), "turn": {"id": self.turn(), "status": "inProgress"}})),
        ]
    }

    /// One `session/update` of this turn's session.
    pub fn update(&mut self, update: &Value) -> Vec<Notification> {
        let mut out = Vec::new();
        let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
        if kind == "available_commands_update" {
            let commands = decode_acp_available_commands(&crate::acp_slash::sdk_available_commands(update.get("availableCommands").unwrap_or(&Value::Null)));
            out.push(note(
                "codebot/slashCommands/updated",
                json!({
                    "threadId": self.thread(),
                    "engineVersion": null,
                    "commands": commands,
                    "flags": false,
                    "plugins": [],
                    "hostPlugins": {"project": false, "user": false},
                }),
            ));
        }
        match kind {
            "config_option_update" => {
                self.options.config_options = update.get("configOptions").and_then(Value::as_array).cloned().unwrap_or_default();
                out.push(self.settings_event());
                return out;
            }
            "usage_update" => {
                self.usage_update(update, &mut out);
                return out;
            }
            "compaction_update" => {
                if update.get("status").and_then(Value::as_str) == Some("completed") {
                    self.compacted(&mut out);
                }
                return out;
            }
            _ => {}
        }
        if self.completing || self.takes_event_reply(update, kind, &mut out) {
            return out;
        }
        if !self.stopped
            && let Some((attempt, cause)) = retry_update(self.options.flavor, update)
        {
            self.retrying = Some(Retrying::Model);
            out.push(self.progress(model_retry_text(cause, &self.options.label, attempt)));
        }
        if !STATE_UPDATES.contains(&kind)
            && let Some(retrying) = self.retrying.take()
        {
            out.push(self.progress(match retrying {
                Retrying::Agent => text::with_provider(text::RETRY_RECOVERED, &self.options.label),
                Retrying::Model => text::MODEL_RETRY_RECOVERED.into(),
            }));
        }
        self.apply_turn_update(update, kind, &mut out);
        out
    }

    /// `#emitTurnProgress`: a short note about the running turn.
    fn progress(&self, detail: String) -> Notification {
        note("codebot/turn-progress", json!({"threadId": self.thread(), "turnId": self.turn(), "detail": detail}))
    }

    /// Grok `retryNotice`: the agent asks its server again.
    pub fn retry_noticed(&mut self, notice: &RetryNotice) -> Vec<Notification> {
        if self.completing || self.stopped {
            return Vec::new();
        }
        self.retrying = Some(Retrying::Agent);
        vec![self.progress(notice.text(&self.options.label))]
    }

    /// Copilot `replyEvent`: the agent sends this text next as if it was its answer.
    pub fn expect_event_reply(&mut self, event: ReplyEvent) {
        if !self.completing && !self.stopped {
            self.event_replies.push((event.reply, event.failure));
        }
    }

    /// `#isEventReply`: an answer text that is only the agent's note about a retry or a failure is not shown as an answer.
    /// A failure is shown after all when the agent goes on.
    fn takes_event_reply(&mut self, update: &Value, kind: &str, out: &mut Vec<Notification>) -> bool {
        if !STATE_UPDATES.contains(&kind)
            && let Some((reply, failure)) = self.reply_failure.take()
        {
            if self.provider_error.as_deref() == Some(failure.as_str()) {
                self.provider_error = None;
            }
            let chunk = json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}});
            self.apply_turn_update(&chunk, "agent_message_chunk", out);
        }
        let shown = (kind == "agent_message_chunk")
            .then(|| update.get("content"))
            .flatten()
            .filter(|content| content.get("type").and_then(Value::as_str) == Some("text"))
            .and_then(|content| content.get("text"))
            .and_then(Value::as_str);
        let Some(at) = shown.and_then(|shown| self.event_replies.iter().position(|(reply, _)| reply == shown)) else { return false };
        let (reply, failure) = self.event_replies.remove(at);
        let Some(failure) = failure else {
            self.retrying = Some(Retrying::Model);
            self.event_retries += 1;
            out.push(self.progress(model_retry_text("serverError", &self.options.label, self.event_retries)));
            return true;
        };
        self.received_output = true;
        self.provider_error.get_or_insert_with(|| failure.clone());
        self.reply_failure = Some((reply, failure));
        true
    }

    fn compacted(&mut self, out: &mut Vec<Notification>) {
        if !self.completing {
            self.answered = true;
            self.showed_plan_or_compaction = true;
        }
        out.push(note("codebot/context-compaction", json!({"threadId": self.thread(), "status": "completed"})));
    }

    fn usage_update(&mut self, update: &Value, out: &mut Vec<Notification>) {
        let used = update.get("used").and_then(Value::as_f64);
        let size = update.get("size").and_then(Value::as_f64);
        if let (Some(used), Some(known)) = (used, self.options.context_used)
            && used < known * COMPACTION_RATIO
        {
            self.compacted(out);
        }
        if let Some(used) = used {
            self.options.context_used = Some(used);
        }
        if !self.completing
            && let Some(cost) = update.get("cost").filter(|c| c.is_object())
            && cost.get("currency").and_then(Value::as_str) == Some("USD")
            && let Some(amount) = cost.get("amount").and_then(Value::as_f64)
            && amount >= 0.0
        {
            self.reported_cost = Some(amount);
        }
        if let (Some(used), Some(size)) = (used, size)
            && used >= 0.0
            && size > 0.0
        {
            out.push(note(
                "thread/tokenUsage/updated",
                json!({"threadId": self.thread(), "tokenUsage": {"last": {"totalTokens": num(used)}, "modelContextWindow": num(size)}}),
            ));
        }
    }

    fn apply_turn_update(&mut self, update: &Value, kind: &str, out: &mut Vec<Notification>) {
        let flavor = self.options.flavor;
        if !STATE_UPDATES.contains(&kind) {
            self.answered = true;
        }
        let content_text = (kind == "agent_message_chunk")
            .then(|| update.get("content"))
            .flatten()
            .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
            .map(|c| c.get("text").and_then(Value::as_str).unwrap_or(""));
        if let Some(chunk) = content_text {
            if flavor_regex(flavor, "noiseChunk").is_some_and(|re| re.is_match(chunk)) {
                return;
            }
            let label = self.options.label.clone();
            if flavor_regex(flavor, "signInLostChunk").is_some_and(|re| re.is_match(chunk)) {
                self.received_output = true;
                self.sign_in_lost = true;
                self.failure_cause = Some("authentication");
                self.provider_error = Some(text::with_provider(text::ACP_SIGN_IN_LOST, &label));
                return;
            }
            if flavor_regex(flavor, "planUsedUpChunk").is_some_and(|re| re.is_match(chunk)) {
                self.received_output = true;
                self.failure_cause = Some("usage_limit");
                self.provider_error = Some(text::with_provider(text::ACP_PLAN_USED_UP, &label));
                return;
            }
            if flavor_regex(flavor, "connectionLostChunk").is_some_and(|re| re.is_match(chunk)) {
                self.received_output = true;
                self.failure_cause = Some("network");
                self.provider_error = Some(text::with_provider(text::ACP_SERVER_LOST, &label));
                return;
            }
            if harness_error_chunk().is_match(chunk) {
                let error = js_trim(chunk).to_string();
                self.received_output = true;
                let kept = if js_trim(&self.text).is_empty() { self.interrupted_answer.clone() } else { Some(js_trim(&self.text).to_string()) };
                let joined: Vec<String> = [kept, Some(error.clone())].into_iter().flatten().filter(|s| !s.is_empty()).collect();
                self.interrupted_answer = Some(joined.join("\n\n"));
                self.complete_thought(out);
                self.complete_message("commentary", false, out);
                self.append_thought(&error, out);
                self.complete_thought(out);
                return;
            }
            self.message_chunk(update, chunk, out);
            return;
        }
        match kind {
            "agent_thought_chunk" => {
                let content = update.get("content");
                if content.and_then(|c| c.get("type")).and_then(Value::as_str) == Some("text") {
                    let chunk = content.and_then(|c| c.get("text")).and_then(Value::as_str).unwrap_or("");
                    if !js_trim(chunk).is_empty() {
                        self.reasoned = true;
                    }
                    self.append_thought(chunk, out);
                }
            }
            "tool_call" | "tool_call_update" => self.tool_update(update, kind, out),
            "plan" => {
                self.showed_plan_or_compaction = true;
                let steps: Vec<Value> = update
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(|entry| {
                                let step = entry.get("content").and_then(Value::as_str)?;
                                let status = match entry.get("status").and_then(Value::as_str) {
                                    Some("completed") => "completed",
                                    Some("inProgress" | "in_progress") => "inProgress",
                                    _ => "pending",
                                };
                                Some(json!({"step": step, "status": status}))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(note(
                    "turn/plan/updated",
                    json!({"threadId": self.thread(), "turnId": self.turn(), "explanation": null, "plan": steps}),
                ));
            }
            _ => {}
        }
    }

    fn message_chunk(&mut self, update: &Value, chunk: &str, out: &mut Vec<Notification>) {
        let flavor = self.options.flavor;
        if self.failure_cause == Some("network") && !js_trim(chunk).is_empty() {
            self.failure_cause = None;
            self.provider_error = None;
        }
        if !chunk.is_empty() {
            self.complete_thought(out);
        }
        let message_id = update.get("messageId").and_then(Value::as_str).filter(|m| !m.is_empty()).map(str::to_string);
        let mut body = chunk.to_string();
        if !flavor_flag(flavor, "messagePerId").is_null()
            && !body.is_empty()
            && let (Some(id), Some(held)) = (&message_id, &self.text_message_id)
            && id != held
            && !self.text.is_empty()
        {
            let gap = if self.text.ends_with("\n\n") {
                ""
            } else if self.text.ends_with('\n') {
                "\n"
            } else {
                "\n\n"
            };
            body = format!("{gap}{body}");
            self.text_message_start = self.text.len() + gap.len();
        }
        if !flavor_flag(flavor, "resendsAnswer").is_null() && !body.is_empty() {
            let same = !self.text.is_empty() && message_id.is_some() && message_id == self.text_message_id;
            self.message_chunks = if same { self.message_chunks + 1 } else { 1 };
            self.last_chunk_at = (self.message_chunks > 2).then_some(self.text.len());
        }
        if let Some(id) = &message_id
            && (!body.is_empty() || self.text_message_id.is_none())
        {
            self.text_message_id = Some(id.clone());
        }
        if !js_trim(chunk).is_empty() {
            self.received_output = true;
            self.interrupted_answer = None;
        }
        if !flavor_flag(flavor, "streamAnswerBeforePromptReturns").is_null() && !body.is_empty() {
            if self.text.is_empty() {
                out.push(note(
                    "item/started",
                    json!({"threadId": self.thread(), "turnId": self.turn(), "item": {"id": self.item_id, "type": "agentMessage", "phase": "final_answer"}}),
                ));
            }
            out.push(note(
                "item/agentMessage/delta",
                json!({"threadId": self.thread(), "turnId": self.turn(), "itemId": self.item_id, "delta": body}),
            ));
        }
        self.text.push_str(&body);
    }

    fn append_thought(&mut self, chunk: &str, out: &mut Vec<Notification>) {
        if flavor_flag(self.options.flavor, "thoughtsInsideAnswer").is_null() {
            self.complete_message("commentary", false, out);
        }
        if !self.thought_started {
            self.thought_started = true;
            out.push(note(
                "item/started",
                json!({"threadId": self.thread(), "turnId": self.turn(), "item": {"id": self.thought_item_id, "type": "agentMessage", "phase": "commentary"}}),
            ));
        }
        self.thought.push_str(chunk);
        out.push(note(
            "item/agentMessage/delta",
            json!({"threadId": self.thread(), "turnId": self.turn(), "itemId": self.thought_item_id, "delta": chunk}),
        ));
    }

    fn complete_thought(&mut self, out: &mut Vec<Notification>) {
        if !self.thought_started {
            return;
        }
        let item = json!({"id": self.thought_item_id, "type": "agentMessage", "phase": "commentary", "text": self.thought});
        self.messages.push(item.clone());
        out.push(note("item/completed", json!({"threadId": self.thread(), "turnId": self.turn(), "item": item})));
        self.thought.clear();
        self.thought_started = false;
        self.thought_item_id = format!("{}:thought:{}", self.turn(), self.messages.len());
    }

    fn complete_message(&mut self, phase: &str, failure_report: bool, out: &mut Vec<Notification>) {
        if phase == "final_answer" {
            if js_trim(&self.text).is_empty()
                && let Some(kept) = self.interrupted_answer.take().filter(|s| !s.is_empty())
            {
                self.text = kept;
            }
            self.interrupted_answer = None;
        }
        if self.text.is_empty() {
            return;
        }
        let mut item = json!({"id": self.item_id, "type": "agentMessage", "phase": phase, "text": self.text});
        if failure_report {
            item["failureReport"] = json!(true);
        }
        self.messages.push(item.clone());
        out.push(note("item/completed", json!({"threadId": self.thread(), "turnId": self.turn(), "item": item})));
        self.end_message();
    }

    fn end_message(&mut self) {
        self.text.clear();
        self.text_message_id = None;
        self.text_message_start = 0;
        self.message_chunks = 0;
        self.last_chunk_at = None;
        self.item_id = format!("{}:assistant:{}", self.turn(), self.messages.len());
    }

    fn drop_streamed_copy(&mut self) {
        let Some(at) = self.last_chunk_at.take() else { return };
        let streamed = js_trim(&self.text[..at]).to_string();
        let last = self.text[at..].to_string();
        if !streamed.is_empty() && last.contains(&streamed) {
            self.text = last;
        }
    }

    fn remembered(list: &[(String, String)], id: &str) -> Option<String> {
        list.iter().find(|(k, _)| k == id).map(|(_, v)| v.clone())
    }

    fn remember(list: &mut Vec<(String, String)>, id: &str, value: &str) {
        match list.iter_mut().find(|(k, _)| k == id) {
            Some(entry) => entry.1 = value.to_string(),
            None => list.push((id.to_string(), value.to_string())),
        }
    }

    fn tool_update(&mut self, update: &Value, kind: &str, out: &mut Vec<Notification>) {
        self.received_output = true;
        if kind == "tool_call" {
            self.complete_thought(out);
            self.complete_message("commentary", false, out);
        }
        let id = update.get("toolCallId").and_then(Value::as_str).unwrap_or("").to_string();
        let name = non_null(update.get("name"))
            .or_else(|| non_null(update.get("title")))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| Self::remembered(&self.tool_names, &id))
            .unwrap_or_else(|| "tool".into());
        Self::remember(&mut self.tool_names, &id, &name);
        let tool_kind = non_null(update.get("kind"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| Self::remembered(&self.tool_kinds, &id))
            .unwrap_or_else(|| "other".into());
        Self::remember(&mut self.tool_kinds, &id, &tool_kind);
        let prior = self.tool_items.iter().find(|(k, _)| *k == id).map(|(_, v)| v.clone());
        let reported = non_null(update.get("status")).and_then(Value::as_str).map(str::to_string);
        let status = reported.clone().or_else(|| prior.as_ref().and_then(|p| p.get("status")).and_then(Value::as_str).map(str::to_string));
        let mut item = prior.clone().unwrap_or_default();
        item.insert("id".into(), json!(id));
        item.insert("type".into(), json!("toolCall"));
        item.insert("name".into(), json!(name));
        item.insert("toolKind".into(), json!(tool_kind));
        if let Some(status) = &status {
            item.insert("status".into(), json!(status));
        }
        let prior_value = |key: &str| prior.as_ref().and_then(|p| p.get(key)).cloned();
        match non_null(update.get("rawInput")).cloned().or_else(|| prior_value("arguments")) {
            Some(v) => item.insert("arguments".into(), v),
            None => item.remove("arguments"),
        };
        match non_null(update.get("rawOutput")).cloned().or_else(|| prior_value("result")) {
            Some(v) => item.insert("result".into(), v),
            None => item.remove("result"),
        };
        let content = non_null(update.get("content"));
        if reported.as_deref() == Some("failed")
            && let Some(content) = content
        {
            item.insert("error".into(), content.clone());
        }
        if let Some(locations) = update.get("locations").and_then(Value::as_array).filter(|l| !l.is_empty()) {
            match self.tool_locations.iter_mut().find(|(k, _)| *k == id) {
                Some(entry) => entry.1 = json!(locations),
                None => self.tool_locations.push((id.clone(), json!(locations))),
            }
        }
        match self.tool_items.iter_mut().find(|(k, _)| *k == id) {
            Some(entry) => entry.1 = item.clone(),
            None => self.tool_items.push((id.clone(), item.clone())),
        }
        if let Some(hook) = &self.subagents {
            let call = ToolCall {
                id: &id,
                name: item.get("name").and_then(Value::as_str).unwrap_or(""),
                status: item.get("status").and_then(Value::as_str),
                raw_input: item.get("arguments"),
                raw_output: item.get("result"),
                content: update.get("content"),
            };
            out.extend(hook.fold_tool(self.thread(), self.turn(), &call));
        }
        let done = matches!(reported.as_deref(), Some("completed" | "failed"));
        let mut params = Map::new();
        params.insert("threadId".into(), json!(self.thread()));
        params.insert("turnId".into(), json!(self.turn()));
        if let Some(locations) = update.get("locations").and_then(Value::as_array) {
            let paths: Vec<Value> = locations.iter().map(|l| l.get("path").cloned().unwrap_or(Value::Null)).collect();
            params.insert("filePaths".into(), Value::Array(paths));
        }
        let has_diff = content
            .and_then(Value::as_array)
            .is_some_and(|entries| entries.iter().any(|e| e.get("type").and_then(Value::as_str) == Some("diff")));
        let mut shown = Value::Object(item.clone());
        if has_diff {
            shown["detailContent"] = content.cloned().unwrap_or(Value::Null);
        }
        params.insert("item".into(), shown);
        out.push(note(if done { "item/completed" } else { "item/started" }, Value::Object(params)));
        if done {
            self.messages.push(Value::Object(item.clone()));
            self.tool_items.retain(|(k, _)| *k != id);
            self.tool_locations.retain(|(k, _)| *k != id);
            self.count_repeated_failure(if reported.as_deref() == Some("failed") { Some(&item) } else { None });
        }
    }

    fn count_repeated_failure(&mut self, failed: Option<&Map<String, Value>>) {
        if self.unprompted {
            return;
        }
        let Some(item) = failed else {
            self.repeated_failure = None;
            return;
        };
        let get = |key: &str| item.get(key).cloned().unwrap_or(Value::Null);
        let failure = if item.get("error").is_some_and(|e| !e.is_null()) { get("error") } else { get("result") };
        let key = json!([get("name"), get("arguments"), failure]).to_string();
        let count = match &self.repeated_failure {
            Some((held, count)) if *held == key => count + 1,
            _ => 1,
        };
        self.repeated_failure = Some((key, count));
        if count == REPEATED_TOOL_FAILURES && !self.stopped {
            self.tool_loop = true;
            self.failure_cause = Some("turn_limit");
        }
    }

    /// Usage of one prompt answer as a `codebot/usage` event (a steered turn reports each prompt).
    pub fn prompt_usage_notes(&self, response: &Value) -> Vec<Notification> {
        let mut out = Vec::new();
        self.report_prompt_usage(response, &mut out);
        out
    }

    /// Whether the agent showed any sign of work in this turn (`markAnswered` in TS).
    pub fn answered(&self) -> bool {
        self.answered
    }

    /// Number of tool calls still open.
    pub fn open_tool_count(&self) -> usize {
        self.tool_items.len()
    }

    pub fn finish_abandoned(&mut self, status: &str, error: Option<String>, cause: Option<&'static str>) -> Vec<Notification> {
        let mut out = Vec::new();
        if self.completing {
            return out;
        }
        if cause.is_some() {
            self.failure_cause = cause;
        }
        self.abandoned = true;
        self.complete_turn(status, error.map(TurnError::Text), &mut out);
        out
    }

    pub fn finish_failed(&mut self, message: String, cause: &'static str) -> Vec<Notification> {
        let mut out = Vec::new();
        if self.completing {
            return out;
        }
        self.failure_cause = Some(cause);
        self.complete_turn("failed", Some(TurnError::Text(message)), &mut out);
        out
    }

    pub fn answer_optional(&self) -> bool {
        self.options.answer_optional
    }

    fn report_prompt_usage(&self, response: &Value, out: &mut Vec<Notification>) {
        let usage = if self.options.flavor == Flavor::Grok {
            prompt_usage(self.options.flavor, response)
        } else {
            non_null(response.get("usage")).cloned()
        };
        let Some(usage) = usage else { return };
        let mut params = json!({
            "threadId": self.thread(),
            "turnId": self.turn(),
            "promptId": uuid::Uuid::new_v4().to_string(),
            "usage": usage,
        });
        if let Some(cost) = self.reported_cost {
            params["cost"] = num(cost);
        }
        out.push(note("codebot/usage", params));
    }

    /// The prompt returned `response` (`stopReason`, `usage`, ...): report usage and end the turn.
    pub fn finish_response(&mut self, response: &Value) -> Vec<Notification> {
        let mut out = Vec::new();
        if self.completing {
            return out;
        }
        if !self.usage_taken {
            self.report_prompt_usage(response, &mut out);
        }
        let stop = response.get("stopReason").and_then(Value::as_str).unwrap_or("").to_string();
        if stop == "end_turn" && !self.received_output && !self.options.answer_optional && !self.stopped {
            let failure = empty_answer_failure(
                self.options.flavor,
                self.reasoned,
                self.answered,
                self.showed_plan_or_compaction,
                &self.options.label,
            );
            if let Some(message) = failure {
                self.failure_cause = Some("empty_answer");
                self.complete_turn("failed", Some(TurnError::Text(message)), &mut out);
                return out;
            }
        }
        if self.provider_error.is_none()
            && !self.stopped
            && !self.options.answer_optional
            && stop == "end_turn"
            && self.options.flavor == Flavor::OpenCode
            && let Some(message) = crate::acp_opencode::text_tool_call_failure(&self.text)
        {
            self.failure_cause = Some("empty_answer");
            self.provider_error = Some(message.into());
        }
        let status = if self.stopped || stop == "cancelled" {
            "interrupted"
        } else if stop == "end_turn" {
            if self.provider_error.is_some() { "failed" } else { "completed" }
        } else {
            "failed"
        };
        let error = (status == "failed").then(|| TurnError::Text(self.provider_error.clone().unwrap_or(stop)));
        self.complete_turn(status, error, &mut out);
        out
    }

    /// The OpenCode facts `turnFailure` reads at the end of the turn (model, custom endpoint, saved keys). With
    /// `account`, the key checks are read from OpenCode's files when the turn fails (as the TS driver does).
    pub fn set_opencode_facts(
        &mut self,
        facts: crate::acp_opencode::OpenCodeTurnFacts,
        account: Option<crate::opencode_usage::OpenCodeAccount>,
    ) {
        self.opencode = Some(facts);
        self.opencode_account = account;
    }

    /// The diagnostics the flavor wrote while it ended the turn (the client's `diagnostic` event; not yet redacted).
    pub fn take_diagnostics(&mut self) -> Vec<String> {
        std::mem::take(&mut self.diagnostics)
    }

    /// `emptyAnswerFailure`: the text the turn fails with when the agent ended it with no answer.
    pub fn empty_answer_failure(&self, response: &Value) -> Option<String> {
        let stop = response.get("stopReason").and_then(Value::as_str).unwrap_or("");
        if stop != "end_turn" || self.received_output || self.options.answer_optional || self.stopped {
            return None;
        }
        empty_answer_failure(self.options.flavor, self.reasoned, self.answered, self.showed_plan_or_compaction, &self.options.label)
    }

    /// `#reportPromptUsage` before the turn ends; [`Self::finish_response`] then does not report it again.
    pub fn take_prompt_usage(&mut self, response: &Value) -> Vec<Notification> {
        let mut out = Vec::new();
        if !self.usage_taken && !self.completing {
            self.usage_taken = true;
            self.report_prompt_usage(response, &mut out);
        }
        out
    }

    /// The agent ended the turn with no answer (`emptyAnswerFailure` decided before a sign-in check).
    pub fn finish_empty_answer(&mut self, message: String) -> Vec<Notification> {
        let mut out = Vec::new();
        if !self.completing {
            self.failure_cause = Some("empty_answer");
            self.complete_turn("failed", Some(TurnError::Text(message)), &mut out);
        }
        out
    }

    /// The agent's server refused the saved sign-in (`savedSignInCheck`): the turn fails with the sign-in text.
    pub fn finish_signed_out(&mut self, message: String) -> Vec<Notification> {
        let mut out = Vec::new();
        if !self.completing {
            self.failure_cause = Some("authentication");
            self.complete_turn("failed", Some(TurnError::Text(message)), &mut out);
        }
        out
    }

    /// The prompt request itself failed with `error`.
    pub fn finish_error(&mut self, error: RequestError) -> Vec<Notification> {
        let mut out = Vec::new();
        if self.completing {
            return out;
        }
        if !self.stopped
            && flavor_regex(self.options.flavor, "emptyAnswerError")
                .is_some_and(|re| re.is_match(&failure_text(&FlavorError::Request(&error))))
        {
            if self.options.answer_optional {
                self.complete_turn("completed", None, &mut out);
            } else {
                self.failure_cause = Some("empty_answer");
                let message = text::with_provider(text::ACP_NO_ANSWER, &self.options.label);
                self.complete_turn("failed", Some(TurnError::Text(message)), &mut out);
            }
            return out;
        }
        if self.stopped {
            self.complete_turn("interrupted", None, &mut out);
        } else {
            self.complete_turn("failed", Some(TurnError::Request(error)), &mut out);
        }
        out
    }

    /// The prompt failed without an ACP error (the process ended, the request timed out).
    pub fn finish_failure(&mut self, message: &str) -> Vec<Notification> {
        let mut out = Vec::new();
        if self.completing {
            return out;
        }
        if self.stopped {
            self.complete_turn("interrupted", None, &mut out);
        } else {
            self.complete_turn("failed", Some(TurnError::Text(message.to_string())), &mut out);
        }
        out
    }

    fn complete_turn(&mut self, status: &str, error: Option<TurnError>, out: &mut Vec<Notification>) {
        if self.completing {
            return;
        }
        self.completing = true;
        self.complete_thought(out);
        let interrupted = self.abandoned && status != "completed";
        for (_, mut item) in std::mem::take(&mut self.tool_items) {
            if interrupted {
                item.insert("status".into(), json!(if status == "failed" { "failed" } else { "interrupted" }));
                self.messages.push(Value::Object(item.clone()));
                out.push(note("item/completed", json!({"threadId": self.thread(), "turnId": self.turn(), "item": item})));
            } else {
                self.messages.push(Value::Object(item));
            }
        }
        self.tool_locations.clear();
        if let Some(hook) = &self.subagents {
            out.extend(hook.end_turn(self.turn()));
        }
        self.drop_streamed_copy();
        let answer = self.text.clone();
        let failure_report = status == "failed"
            && flavor_regex(self.options.flavor, "failureReport").is_some_and(|re| re.is_match(&answer));
        self.complete_message("final_answer", failure_report, out);
        if status == "failed"
            && let Some(error) = error
        {
            let flavor_error = error.as_flavor_error();
            let detail = failure_text(&flavor_error);
            let shown = if self.options.flavor == Flavor::OpenCode {
                let mut facts = self.opencode.clone().unwrap_or_default();
                if let Some(account) = &self.opencode_account {
                    account.fill_turn_facts(&mut facts, self.thread());
                }
                let (shown, notes) = if facts.remote {
                    crate::acp_opencode::remote_turn_failure(&flavor_error, &detail, &|text| text.to_string(), &facts)
                } else {
                    crate::acp_opencode::turn_failure(&flavor_error, &detail, &|text| text.to_string(), &facts)
                };
                for note in notes {
                    if let crate::acp_opencode::FailureNote::Diagnostic(text) = note {
                        self.diagnostics.push(text);
                    }
                }
                shown
            } else {
                turn_failure(self.options.flavor, &flavor_error, &detail, &self.options.label).unwrap_or(detail)
            };
            let cause = self
                .failure_cause
                .unwrap_or_else(|| acp_failure_cause(&flavor_error, self.options.flavor, &shown, &answer));
            out.push(note(
                "error",
                json!({"threadId": self.thread(), "turnId": self.turn(), "message": shown, "causeCode": cause}),
            ));
        }
        out.push(note("turn/completed", json!({"threadId": self.thread(), "turn": {"id": self.turn(), "status": status}})));
    }

    /// Tool facts a permission request may lack: kind, title, locations and input of an open tool call.
    pub fn tool_facts(&self, tool_call_id: &str) -> ToolFacts {
        ToolFacts {
            kind: Self::remembered(&self.tool_kinds, tool_call_id),
            title: Self::remembered(&self.tool_names, tool_call_id),
            locations: self.tool_locations.iter().find(|(k, _)| k == tool_call_id).map(|(_, v)| v.clone()),
            raw_input: self
                .tool_items
                .iter()
                .find(|(k, _)| k == tool_call_id)
                .and_then(|(_, item)| item.get("arguments").cloned()),
        }
    }

    /// The turn id.
    pub fn turn_id(&self) -> &str {
        &self.options.turn_id
    }

    /// True once the turn is ending (permission requests are then cancelled).
    pub fn is_completing(&self) -> bool {
        self.completing
    }

    /// Whether the user stopped this turn.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Items the turn produced so far (for history persistence).
    pub fn items(&self) -> &[Value] {
        &self.messages
    }

    /// Whether the agent's sign-in was lost in this turn (the caller ends the agent process).
    pub fn sign_in_lost(&self) -> bool {
        self.sign_in_lost
    }

    pub fn is_unprompted(&self) -> bool {
        self.unprompted
    }

    pub fn abandon(&mut self) {
        self.abandoned = true;
    }

    pub fn finish_unprompted(&mut self, status: &str) -> Vec<Notification> {
        let mut out = Vec::new();
        self.complete_turn(status, None, &mut out);
        out
    }

    pub fn text_message_id(&self) -> Option<&str> {
        self.text_message_id.as_deref()
    }

    pub fn shown_text(&self) -> &str {
        self.text.get(self.text_message_start..).unwrap_or("")
    }

    pub fn has_tool_item(&self, tool_call_id: &str) -> bool {
        self.tool_items.iter().any(|(id, _)| id == tool_call_id)
    }
}
