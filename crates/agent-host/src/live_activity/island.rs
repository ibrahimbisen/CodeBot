//! The part of `DynamicIslandCoordinator` (`packages/team-client/src/dynamic-island-coordinator.ts`) and of
//! `dynamic-island-presentation.ts` that the Live Activities of the host use: one server, fed only with runtime snapshots
//! of the host (`applyEvent({ type: "runtime-snapshot" })` with the server active, so no incoming message is counted)
//! and the unread counts of the member (`replaceUnreadReplies`), read as `presentation([serverId])` without a board,
//! `requestThreadId` and `workingTurn`.
//!
//! The presentation is the `DynamicIslandPresentation` JSON: `{ serverId, mode, ... }`.
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// `DYNAMIC_ISLAND_MAX_COUNT`.
const MAX_COUNT: i64 = 10_000;
/// `INPUT_LIMITS`.
const IDENTIFIER: usize = 128;
const PROMPT_QUESTIONS: usize = 32;
const PROMPT_OPTIONS: usize = 5;
const PROMPT_HEADER: usize = 120;
const PROMPT_QUESTION: usize = 2_000;
const PROMPT_OPTION_LABEL: usize = 120;
const PROMPT_OPTION_DESCRIPTION: usize = 2_000;

/// `DynamicIslandText` (the `liveActivityIslandText(t)` texts).
pub struct IslandText {
    pub task_working: String,
    pub subagents_running: Box<dyn Fn(i64) -> String + Send + Sync>,
    pub background_running: Box<dyn Fn(i64) -> String + Send + Sync>,
    pub question_header: String,
    pub question_text: String,
    pub option_fallback: Box<dyn Fn(usize) -> String + Send + Sync>,
    pub takeover_title: String,
    pub takeover_detail: String,
    pub failure_title: String,
    pub failure_detail: String,
    pub approval_command: String,
    pub approval_file_change: String,
    pub approval_permissions: String,
}

/// A JS object used as a map: the keys keep the order they were first set in.
#[derive(Clone, Default)]
struct Ordered(Vec<(String, Value)>);

impl Ordered {
    fn set(&mut self, key: &str, value: Value) {
        match self.0.iter_mut().find(|(known, _)| known == key) {
            Some(entry) => entry.1 = value,
            None => self.0.push((key.to_string(), value)),
        }
    }

    fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().find(|(known, _)| known == key).map(|(_, value)| value)
    }
}

#[derive(Clone)]
struct Message {
    id: String,
    body: String,
    created_at: Option<String>,
}

