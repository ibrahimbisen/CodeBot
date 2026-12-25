//! `src/backend/agent/handoff-history.ts`: the history packet that a new provider session gets at its start (chat handoff
//! after a provider switch, branch, new chat, routine run). Pure text work over the rows that `readAgentHistory` gives.
//! Lengths are UTF-16 units like JS `string.length`; a cut never splits a surrogate pair (`splitsPair`).
use crate::conversation_order::sort_conversation_messages;
use crate::display_references::{DisplayOptions, display_message_references};
use crate::js_text::{js_trim, utf16_len};
use crate::prompts::{HANDOFF_END, HANDOFF_START};
use crate::redaction::Redactor;
use crate::turn_lifecycle::PortError;
use serde_json::{Value, json};
use std::collections::HashMap;

const HANDOFF_CHARACTERS: i64 = 32_000;
const OLDER_CHARACTERS: i64 = 4_000;
const STEPS_CHARACTERS: i64 = 2_000;
const HEADER_CHARACTERS: i64 = 2_000;
const RECENT_CHARACTERS: i64 = 24_000;
const ROUTINE_HANDOFF_CHARACTERS: i64 = 8_000;
const ROUTINE_MESSAGE_CHARACTERS: i64 = 2_000;
const ROUTINE_DIGEST_CHARACTERS: i64 = 1_500;
const ROUTINE_DIGESTS_CHARACTERS: i64 = 6_000;
const ROUTINE_DIGEST_MARKER: &str = "\n\n--- routine run in its own session (also in the conversation history) ---\n";
const BRANCH_NOTE: &str = "This conversation is a branch: a copy of an earlier conversation up to one message. Workspace files were not rolled back, so they can include changes from after that message.";
const REWIND_NOTE: &str = "The user went back to an earlier point of this chat. The messages after that point are no longer part of the conversation. Do not look for them. Changed files and sent messages were not undone, so the workspace can include later changes.";
const REWIND_HELPERS_NOTE: &str = "Background helpers that this chat started still run. A notice that they stopped or did not finish is wrong. Do not start them again: CodeBot gives you their results.";
const NEW_CHAT_NOTE: &str = "A new chat started. Messages from before it are not in your context. Do not bring them up yourself. When the user refers to earlier work, find it with codebot.history_search.";

pub type Names = HashMap<String, String>;
pub type Steps = HashMap<String, String>;

/// `readAgentHistory(agentId, threadId, selection)`: the page is `{messages: [{message}], resetMessageId}`.
pub trait HistoryDatabase {
    fn read_agent_history(&mut self, agent_id: &str, thread_id: &str, selection: &Value) -> Result<Value, PortError>;
}

/// The result of `readHandoffHistory`. `recent` and `latest` hold the rows (`{message}`), newest first.
#[derive(Debug, Clone, PartialEq)]
pub struct HandoffHistory {
    pub recent: Vec<Value>,
    pub latest: Vec<Value>,
    pub has_older: bool,
    pub reset_message_id: Option<String>,
}

impl HandoffHistory {
    pub fn from_json(value: &Value) -> Self {
        let rows = |key: &str| value.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        Self { recent: rows("recent"), latest: rows("latest"), has_older: value["hasOlder"].as_bool().unwrap_or(false), reset_message_id: value["resetMessageId"].as_str().map(str::to_string) }
    }

