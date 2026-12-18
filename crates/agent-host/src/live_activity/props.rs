//! The Live Activity props of a presentation (`packages/team-client/src/live-activity-props.ts`: `liveActivityView`,
//! `liveActivityShorterProps`, `liveActivityIslandText`, `liveActivityBloubFile`, the signed action links), the phone
//! texts it uses (`mobile.liveActivity.*` of `packages/i18n/src/messages/en/mobile/liveActivity.ts`), and the head
//! color of a Bloub avatar (`avatarHeadColor` of `packages/brand/src/bloub-avatar.ts`).
use super::island::IslandText;
use super::text::markdown;
use serde_json::{Map, Value, json};

const LIVE_ACTIVITY_URL: &str = "codebot://live-activity";
const LIST_URL: &str = "codebot://live-activity?list=1";
const THREAD_PARAM: &str = "thread";
const TITLE_LIMIT: usize = 80;
const DETAIL_LIMIT: usize = 180;
const DETAIL_LEAD: usize = 100;
const ROW_NAME_LIMIT: usize = 40;
const ROW_TEXT_LIMIT: usize = 100;
const ROW_LEAD: usize = 60;
const WORKING_ROWS: usize = 3;
const BUTTON_LIMIT: usize = 24;
const APPROVAL_COMMAND_LIMIT: usize = 140;
const SEVERAL_AGENTS_TINT: &str = "#FFFFFF";
const AGENT_LIST_LINES: usize = 3;
const UNREAD_AGENT_ROWS: usize = 4;

/// The phone texts (`mobileTranslateFor(locale)`): only English is translated, as `TRANSLATED_LOCALES` says.
pub struct PhoneText;