/// The coordinator's state of the one server.
#[derive(Default)]
pub struct Island {
    agents: Vec<Value>,
    active_turns: HashMap<String, String>,
    queues: HashMap<String, Vec<Value>>,
    unread_replies: Vec<(String, i64)>,
    live_messages: HashMap<String, Message>,
    pending_prompts: Ordered,
    pending_approvals: Ordered,
    failed_turns: Vec<(String, String)>,
    subagents: HashMap<String, i64>,
    background_work: HashMap<String, i64>,
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `truncate(value, length)`: `value.slice(0, length)` (UTF-16 units).
pub fn slice(value: &str, length: usize) -> String {
    let mut units = 0;
    let mut end = 0;
    for (index, character) in value.char_indices() {
        units += character.len_utf16();
        if units > length {
            break;
        }
        end = index + character.len_utf8();
    }
    value[..end].to_string()
}

fn trim(text: &str) -> &str {
    codebot_runtime::js_text::js_trim(text)
}

fn island_count(count: i64) -> i64 {
    count.clamp(0, MAX_COUNT)
}

/// `presentationPriority(mode)`.
fn priority(mode: &str) -> u8 {
    match mode {
        "question" => 0,
        "approval" => 1,
        "takeover" => 2,
        "failed" => 3,
        "working" => 4,
        "message" => 5,
        _ => 6,
    }
}

fn request_id_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

impl Island {
    /// `applyEvent({ type: "runtime-snapshot", snapshot })` of the active server (`#replaceRuntimeSnapshot` with
    /// `trackIncoming` false, then `replaceServer`).
    pub fn apply_snapshot(&mut self, snapshot: &Value) {
        let list = |key: &str| snapshot.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let mut live = HashMap::new();
        for message in list("latestMessages") {
            let (Some(agent_id), Some(id)) = (text_of(&message, "agentId"), text_of(&message, "id")) else { continue };
            let body = crate::reply_notifications::clean_agent_message_text(text_of(&message, "text").unwrap_or_default());
            let current = self.live_messages.get(agent_id).filter(|current| current.id == id);
            let converted = match current {
                Some(current) if current.body.encode_utf16().count() > body.encode_utf16().count() => current.clone(),
                _ => Message { id: id.to_string(), body, created_at: text_of(&message, "createdAt").map(str::to_string) },
            };
            live.insert(agent_id.to_string(), converted);
        }
        let complete = snapshot.get("attentionComplete") == Some(&Value::Bool(true));
        let mut prompts = if complete { Ordered::default() } else { self.pending_prompts.clone() };
        for prompt in list("pendingPrompts") {
            let Some(agent_id) = text_of(&prompt, "agentId").map(str::to_string) else { continue };
            let mut event = Map::new();
            event.insert("type".into(), json!("prompt"));
            if let Value::Object(fields) = prompt {
                event.extend(fields);
            }
            prompts.set(&agent_id, Value::Object(event));
        }
        for request in list("pendingBrowserTakeovers") {
            let Some(agent_id) = text_of(&request, "agentId").map(str::to_string) else { continue };
            prompts.set(&agent_id, json!({ "type": "browser-takeover-requested", "request": request }));
        }
        let mut approvals = if complete { Ordered::default() } else { self.pending_approvals.clone() };
        for approval in list("pendingApprovals") {
            if let Some(agent_id) = text_of(&approval, "agentId").map(str::to_string) {
                approvals.set(&agent_id, approval);
            }
        }
        let colors: HashMap<String, Value> = self
            .agents
            .iter()
            .filter_map(|agent| Some((text_of(agent, "id")?.to_string(), agent.get("avatarColor")?.clone())))
            .filter(|(_, color)| color.as_str().is_some_and(|color| !color.is_empty()))
            .collect();
        self.agents = list("agents")
            .into_iter()
            .map(|mut agent| {
                if let Some(color) = text_of(&agent, "id").and_then(|id| colors.get(id)) {
                    agent["avatarColor"] = color.clone();
                }
                agent
            })
            .collect();
        self.active_turns = list("activeTurns")
            .iter()
            .filter_map(|turn| Some((text_of(turn, "agentId")?.to_string(), text_of(turn, "turnId")?.to_string())))
            .collect();
        let mut queues: HashMap<String, Vec<Value>> = HashMap::new();
        for item in list("work") {
            let Some(agent_id) = text_of(&item, "agentId").map(str::to_string) else { continue };
            queues.entry(agent_id).or_default().push(item);
        }
        self.queues = queues;
        self.live_messages = live;
        self.pending_prompts = prompts;
        self.pending_approvals = approvals;
        self.failed_turns = list("failedTurns")
            .iter()
            .filter_map(|turn| Some((text_of(turn, "agentId")?.to_string(), text_of(turn, "turnId")?.to_string())))
            .collect();
        self.subagents = list("subagentTurns")
            .iter()
            .filter_map(|turn| {
                let running = turn.get("running")?.as_i64().filter(|running| *running > 0)?;
                Some((text_of(turn, "agentId")?.to_string(), running))
            })
            .collect();
        let mut background: HashMap<String, i64> = HashMap::new();
        for work in list("backgroundWork") {
            if let Some(agent_id) = text_of(&work, "agentId") {
                *background.entry(agent_id.to_string()).or_default() += 1;
            }
        }
        for job in list("backgroundProcesses") {
            if text_of(&job, "status") == Some("running")
                && let Some(agent_id) = text_of(&job, "agentId")
            {
                *background.entry(agent_id.to_string()).or_default() += 1;
            }
        }
        self.background_work = background;
    }

    /// `replaceUnreadReplies(serverId, unreadReplies)`.
    pub fn replace_unread(&mut self, unread: Vec<(String, i64)>) {
        self.unread_replies = unread;
    }

    fn unread(&self, agent_id: &str) -> i64 {
        self.unread_replies.iter().find(|(id, _)| id == agent_id).map_or(0, |(_, count)| *count)
    }

    fn visible_agents(&self) -> Vec<&Value> {
        self.agents.iter().filter(|agent| agent.get("notifications") == Some(&Value::Bool(true))).collect()
    }