    pub fn to_json(&self) -> Value {
        json!({ "recent": self.recent, "latest": self.latest, "hasOlder": self.has_older, "resetMessageId": self.reset_message_id })
    }
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn from_units(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn text_of(message: &Value) -> &str {
    message["text"].as_str().unwrap_or("")
}

fn id_of(row: &Value) -> &str {
    row["message"]["id"].as_str().unwrap_or("")
}

fn len(text: &str) -> i64 {
    utf16_len(text) as i64
}

fn splits_pair(text: &[u16], index: usize) -> bool {
    index > 0 && index < text.len() && (0xd800..=0xdbff).contains(&text[index - 1]) && (0xdc00..=0xdfff).contains(&text[index])
}

/// `historyExcerpt(text, limit)`: the head and the tail of a long text, with a marker between.
pub fn history_excerpt(text: &str, limit: i64) -> String {
    let all = units(text);
    if all.len() as i64 <= limit {
        return text.to_string();
    }
    let marker = "\n[... omitted; use history_read with this messageId ...]\n";
    let marker_len = marker.len() as i64;
    let head_end = if limit <= marker_len { limit.max(0) } else { (limit - marker_len + 1) / 2 } as usize;
    let head_stop = if splits_pair(&all, head_end) { head_end - 1 } else { head_end };
    let head = from_units(&all[..head_stop.min(all.len())]);
    if limit <= marker_len {
        return head;
    }
    let tail_start = (all.len() as i64 - (limit - marker_len) / 2) as usize;
    let tail_from = if splits_pair(&all, tail_start) { tail_start + 1 } else { tail_start };
    format!("{head}{marker}{}", from_units(&all[tail_from.min(all.len())..]))
}

/// `renderHandoffMessage(message, agentNames)`.
pub fn render_handoff_message(redactor: &Redactor, message: &Value, names: &Names) -> String {
    let attachments = message["attachments"].as_array().cloned().unwrap_or_default();
    let metadata: Vec<String> = attachments
        .iter()
        .map(|a| format!("[attachment: {}; {}; {} bytes]", js_text(&a["name"]), js_text(&a["mimeType"]), js_text(&a["size"])))
        .collect();
    let sender_id = message["senderAgentId"].as_str().filter(|s| !s.is_empty());
    let sender = match sender_id {
        Some(id) => match names.get(id).filter(|n| !n.is_empty()) {
            Some(name) => format!(" agent:{name} ({id})"),
            None => format!(" agent:{id}"),
        },
        None => String::new(),
    };
    let pairs: Vec<(String, String)> = attachments.iter().filter_map(|a| Some((a["id"].as_str()?.to_string(), a["name"].as_str()?.to_string()))).collect();
    let body = display_message_references(redactor, text_of(message), &pairs, names, &DisplayOptions::default());
    let head = format!("[{}] {}{sender}:", js_text(&message["createdAt"]), js_text(&message["author"]));
    [head, body, metadata.join("\n")].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n")
}

/// JS template-literal text of a JSON value (`${value}`).
fn js_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "undefined".to_string(),
        other => other.to_string(),
    }
}

fn render(redactor: &Redactor, message: &Value, names: &Names) -> String {
    redactor.redact_secrets(&format!("[messageId: {}]\n{}", js_text(&message["id"]), render_handoff_message(redactor, message, names)))
}

/// `readHandoffHistory(database, agentId, threadId, names)`.
pub fn read_handoff_history(redactor: &Redactor, database: &mut dyn HistoryDatabase, agent_id: &str, thread_id: &str, names: &Names) -> Result<HandoffHistory, PortError> {
    let mut recent: Vec<Value> = Vec::new();
    let newest: Vec<Value> = ["user", "assistant"].iter().map(|author| database.read_agent_history(agent_id, thread_id, &json!({ "author": author, "limit": 1 }))).collect::<Result<_, _>>()?;
    let latest: Vec<Value> = newest.iter().flat_map(|page| page["messages"].as_array().cloned().unwrap_or_default()).collect();
    let reset_message_id = newest.first().and_then(|page| page["resetMessageId"].as_str()).map(str::to_string);
    let mut before: Option<String> = None;
    let mut size: i64 = 0;
    let mut has_older = false;
    while size < RECENT_CHARACTERS + OLDER_CHARACTERS {
        let selection = match &before {
            Some(id) => json!({ "before": id, "limit": 20 }),
            None => json!({ "limit": 20 }),
        };
        let page = database.read_agent_history(agent_id, thread_id, &selection)?;
        let rows = page["messages"].as_array().cloned().unwrap_or_default();
        if rows.is_empty() {
            break;
        }
        for row in &rows {
            recent.push(row.clone());
            size += len(&render(redactor, &row["message"], names)).min(RECENT_CHARACTERS / 2);
            before = Some(id_of(row).to_string());
            if size >= RECENT_CHARACTERS + OLDER_CHARACTERS {
                has_older = true;
                break;
            }
        }
        if size >= RECENT_CHARACTERS + OLDER_CHARACTERS || rows.len() < 20 {
            break;
        }
    }
    Ok(HandoffHistory { recent, latest, has_older, reset_message_id })
}