enum Message {
    Text(&'static str),
    Plural { one: &'static str, other: &'static str },
}

const EN: &[(&str, Message)] = &[
    ("mobile.liveActivity.appName", Message::Text("CodeBot")),
    ("mobile.liveActivity.badge.working", Message::Text("Working")),
    ("mobile.liveActivity.badge.message", Message::Text("Message")),
    ("mobile.liveActivity.badge.question", Message::Text("Questions")),
    ("mobile.liveActivity.badge.approval", Message::Text("Approval")),
    ("mobile.liveActivity.badge.takeover", Message::Text("Take over")),
    ("mobile.liveActivity.badge.failed", Message::Text("Failed")),
    ("mobile.liveActivity.summary.label", Message::Text("Everything working")),
    ("mobile.liveActivity.summary.agents", Message::Plural { one: "{count} agent working", other: "{count} agents working" }),
    ("mobile.liveActivity.summary.subagents", Message::Plural { one: "{count} subagent", other: "{count} subagents" }),
    ("mobile.liveActivity.summary.servers", Message::Plural { one: "{count} server", other: "{count} servers" }),
    ("mobile.liveActivity.summary.idle", Message::Text("All idle")),
    ("mobile.liveActivity.summary.idleDetail", Message::Text("No agent is working now.")),
    ("mobile.liveActivity.unread", Message::Plural { one: "{count} unread", other: "{count} unread" }),
    ("mobile.liveActivity.moreRequests", Message::Plural { one: "+{count} more request", other: "+{count} more requests" }),
    ("mobile.liveActivity.moreChats", Message::Plural { one: "+{count} more", other: "+{count} more" }),
    ("mobile.liveActivity.question.fallback", Message::Text("{name} needs an answer.")),
    ("mobile.liveActivity.approval.fallback", Message::Text("Review the requested action before it runs.")),
    ("mobile.liveActivity.takeover.fallback", Message::Text("Complete the browser step so the agent can continue.")),
    ("mobile.liveActivity.failed.fallback", Message::Text("The task stopped before it could finish.")),
    ("mobile.liveActivity.failed.title", Message::Text("{name}: {title}")),
    ("mobile.liveActivity.button.decline", Message::Text("Decline")),
    ("mobile.liveActivity.button.approve", Message::Text("Approve")),
    ("mobile.liveActivity.button.openDetails", Message::Text("Open details")),
    ("mobile.liveActivity.stale.label", Message::Text("Not current")),
    ("mobile.liveActivity.stale.detail", Message::Text("Open CodeBot to see the current state.")),
    ("mobile.liveActivity.island.taskWorking", Message::Text("Working on your request")),
    (
        "mobile.liveActivity.island.subagentsRunning",
        Message::Plural { one: "{count} subagent running", other: "{count} subagents running" },
    ),
    (
        "mobile.liveActivity.island.backgroundRunning",
        Message::Plural { one: "{count} background command running", other: "{count} background commands running" },
    ),
    ("mobile.liveActivity.island.questionHeader", Message::Text("Question from your agent")),
    ("mobile.liveActivity.island.questionText", Message::Text("Open CodeBot to answer this question.")),
    ("mobile.liveActivity.island.optionFallback", Message::Text("Option {number}")),
    ("mobile.liveActivity.island.takeoverTitle", Message::Text("Browser step needs you")),
    (
        "mobile.liveActivity.island.takeoverDetail",
        Message::Text("Complete the sign-in, verification, or consent in the browser."),
    ),
    ("mobile.liveActivity.island.failureTitle", Message::Text("Task failed")),
    (
        "mobile.liveActivity.island.failureDetail",
        Message::Text("The task stopped before it could finish. Open the conversation to try again."),
    ),
    ("mobile.liveActivity.island.approvalCommand", Message::Text("Command needs review")),
    ("mobile.liveActivity.island.approvalFileChange", Message::Text("File changes need review")),
    ("mobile.liveActivity.island.approvalPermissions", Message::Text("Permissions need review")),
];

impl PhoneText {
    /// `t(key, params)`: `{name}` values; a plural message takes `one` for a count of 1.
    pub fn t(&self, key: &str, params: &[(&str, String)]) -> String {
        let Some((_, message)) = EN.iter().find(|(known, _)| *known == key) else { return key.to_string() };
        let template = match message {
            Message::Text(text) => *text,
            Message::Plural { one, other } => {
                let count = params.iter().find(|(name, _)| *name == "count").map(|(_, value)| value.as_str());
                if count == Some("1") { one } else { other }
            }
        };
        let mut text = template.to_string();
        for (name, value) in params {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }
}

/// `liveActivityIslandText(t)`.
pub fn island_text() -> IslandText {
    let t = PhoneText;
    IslandText {
        task_working: t.t("mobile.liveActivity.island.taskWorking", &[]),
        subagents_running: Box::new(|count| PhoneText.t("mobile.liveActivity.island.subagentsRunning", &[("count", count.to_string())])),
        background_running: Box::new(|count| PhoneText.t("mobile.liveActivity.island.backgroundRunning", &[("count", count.to_string())])),
        question_header: t.t("mobile.liveActivity.island.questionHeader", &[]),
        question_text: t.t("mobile.liveActivity.island.questionText", &[]),
        option_fallback: Box::new(|number| PhoneText.t("mobile.liveActivity.island.optionFallback", &[("number", number.to_string())])),
        takeover_title: t.t("mobile.liveActivity.island.takeoverTitle", &[]),
        takeover_detail: t.t("mobile.liveActivity.island.takeoverDetail", &[]),
        failure_title: t.t("mobile.liveActivity.island.failureTitle", &[]),
        failure_detail: t.t("mobile.liveActivity.island.failureDetail", &[]),
        approval_command: t.t("mobile.liveActivity.island.approvalCommand", &[]),
        approval_file_change: t.t("mobile.liveActivity.island.approvalFileChange", &[]),
        approval_permissions: t.t("mobile.liveActivity.island.approvalPermissions", &[]),
    }
}

/// `HUE_COLORS` and the Bloub colors (`COLOR_BY_ID`) of the automatic colors.
const HUE_COLORS: &[(i64, &str)] = &[
    (0, "#e8483f"),
    (30, "#f08a24"),
    (55, "#f0b429"),
    (100, "#8ece34"),
    (150, "#3ecf8e"),
    (185, "#2fbfa0"),
    (215, "#3b93f0"),
    (245, "#5d67ee"),
    (280, "#8b5cf6"),
    (320, "#e152b0"),
];
/// `AUTOMATIC_COLORS`: rouge, orange, ambre, vert, turquoise, bleu, violet, rose.
const AUTOMATIC_COLORS: [&str; 8] = ["#e8483f", "#f08a24", "#f0b429", "#3ecf8e", "#2fbfa0", "#3b93f0", "#8b5cf6", "#e152b0"];

/// `stableIndex(value, length)`: FNV-1a over the UTF-16 units.
fn stable_index(value: &str, length: usize) -> usize {
    let mut hash: u32 = 0x811c_9dc5;
    for unit in value.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash as usize % length
}

/// `avatarHeadColor(seed, hue, color)`.
pub fn head_color(seed: &str, hue: Option<i64>, color: Option<&str>) -> String {
    if let Some(color) = color.filter(|color| !color.is_empty()) {
        return color.to_string();
    }
    match hue.and_then(|hue| HUE_COLORS.iter().find(|(known, _)| *known == hue)) {
        Some((_, color)) => (*color).to_string(),
        None => AUTOMATIC_COLORS[stable_index(&format!("{seed}:color"), AUTOMATIC_COLORS.len())].to_string(),
    }
}

/// `liveActivityFileName(parts)`.
fn file_name(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|part| {
            part.chars()
                .map(|character| {
                    if character.is_ascii_alphanumeric() { character.to_string() } else { format!("_{:x}_", character as u32) }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// `liveActivityBloubFile(seed, hue, mood)`.
pub fn bloub_file(seed: &str, hue: Option<&Value>, mood: &str) -> String {
    let hue = match hue {
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    };
    format!("avatar-{}.png", file_name(&["bloub", seed, &hue, mood]))
}

/// `URLSearchParams` text: `application/x-www-form-urlencoded`.
fn form(params: &[(&str, &str)]) -> String {
    let encode = |text: &str| {
        let mut out = String::new();
        for byte in text.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(byte as char),
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{byte:02X}")),
            }
        }
        out
    };
    params.iter().map(|(name, value)| format!("{}={}", encode(name), encode(value))).collect::<Vec<_>>().join("&")
}

pub(super) fn open_url(server_id: &str, agent_id: &str, thread_id: Option<&str>) -> String {
    let mut params = vec![("server", server_id), ("agent", agent_id)];
    if let Some(thread) = thread_id {
        params.push((THREAD_PARAM, thread));
    }
    format!("{LIVE_ACTIVITY_URL}?{}", form(&params))
}

/// `liveActivityActionUrl(action, key, command, threadId)`.
fn action_url(action: &Value, key: &[u8; 32], command: Option<&str>, thread_id: Option<&str>) -> String {
    let payload = match command {
        Some(command) => json!({ "action": action, "command": command }),
        None => json!({ "action": action }),
    }
    .to_string();
    let signature = crate::push_notifications::base64_url(&crate::push_notifications::hmac(key, &[payload.as_bytes()])[..16]);
    let mut params = vec![("action", payload.as_str()), ("sig", signature.as_str())];
    if let Some(thread) = thread_id {
        params.push((THREAD_PARAM, thread));
    }
    format!("{LIVE_ACTIVITY_URL}?{}", form(&params))
}

/// `limit(value, length)`: the spaces as one, cut with `…`.
pub(super) fn limit(value: &str, length: usize) -> String {
    let mut text = String::new();
    let mut space = false;
    for character in codebot_runtime::js_text::js_trim(value).chars() {
        if codebot_runtime::js_text::is_js_space(character) {
            space = true;
            continue;
        }
        if space && !text.is_empty() {
            text.push(' ');
        }
        space = false;
        text.push(character);
    }
    let characters: Vec<char> = text.chars().collect();
    if characters.len() > length { format!("{}…", characters[..length - 1].iter().collect::<String>()) } else { text }
}

fn str_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    current.as_str()
}

/// The parts of `liveActivityView` that the host fills in.
pub struct ViewInput<'a> {
    pub agent_color: &'a dyn Fn(&Value) -> String,
    pub avatar: &'a dyn Fn(&Value, &str) -> String,
    /// `{ serverId, id, name, count, ... }` of each agent with unread replies.
    pub unread_agents: Vec<Value>,
    pub action_key: &'a [u8; 32],
    pub thread_id: Option<String>,
}

fn redact(text: &str) -> String {
    codebot_runtime::redaction::redact_text(text)
}

fn agent_text(source: &str, lead: usize, max: usize) -> String {
    markdown(&crate::reply_notifications::summary_of(&redact(source), lead), max)
}

pub(super) fn plain(source: &str, max: usize) -> String {
    limit(&crate::reply_notifications::hide_redaction_marks(&redact(source)), max)
}

/// `liveActivityMood(presentation)`.
fn mood(mode: &str) -> &'static str {
    match mode {
        "working" => "working",
        "message" => "responded",
        "failed" => "failed",
        "idle" => "idle",
        _ => "waiting",
    }
}

/// `liveActivityAgent(presentation)`.
fn shown_agent(presentation: &Value) -> Option<&Value> {
    match presentation["mode"].as_str()? {
        "idle" => None,
        "working" => presentation["working"].get(0)?.get("agent"),
        "message" => presentation["message"].get("agent"),
        _ => presentation["item"].get("agent"),
    }
}

/// `liveActivityButtons(presentation, t, redact)`: `(label, prominent, action)`.
fn buttons(presentation: &Value, t: &PhoneText) -> Vec<(String, bool, Value)> {
    let server_id = presentation["serverId"].clone();
    let item = &presentation["item"];
    let agent_id = item["agent"]["id"].clone();
    match presentation["mode"].as_str() {
        Some("approval") => {
            let respond = |decision: &str| {
                json!({ "type": "respond-approval", "serverId": server_id, "agentId": agent_id, "requestId": item["requestId"], "decision": decision })
            };
            let command = item["approval"]["command"].as_str();
            let approvable = item["truncated"] != Value::Bool(true)
                && item["approval"]["kind"] == "command"
                && command.is_some_and(|command| {
                    let spaced = limit(command, usize::MAX);
                    redact(command) == command && spaced.chars().count() <= APPROVAL_COMMAND_LIMIT
                });
            let mut buttons = vec![(t.t("mobile.liveActivity.button.decline", &[]), false, respond("decline"))];
            if approvable {
                buttons.push((t.t("mobile.liveActivity.button.approve", &[]), true, respond("accept")));
            }
            buttons
        }
        Some("question") => {
            let questions = item["questions"].as_array().cloned().unwrap_or_default();
            let Some(question) = questions.first() else { return Vec::new() };
            let options = question["options"].as_array().cloned().unwrap_or_default();
            if questions.len() > 1 || question["isSecret"] == Value::Bool(true) || options.is_empty() || options.len() > 3 {
                return Vec::new();
            }
            let question_id = question["id"].as_str().unwrap_or_default().to_string();
            options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    let label = option["label"].as_str().unwrap_or_default();
                    let mut answers = Map::new();
                    answers.insert(question_id.clone(), json!([label]));
                    let action = json!({
                        "type": "answer-prompt",
                        "serverId": server_id,
                        "agentId": agent_id,
                        "requestId": item["requestId"],
                        "answers": answers,
                    });
                    (limit(label, BUTTON_LIMIT), index == 0, action)
                })
                .collect()
        }
        Some("failed") => {
            let action = json!({ "type": "open-failure", "serverId": server_id, "agentId": agent_id, "turnId": item["turnId"] });
            vec![(t.t("mobile.liveActivity.button.openDetails", &[]), true, action)]
        }
        _ => Vec::new(),
    }
}