    fn running_delivery(&self, agent_id: &str) -> Option<&Value> {
        self.queues
            .get(agent_id)?
            .iter()
            .find(|delivery| matches!(text_of(delivery, "status"), Some("starting" | "running")))
    }

    fn working(&self, agent_id: &str) -> bool {
        self.active_turns.contains_key(agent_id)
            || self.running_delivery(agent_id).is_some()
            || self.subagents.get(agent_id).copied().unwrap_or(0) > 0
            || self.background_work.get(agent_id).copied().unwrap_or(0) > 0
    }

    /// What the agent does now (`current_task`): the running delivery text or a general line.
    pub fn current_task(&self, agent_id: &str, text: &IslandText) -> String {
        let delivery = self.running_delivery(agent_id).and_then(|delivery| text_of(delivery, "text")).map(trim).unwrap_or_default();
        let task = if !delivery.is_empty() {
            delivery.to_string()
        } else if self.active_turns.contains_key(agent_id) {
            text.task_working.clone()
        } else {
            let subagents = self.subagents.get(agent_id).copied().unwrap_or(0);
            let background = self.background_work.get(agent_id).copied().unwrap_or(0);
            if subagents > 0 {
                (text.subagents_running)(subagents)
            } else if background > 0 {
                (text.background_running)(background)
            } else {
                text.task_working.clone()
            }
        };
        slice(&task, 240)
    }

    /// `collectAttention(input, agentsById, text)`, in its order.
    fn attention(&self, agents: &[&Value], text: &IslandText) -> Vec<(&'static str, Value)> {
        let agent = |id: &str| agents.iter().find(|agent| text_of(agent, "id") == Some(id)).copied();
        let mut items = Vec::new();
        for (agent_id, approval) in &self.pending_approvals.0 {
            let Some(agent) = agent(agent_id) else { continue };
            if approval.is_null() {
                continue;
            }
            items.push(("approval", approval_item(approval, agent, text)));
        }
        for (agent_id, event) in &self.pending_prompts.0 {
            let Some(agent) = agent(agent_id) else { continue };
            if text_of(event, "type") == Some("prompt") {
                let questions = normalize_questions(event.get("questions"), text);
                let question = questions.first();
                let header = question.and_then(|question| text_of(question, "header")).filter(|header| !header.is_empty());
                items.push((
                    "question",
                    json!({
                        "requestId": event.get("requestId"),
                        "agent": identity(agent),
                        "title": slice(header.unwrap_or(&text.question_header), 180),
                        "detail": nullable(question.and_then(|question| text_of(question, "question"))),
                        "questions": questions,
                    }),
                ));
                continue;
            }
            items.push((
                "takeover",
                json!({
                    "requestId": event.get("request").and_then(|request| request.get("requestId")),
                    "agent": identity(agent),
                    "title": text.takeover_title,
                    "detail": text.takeover_detail,
                }),
            ));
        }
        for (agent_id, turn_id) in &self.failed_turns {
            let Some(agent) = agent(agent_id) else { continue };
            items.push((
                "failed",
                json!({
                    "turnId": turn_id,
                    "agent": identity(agent),
                    "title": text.failure_title,
                    "detail": slice(&text.failure_detail, 600),
                }),
            ));
        }
        items
    }

    /// `presentation([serverId])`: `createDynamicIslandPresentation` and `selectDynamicIslandPresentation`.
    pub fn presentation(&self, server_id: &str, text: &IslandText) -> Value {
        let agents = self.visible_agents();
        let mut attention = self.attention(&agents, text);
        attention.sort_by_key(|(mode, _)| priority(mode));
        let count = attention.len() as i64;
        if let Some((mode, item)) = attention.into_iter().next() {
            return match mode {
                "approval" | "question" => {
                    json!({ "serverId": server_id, "mode": mode, "item": item, "remainingCount": island_count(count - 1) })
                }
                _ => json!({ "serverId": server_id, "mode": mode, "item": item }),
            };
        }
        let working: Vec<Value> = agents
            .iter()
            .filter(|agent| self.working(text_of(agent, "id").unwrap_or_default()))
            .take(3)
            .map(|agent| {
                let id = text_of(agent, "id").unwrap_or_default();
                json!({
                    "agent": identity(agent),
                    "task": self.current_task(id, text),
                    "turnId": self.active_turns.get(id),
                })
            })
            .collect();
        if !working.is_empty() {
            return json!({ "serverId": server_id, "mode": "working", "working": working });
        }
        if let Some(message) = self.latest_unread(&agents) {
            let unread: i64 = agents.iter().map(|agent| self.unread(text_of(agent, "id").unwrap_or_default()).max(0)).sum();
            return json!({ "serverId": server_id, "mode": "message", "unreadCount": island_count(unread), "message": message });
        }
        json!({ "serverId": server_id, "mode": "idle" })
    }