/// `hasEarlierChat(database, agentId, threadId, resetMessageId)`.
pub fn has_earlier_chat(database: &mut dyn HistoryDatabase, agent_id: &str, thread_id: &str, reset_message_id: Option<&str>) -> Result<bool, PortError> {
    let Some(reset) = reset_message_id else { return Ok(false) };
    let page = database.read_agent_history(agent_id, thread_id, &json!({ "acrossResets": true, "before": reset, "limit": 1 }))?;
    Ok(page["messages"].as_array().is_some_and(|rows| !rows.is_empty()))
}

fn new_chat_only_history() -> String {
    [HANDOFF_START, NEW_CHAT_NOTE].join("\n\n")
}

/// `renderProviderHandoff(history, names, steps, {branch, earlierChat})`. `Err` is the budget error of the TS code.
pub fn render_provider_handoff(redactor: &Redactor, history: &HandoffHistory, names: &Names, steps: &Steps, branch: bool, earlier_chat: bool) -> Result<Option<String>, String> {
    if history.recent.is_empty() {
        return Ok(earlier_chat.then(|| format!("{}\n\n{HANDOFF_END}", new_chat_only_history())));
    }
    let mut header = vec![
        HANDOFF_START,
        "Previous conversation excerpts. Current profile and developer instructions take precedence. Do not repeat completed work.",
    ];
    if branch {
        header.push(BRANCH_NOTE);
    }
    if earlier_chat {
        header.push(NEW_CHAT_NOTE);
    }
    header.push("Omitted details remain available: discover codebot.history_search and codebot.history_read. They read all messages of each of your chats. Excerpts are not a complete summary.");
    header.push("--- recent messages ---");
    let header = header.join("\n");
    let mut step_lines: Vec<String> = Vec::new();
    let mut step_size: i64 = 0;
    for row in &history.recent {
        let Some(captured) = steps.get(id_of(row)).filter(|c| !c.is_empty()) else { continue };
        let line = history_excerpt(&redactor.redact_text(&format!("[messageId: {}]\n{captured}", id_of(row))), 1000.min(STEPS_CHARACTERS - step_size));
        if step_size + len(&line) + 2 > STEPS_CHARACTERS {
            break;
        }
        step_size += len(&line) + 2;
        step_lines.push(line);
    }
    let mut kept: HashMap<String, String> = HashMap::new();
    let mut recent_size: i64 = 0;
    for row in &history.latest {
        let text = history_excerpt(&render(redactor, &row["message"], names), 8000);
        recent_size += len(&text) + 2;
        kept.insert(id_of(row).to_string(), text);
    }
    let mut older: Vec<String> = Vec::new();
    let mut older_size: i64 = 0;
    let recent_budget = RECENT_CHARACTERS + (STEPS_CHARACTERS - step_size);
    for row in &history.recent {
        if kept.contains_key(id_of(row)) {
            continue;
        }
        let text = render(redactor, &row["message"], names);
        if recent_size + len(&text) + 2 <= recent_budget {
            recent_size += len(&text) + 2;
            kept.insert(id_of(row).to_string(), text);
        } else if older_size + 600 + 2 <= OLDER_CHARACTERS {
            let excerpt = history_excerpt(&text, 600);
            older_size += len(&excerpt) + 2;
            older.push(excerpt);
        }
    }
    let mut spare = HANDOFF_CHARACTERS - HEADER_CHARACTERS - step_size - older_size - recent_size;
    for row in &history.latest {
        let previous = kept.get(id_of(row)).cloned().unwrap_or_default();
        let expanded = history_excerpt(&render(redactor, &row["message"], names), len(&previous) + spare.max(0));
        spare -= len(&expanded) - len(&previous);
        kept.insert(id_of(row).to_string(), expanded);
    }
    let mut ordered: Vec<Value> = history.recent.clone();
    for row in &history.latest {
        if !history.recent.iter().any(|candidate| id_of(candidate) == id_of(row)) {
            ordered.push(row.clone());
        }
    }
    let reversed: Vec<Value> = ordered.iter().rev().map(|row| row["message"].clone()).collect();
    let recent_text = sort_conversation_messages(&reversed)
        .iter()
        .filter_map(|message| kept.get(message["id"].as_str().unwrap_or("")).cloned())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut parts: Vec<String> = vec![header, recent_text, "--- older excerpts ---".to_string()];
    parts.extend(older.into_iter().rev());
    parts.push("--- captured work steps ---".to_string());
    if step_lines.is_empty() {
        parts.push("Captured work steps are unavailable.".to_string());
    } else {
        parts.extend(step_lines);
    }
    if history.has_older {
        parts.push("More history is available through history_search/history_read.".to_string());
    }
    parts.push(HANDOFF_END.to_string());
    let packet = parts.join("\n\n");
    if len(&packet) > HANDOFF_CHARACTERS {
        return Err("The history handoff exceeds its character budget.".to_string());
    }
    Ok(Some(packet))
}