fn remaining(count: i64, t: &PhoneText) -> String {
    if count <= 0 { String::new() } else { t.t("mobile.liveActivity.moreRequests", &[("count", count.to_string())]) }
}

/// `liveActivityContent(presentation, text)`.
fn content(presentation: &Value, t: &PhoneText, agent_color: &dyn Fn(&Value) -> String) -> Option<Map<String, Value>> {
    let item = &presentation["item"];
    let item_agent_name = str_at(item, &["agent", "name"]).unwrap_or_default();
    let remaining_count = presentation["remainingCount"].as_i64().unwrap_or(0);
    let value = match presentation["mode"].as_str()? {
        "working" => {
            let working = presentation["working"].as_array().cloned().unwrap_or_default();
            let rows: Vec<Value> = working
                .iter()
                .take(WORKING_ROWS)
                .map(|work| {
                    json!({
                        "name": limit(str_at(work, &["agent", "name"]).unwrap_or_default(), ROW_NAME_LIMIT),
                        "text": agent_text(work["task"].as_str().unwrap_or_default(), ROW_LEAD, ROW_TEXT_LIMIT),
                    })
                })
                .collect();
            let first = working.first();
            let tint = first.map_or_else(|| "#8E8E93".to_string(), |first| agent_color(&first["agent"]));
            let several = working.len() > 1;
            json!({
                "mode": "working",
                "label": t.t("mobile.liveActivity.badge.working", &[]),
                "symbol": "sparkles",
                "tint": tint,
                "title": first.map_or_else(|| t.t("mobile.liveActivity.appName", &[]), |first| limit(str_at(first, &["agent", "name"]).unwrap_or_default(), TITLE_LIMIT)),
                "detail": first.map_or_else(String::new, |first| agent_text(first["task"].as_str().unwrap_or_default(), DETAIL_LEAD, DETAIL_LIMIT)),
                "compact": if several { working.len().to_string() } else { t.t("mobile.liveActivity.badge.working", &[]) },
                "compactTint": if several { SEVERAL_AGENTS_TINT.to_string() } else { tint.clone() },
                "footer": "",
                "detailLines": 2,
                "detailMarkdown": true,
                "rows": rows,
            })
        }
        "message" => {
            let message = &presentation["message"];
            let unread = presentation["unreadCount"].as_i64().unwrap_or(0);
            json!({
                "mode": "message",
                "label": t.t("mobile.liveActivity.badge.message", &[]),
                "symbol": "message.fill",
                "tint": "#0A84FF",
                "title": limit(str_at(message, &["agent", "name"]).unwrap_or_default(), TITLE_LIMIT),
                "detail": agent_text(message["text"].as_str().unwrap_or_default(), DETAIL_LEAD, DETAIL_LIMIT),
                "compact": unread.to_string(),
                "compactTint": agent_color(&message["agent"]),
                "footer": t.t("mobile.liveActivity.unread", &[("count", unread.to_string())]),
                "detailLines": 2,
                "detailMarkdown": true,
                "rows": [],
            })
        }
        "question" => {
            let fallback = t.t("mobile.liveActivity.question.fallback", &[("name", item_agent_name.to_string())]);
            json!({
                "mode": "question",
                "label": t.t("mobile.liveActivity.badge.question", &[]),
                "symbol": "questionmark.bubble.fill",
                "tint": "#0A84FF",
                "title": plain(item["title"].as_str().unwrap_or_default(), TITLE_LIMIT),
                "detail": agent_text(item["detail"].as_str().unwrap_or(&fallback), DETAIL_LEAD, DETAIL_LIMIT),
                "compact": limit(item_agent_name, ROW_NAME_LIMIT),
                "compactTint": agent_color(&item["agent"]),
                "footer": remaining(remaining_count, t),
                "detailLines": 2,
                "detailMarkdown": true,
                "rows": [],
            })
        }
        "approval" => {
            let command = item["approval"]["command"].as_str();
            let fallback = t.t("mobile.liveActivity.approval.fallback", &[]);
            let reason = item["approval"]["reason"].as_str().or(item["detail"].as_str()).unwrap_or(&fallback);
            json!({
                "mode": "approval",
                "label": t.t("mobile.liveActivity.badge.approval", &[]),
                "symbol": "checkmark.shield.fill",
                "tint": "#FF9F0A",
                "title": plain(item["title"].as_str().unwrap_or_default(), TITLE_LIMIT),
                "detail": match command {
                    Some(command) if !command.is_empty() => plain(command, APPROVAL_COMMAND_LIMIT),
                    _ => agent_text(reason, DETAIL_LEAD, DETAIL_LIMIT),
                },
                "compact": limit(item_agent_name, ROW_NAME_LIMIT),
                "compactTint": agent_color(&item["agent"]),
                "footer": remaining(remaining_count, t),
                "detailLines": if command.is_some_and(|command| !command.is_empty()) { 4 } else { 2 },
                "detailMarkdown": !command.is_some_and(|command| !command.is_empty()),
                "rows": [],
            })
        }
        "takeover" => {
            let fallback = t.t("mobile.liveActivity.takeover.fallback", &[]);
            json!({
                "mode": "takeover",
                "label": t.t("mobile.liveActivity.badge.takeover", &[]),
                "symbol": "macwindow",
                "tint": "#FF9F0A",
                "title": plain(item["title"].as_str().unwrap_or_default(), TITLE_LIMIT),
                "detail": agent_text(item["detail"].as_str().unwrap_or(&fallback), DETAIL_LEAD, DETAIL_LIMIT),
                "compact": limit(item_agent_name, ROW_NAME_LIMIT),
                "compactTint": agent_color(&item["agent"]),
                "footer": "",
                "detailLines": 2,
                "detailMarkdown": true,
                "rows": [],
            })
        }
        "failed" => {
            let title = t.t(
                "mobile.liveActivity.failed.title",
                &[("name", item_agent_name.to_string()), ("title", item["title"].as_str().unwrap_or_default().to_string())],
            );
            let fallback = t.t("mobile.liveActivity.failed.fallback", &[]);
            json!({
                "mode": "failed",
                "label": t.t("mobile.liveActivity.badge.failed", &[]),
                "symbol": "xmark.octagon.fill",
                "tint": "#FF453A",
                "title": plain(&title, TITLE_LIMIT),
                "detail": plain(item["detail"].as_str().unwrap_or(&fallback), DETAIL_LIMIT),
                "compact": t.t("mobile.liveActivity.badge.failed", &[]),
                "compactTint": "#FF453A",
                "footer": "",
                "detailLines": 2,
                "detailMarkdown": false,
                "rows": [],
            })
        }
        _ => return None,
    };
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// `liveActivityView(presentation, input)`: `None` for an idle presentation.
pub fn view(presentation: &Value, input: &ViewInput<'_>) -> Option<Value> {
    let t = PhoneText;
    let shown = shown_agent(presentation);
    let mode = presentation["mode"].as_str().unwrap_or("idle");
    let server_id = presentation["serverId"].as_str().unwrap_or_default();
    let mut all_unread: Vec<Value> = if mode == "message" { input.unread_agents.clone() } else { Vec::new() };
    if mode == "message" {
        let first = str_at(presentation, &["message", "agent", "id"]).unwrap_or_default().to_string();
        let count = |agent: &Value| agent["count"].as_i64().unwrap_or(0);
        all_unread.sort_by(|a, b| {
            let first_of = |agent: &Value| i32::from(agent["id"] == first.as_str());
            (first_of(b) - first_of(a)).cmp(&0).then((count(b) - count(a)).cmp(&0))
        });
    }
    let command = if mode == "approval" { presentation["item"]["approval"]["command"].as_str() } else { None };
    let thread = input.thread_id.as_deref();
    let content = content(presentation, &t, input.agent_color)?;
    let tap_url = match shown {
        Some(agent) if all_unread.len() <= 1 => open_url(server_id, agent["id"].as_str().unwrap_or_default(), thread),
        _ => LIST_URL.to_string(),
    };
    let buttons: Vec<Value> = buttons(presentation, &t)
        .into_iter()
        .map(|(label, prominent, action)| {
            json!({ "label": label, "url": action_url(&action, input.action_key, command, thread), "prominent": prominent })
        })
        .collect();
    let agents: Vec<Value> = all_unread
        .iter()
        .take(UNREAD_AGENT_ROWS)
        .map(|agent| {
            json!({
                "name": limit(agent["name"].as_str().unwrap_or_default(), ROW_NAME_LIMIT),
                "count": agent["count"],
                "avatar": (input.avatar)(agent, "responded"),
                "url": open_url(agent["serverId"].as_str().unwrap_or_default(), agent["id"].as_str().unwrap_or_default(), None),
            })
        })
        .collect();
    let agent_count = all_unread.len();
    let several = agent_count > 1 && agents.len() > 1;
    let mut props = content;
    props.insert("avatar".into(), json!(shown.map_or_else(String::new, |agent| (input.avatar)(agent, mood(mode)))));
    props.insert("tapUrl".into(), json!(tap_url));
    props.insert("buttons".into(), json!(buttons));
    if several {
        props.insert("compactTint".into(), json!(SEVERAL_AGENTS_TINT));
    }
    props.insert("agents".into(), if several { json!(agents) } else { json!([]) });
    props.insert("agentCount".into(), json!(if several { agent_count } else { 0 }));
    props.insert("listUrl".into(), json!(LIST_URL));
    let more = if several && agent_count > AGENT_LIST_LINES {
        t.t("mobile.liveActivity.moreChats", &[("count", (agent_count - (AGENT_LIST_LINES - 1)).to_string())])
    } else {
        String::new()
    };
    props.insert("moreLabel".into(), json!(more));
    props.insert("appName".into(), json!(t.t("mobile.liveActivity.appName", &[])));
    props.insert("staleLabel".into(), json!(t.t("mobile.liveActivity.stale.label", &[])));
    props.insert("staleDetail".into(), json!(t.t("mobile.liveActivity.stale.detail", &[])));
    Some(Value::Object(props))
}

/// `liveActivityShorterProps(props)`: the least important data goes first (tasks, then avatars and links, then the
/// computer lists with their counts kept, then the computers, then the lists of agents).
pub fn shorter(props: &Value) -> Vec<Value> {
    let mut no_computers = props.clone();
    if let Some(map) = no_computers.as_object_mut() {
        for key in ["computers", "computersMore", "computersMoreAgents", "computersMoreServers", "computersMoreSubagents", "computersPartial"] {
            map.remove(key);
        }
    }
    let mut without_lists = no_computers.clone();
    without_lists["agents"] = json!([]);
    without_lists["agentCount"] = json!(0);
    without_lists["moreLabel"] = json!("");
    without_lists["rows"] = json!([]);
    let mut least = without_lists.clone();
    least["buttons"] = json!([]);
    least["detail"] = json!("");
    let mut candidates = vec![props.clone()];
    if props.get("computers").is_some() {
        let each_agent = |change: &dyn Fn(&mut Value)| {
            let mut next = props.clone();
            for computer in next["computers"].as_array_mut().into_iter().flatten() {
                for agent in computer["agents"].as_array_mut().into_iter().flatten() {
                    change(agent);
                }
            }
            next
        };
        candidates.push(each_agent(&|agent| agent["task"] = json!("")));
        candidates.push(each_agent(&|agent| {
            agent["task"] = json!("");
            agent["avatar"] = json!("");
        }));
        let mut counts = props.clone();
        for computer in counts["computers"].as_array_mut().into_iter().flatten() {
            computer["agents"] = json!([]);
            computer["servers"] = json!([]);
        }
        candidates.push(counts);
        candidates.push(no_computers);
    }
    candidates.push(without_lists);
    candidates.push(least);
    candidates
}