    /// `latestUnreadMessage(input, agents)`.
    fn latest_unread(&self, agents: &[&Value]) -> Option<Value> {
        let mut messages: Vec<(f64, Value)> = agents
            .iter()
            .filter(|agent| self.unread(text_of(agent, "id").unwrap_or_default()) > 0)
            .filter_map(|agent| {
                let id = text_of(agent, "id").unwrap_or_default();
                let message = self.live_messages.get(id);
                let message_id = message.map(|message| message.id.clone())?;
                let body = message.map(|message| trim(&message.body).to_string()).filter(|body| !body.is_empty());
                let text = body.or_else(|| text_of(agent, "preview").map(trim).filter(|text| !text.is_empty()).map(str::to_string))?;
                let created_at = message
                    .and_then(|message| message.created_at.clone())
                    .filter(|at| !at.is_empty())
                    .or_else(|| text_of(agent, "updatedAt").filter(|at| !at.is_empty()).map(str::to_string))
                    .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string());
                let at = timestamp(&created_at);
                Some((at, json!({ "agent": identity(agent), "messageId": message_id, "text": slice(&text, 600), "createdAt": created_at })))
            })
            .collect();
        messages.sort_by(|left, right| right.0.partial_cmp(&left.0).unwrap_or(std::cmp::Ordering::Equal));
        messages.into_iter().next().map(|(_, message)| message)
    }

    /// `requestThreadId(presentation)`.
    pub fn request_thread_id(&self, presentation: &Value) -> Option<String> {
        let mode = text_of(presentation, "mode")?;
        if !matches!(mode, "question" | "approval" | "takeover") {
            return None;
        }
        let item = presentation.get("item")?;
        let agent_id = item.get("agent").and_then(|agent| text_of(agent, "id"))?;
        let request = request_id_text(item.get("requestId"));
        if mode == "approval" {
            let approval = self.pending_approvals.get(agent_id)?;
            return (request_id_text(approval.get("requestId")) == request).then(|| text_of(approval, "threadId").map(str::to_string)).flatten();
        }
        let pending = self.pending_prompts.get(agent_id)?;
        match text_of(pending, "type") {
            Some("prompt") if mode == "question" && request_id_text(pending.get("requestId")) == request => {
                text_of(pending, "threadId").map(str::to_string)
            }
            Some("browser-takeover-requested") if mode == "takeover" => {
                let request_of = pending.get("request")?;
                (request_id_text(request_of.get("requestId")) == request).then(|| text_of(request_of, "threadId").map(str::to_string)).flatten()
            }
            _ => None,
        }
    }

    /// `workingTurn(presentation)`.
    pub fn working_turn(&self, presentation: &Value) -> Option<(String, String)> {
        if text_of(presentation, "mode") != Some("working") {
            return None;
        }
        let agent_id = presentation["working"].get(0)?.get("agent").and_then(|agent| text_of(agent, "id"))?;
        let running = self.running_delivery(agent_id).and_then(|delivery| text_of(delivery, "turnId"));
        let turn = running.map(str::to_string).or_else(|| self.active_turns.get(agent_id).cloned())?;
        Some((agent_id.to_string(), turn))
    }
}

fn timestamp(value: &str) -> f64 {
    value.parse::<jiff::Timestamp>().map_or(0.0, |at| at.as_millisecond() as f64)
}

fn nullable(value: Option<&str>) -> Value {
    match value.filter(|value| !value.is_empty()) {
        Some(value) => json!(slice(value, 600)),
        None => Value::Null,
    }
}