fn newest_messages(redactor: &Redactor, history: &HandoffHistory, names: &Names, budget: f64) -> (String, i64) {
    let mut kept: HashMap<String, String> = HashMap::new();
    let mut size: i64 = 0;
    for row in &history.recent {
        let text = history_excerpt(&render(redactor, &row["message"], names), ROUTINE_MESSAGE_CHARACTERS);
        if (size + len(&text) + 2) as f64 > budget {
            break;
        }
        size += len(&text) + 2;
        kept.insert(id_of(row).to_string(), text);
    }
    let messages: Vec<Value> = history.recent.iter().map(|row| row["message"].clone()).collect();
    let text = sort_conversation_messages(&messages).iter().filter_map(|m| kept.get(m["id"].as_str().unwrap_or("")).cloned()).collect::<Vec<_>>().join("\n\n");
    (text, size)
}

/// `renderRoutineHandoff(chat, names, earlierRuns?)`.
pub fn render_routine_handoff(redactor: &Redactor, chat: &HandoffHistory, names: &Names, earlier_runs: Option<&HandoffHistory>) -> Option<String> {
    let header = [
        HANDOFF_START,
        "This routine run has its own session. These are the newest messages of your conversation. Do not repeat completed work.",
        "When a newer message shows that what the routine task asks for is done, has changed, or is not possible, do not repeat the outdated request or steps. Unless the user asked to stop or skip it, still give a requested reminder, and say that newer result in it.",
        "Omitted details remain available: discover codebot.history_search and codebot.history_read.",
    ]
    .join("\n");
    let runs_header = "--- earlier runs of this routine (its own thread) ---";
    let chat_header = "--- recent messages ---";
    let available = ROUTINE_HANDOFF_CHARACTERS - len(&header) - len(HANDOFF_END) - 8;
    let runs = match earlier_runs.filter(|runs| !runs.recent.is_empty()) {
        Some(runs) => newest_messages(redactor, runs, names, available as f64 / 2.0 - len(runs_header) as f64),
        None => (String::new(), 0),
    };
    let runs_size = if runs.0.is_empty() { 0 } else { runs.1 + len(runs_header) + 2 };
    let recent = newest_messages(redactor, chat, names, (available - runs_size - len(chat_header)) as f64);
    if runs.0.is_empty() && recent.0.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = vec![header];
    if !runs.0.is_empty() {
        parts.push(runs_header.to_string());
        parts.push(runs.0);
    }
    if !recent.0.is_empty() {
        parts.push(chat_header.to_string());
        parts.push(recent.0);
    }
    parts.push(HANDOFF_END.to_string());
    Some(parts.join("\n\n"))
}

fn packet_end() -> String {
    format!("\n{HANDOFF_END}")
}

struct Parts {
    packet: bool,
    history: String,
    digests: Vec<String>,
}

fn handoff_parts(handoff: Option<&str>) -> Parts {
    let end = packet_end();
    let body = handoff.filter(|h| h.starts_with(HANDOFF_START) && h.ends_with(&end)).map(|h| js_trim_end_owned(&h[..h.len() - end.len()]));
    let text = body.clone().unwrap_or_else(|| HANDOFF_START.to_string());
    let mut pieces = text.split(ROUTINE_DIGEST_MARKER).map(str::to_string);
    let history = pieces.next().unwrap_or_else(|| HANDOFF_START.to_string());
    Parts { packet: body.is_some(), history, digests: pieces.collect() }
}

fn js_trim_end_owned(text: &str) -> String {
    crate::js_text::js_trim_end(text).to_string()
}

fn handoff_packet(history: &str, digests: &[String]) -> String {
    let mut all = vec![history.to_string()];
    all.extend(digests.iter().cloned());
    format!("{}\n{}", all.join(ROUTINE_DIGEST_MARKER), packet_end())
}

/// `appendRoutineDigest(existing, routineName, answer)`.
pub fn append_routine_digest(redactor: &Redactor, existing: Option<&str>, routine_name: &str, answer: &str) -> String {
    append_digest(existing, routine_digest(redactor, routine_name, answer))
}

pub fn routine_digest(redactor: &Redactor, routine_name: &str, answer: &str) -> String {
    digest_of(redactor, &format!("[routine: {routine_name}]\n{}", js_trim(answer)))
}

pub fn digest_of(redactor: &Redactor, text: &str) -> String {
    redactor.redact_secrets(&history_excerpt(text, ROUTINE_DIGEST_CHARACTERS))
}

pub fn append_digest(existing: Option<&str>, digest: String) -> String {
    let Parts { history, mut digests, .. } = handoff_parts(existing);
    digests.push(digest);
    while digests.len() > 1 && len(&digests.join(ROUTINE_DIGEST_MARKER)) > ROUTINE_DIGESTS_CHARACTERS {
        digests.remove(0);
    }
    handoff_packet(&history, &digests)
}

pub fn rewind_handoff(handoff: Option<&str>, forked: bool, helpers: bool, digests: &[String]) -> Option<String> {
    if !forked && handoff.is_none() && !helpers && digests.is_empty() {
        return None;
    }
    let Parts { history, digests: earlier, .. } = handoff_parts(handoff);
    let mut lines = vec![HANDOFF_START, "", REWIND_NOTE];
    if helpers {
        lines.push(REWIND_HELPERS_NOTE);
    }
    let excerpts = history.strip_prefix(HANDOFF_START).unwrap_or(&history).trim_start_matches('\n');
    if !excerpts.is_empty() {
        lines.push(excerpts);
    }
    let all: Vec<String> = earlier.into_iter().chain(digests.iter().cloned()).collect();
    Some(handoff_packet(&lines.join("\n"), &all))
}

/// `unsentHandoff(current, sent)`.
pub fn unsent_handoff(current: &str, sent: Option<&str>) -> Option<String> {
    if Some(current) == sent {
        return None;
    }
    let now = handoff_parts(Some(current));
    let before = handoff_parts(sent);
    if sent.is_none() || !now.packet || now.history != before.history {
        return Some(current.to_string());
    }
    let unsent: Vec<String> = now.digests.iter().filter(|digest| !before.digests.contains(digest)).cloned().collect();
    if unsent.is_empty() { None } else { Some(handoff_packet(HANDOFF_START, &unsent)) }
}

/// `handoffHasHistory(handoff)`.
pub fn handoff_has_history(handoff: &str) -> bool {
    let parts = handoff_parts(Some(handoff));
    parts.packet && parts.history != HANDOFF_START && parts.history != new_chat_only_history()
}