/// `agentIdentity(agent)`.
fn identity(agent: &Value) -> Value {
    json!({
        "id": agent.get("id"),
        "name": agent.get("name"),
        "avatarSeed": agent.get("avatarSeed"),
        "avatarHue": agent.get("avatarHue").cloned().unwrap_or(Value::Null),
        "avatarColor": agent.get("avatarColor").cloned().unwrap_or(Value::Null),
        "avatarUrl": agent.get("avatarUrl").cloned().unwrap_or(Value::Null),
    })
}

fn approval_item(approval: &Value, agent: &Value, text: &IslandText) -> Value {
    let field = |key: &str| text_of(approval, key);
    let kind = field("kind").unwrap_or_default();
    let title = match kind {
        "command" => &text.approval_command,
        "file-change" => &text.approval_file_change,
        _ => &text.approval_permissions,
    };
    let paths = |side: &str| -> Vec<String> {
        approval["permissions"]["fileSystem"][side]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    let has_permissions = approval.get("permissions").is_some_and(|permissions| !permissions.is_null());
    let (read, write) = (paths("read"), paths("write"));
    let long = |value: Option<&str>| value.is_some_and(|value| value.encode_utf16().count() > 600);
    let truncated = approval.get("truncated") == Some(&Value::Bool(true))
        || ["command", "cwd", "reason", "grantRoot"].iter().any(|key| long(field(key)))
        || (has_permissions
            && (read.len() > 3 || write.len() > 3 || read.iter().chain(write.iter()).any(|path| long(Some(path)))));
    let permissions = if has_permissions {
        let cut = |paths: &[String]| paths.iter().take(3).map(|path| slice(path, 600)).collect::<Vec<_>>();
        json!({ "fileSystem": { "read": cut(&read), "write": cut(&write) }, "network": approval["permissions"].get("network") })
    } else {
        Value::Null
    };
    json!({
        "requestId": approval.get("requestId"),
        "agent": identity(agent),
        "title": title,
        "detail": nullable(field("reason").or(field("command"))),
        "truncated": truncated,
        "approval": {
            "kind": kind,
            "command": nullable(field("command")),
            "cwd": nullable(field("cwd")),
            "reason": nullable(field("reason")),
            "grantRoot": nullable(field("grantRoot")),
            "permissions": permissions,
        },
    })
}

/// `normalizeQuestions(questions, text)`.
fn normalize_questions(questions: Option<&Value>, text: &IslandText) -> Vec<Value> {
    let required = |value: &str, fallback: &str, length: usize| {
        let value = trim(value);
        slice(if value.is_empty() { fallback } else { value }, length)
    };
    let technical = |value: &str, fallback: &str, length: usize| slice(if value.is_empty() { fallback } else { value }, length);
    questions
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(PROMPT_QUESTIONS)
        .enumerate()
        .map(|(index, question)| {
            let field = |key: &str| text_of(question, key).unwrap_or_default();
            let mut entry = Map::new();
            entry.insert("id".into(), json!(technical(field("id"), &format!("question-{}", index + 1), IDENTIFIER)));
            entry.insert("header".into(), json!(required(field("header"), &text.question_header, PROMPT_HEADER)));
            entry.insert("question".into(), json!(required(field("question"), &text.question_text, PROMPT_QUESTION)));
            let detail = trim(field("detail"));
            if !detail.is_empty() {
                entry.insert("detail".into(), json!(slice(detail, PROMPT_QUESTION)));
            }
            entry.insert("isSecret".into(), question.get("isSecret").cloned().unwrap_or(Value::Bool(false)));
            let options = question.get("options").and_then(Value::as_array).map(|options| {
                options
                    .iter()
                    .take(PROMPT_OPTIONS)
                    .enumerate()
                    .map(|(option_index, option)| {
                        let label_source = text_of(option, "label").unwrap_or_default();
                        let label = technical(label_source, &format!("Option {}", option_index + 1), PROMPT_OPTION_LABEL);
                        let display = required(label_source, &(text.option_fallback)(option_index + 1), PROMPT_OPTION_LABEL);
                        let description = required(text_of(option, "description").unwrap_or_default(), &display, PROMPT_OPTION_DESCRIPTION);
                        json!({ "label": label, "description": description })
                    })
                    .collect::<Vec<_>>()
            });
            entry.insert("options".into(), options.map_or(Value::Null, Value::from));
            if question.get("multiSelect") == Some(&Value::Bool(true)) {
                entry.insert("multiSelect".into(), Value::Bool(true));
            }
            Value::Object(entry)
        })
        .collect()
}
