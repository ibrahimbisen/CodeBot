//! `HistoryTools` of `src/backend/agent/history-tools.ts` on the Rust host: the chat list (`threads`), the search over
//! the agent's chats (`searchAll`) and the page of one chat (`call`, `#page`). The router branch is
//! [`super::history`]; this module reads the stored conversation (`readAgentHistory`, `turnTrace`) and the agent's
//! threads (`tasks.recent`).
//!
//! Gaps: `capturedSteps` (the provider's own captured work steps) has no Rust part, so work steps come from the turn
//! trace, as the TS does when no capture is found.
use super::env::Res;
use super::history::MAIN_CHAT_TASK_ID;
use super::schema::{Z, boolean, int_range, text};
use crate::host::AgentHost;
use crate::threads::store::{ThreadListPosition, ThreadRecord};
use codebot_runtime::tools::zod::{Code, Issue, S, Seg};
use codebot_runtime::tools::{ToolError, tool_result};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;

const THREADS_RESULT_CHARACTERS: usize = 8_000;
const SEARCH_ALL_THREADS: usize = 8;
const RECENT_BATCHES: usize = 50;
const SEARCH_ALL_CHARACTERS: usize = 8_000;
const SEARCH_SCAN_ROWS: usize = 200;
const REQUEST_EXCERPT: usize = 200;
const REPLY_EXCERPT: usize = 400;
const CONVERSATION_TRACE_STEP_LIMIT: usize = 500;
const CHAT_VISUAL_ITEM_TYPE_PREFIX: &str = "visual-reply:";
const ROUTINE_QUIET_ANSWER_ITEM_TYPE: &str = "routine_quiet_answer";
const NO_MATCH_HINT: &str = "No message holds all the words. Search again with fewer or shorter words.";
const READ_CURSOR_HINT: &str = "Send nextCursor to history_read as before for older messages.";
const CURSOR_REFINE: &str = "A cursor continues the call that gave it. Send a history_search cursor with the same query, a chat list cursor with no query, and a history_read cursor to history_read as before.";
const REFERENCE_UNAVAILABLE: &str = "History reference is unavailable";

// ------------------------------------------------------------------ text helpers (UTF-16, as JavaScript)

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn from_units(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn json_len(value: &Value) -> usize {
    js_len(&serde_json::to_string(value).unwrap_or_default())
}

fn unavailable() -> ToolError {
    ToolError::Failed(crate::texts::text("error.agent.historyUnavailable"))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
}

/// `new Date(ms).toISOString()`.
fn iso(ms: i64) -> String {
    let Ok(stamp) = jiff::Timestamp::from_millisecond(ms) else { return String::new() };
    let time = jiff::tz::TimeZone::UTC.to_datetime(stamp);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        time.year(),
        time.month(),
        time.day(),
        time.hour(),
        time.minute(),
        time.second(),
        time.subsec_nanosecond() / 1_000_000
    )
}

/// `windowBound(text, now)`.
fn window_bound(text: &str, now: i64) -> Option<String> {
    if js_len(text) > 40 {
        return None;
    }
    let bytes = text.as_bytes();
    // RELATIVE_BOUND: /^(\d{1,4})([mhdw])$/
    if (2..=5).contains(&bytes.len()) && bytes[..bytes.len() - 1].iter().all(u8::is_ascii_digit) {
        let unit = match bytes[bytes.len() - 1] {
            b'm' => Some(60_000_i64),
            b'h' => Some(3_600_000),
            b'd' => Some(86_400_000),
            b'w' => Some(604_800_000),
            _ => None,
        };
        if let Some(unit) = unit {
            let count: i64 = text[..text.len() - 1].parse().ok()?;
            return Some(iso(now - count * unit));
        }
    }
    // DATE_BOUND: /^(\d{4})-(\d{2})-(\d{2})$/, local midnight.
    if bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes.iter().enumerate().all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
    {
        let year: i16 = text[0..4].parse().ok()?;
        let month: i8 = text[5..7].parse().ok()?;
        let day: i8 = text[8..10].parse().ok()?;
        let date = jiff::civil::Date::new(year, month, day).ok()?;
        let stamp = jiff::tz::TimeZone::system().to_timestamp(date.to_datetime(jiff::civil::Time::midnight())).ok()?;
        return Some(iso(stamp.as_millisecond()));
    }
    // ISO_TIME: /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}/
    let iso_time = bytes.len() >= 16
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15].iter().all(|&index| bytes[index].is_ascii_digit());
    if !iso_time {
        return None;
    }
    codebot_runtime::turn_lifecycle::util::date_parse(text).map(iso)
}

fn excerpt_text(text: &str, size: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let line_units = units(&line);
    if line_units.len() <= size {
        return line;
    }
    let cut = &line_units[..size - 1];
    let space = cut.iter().rposition(|unit| *unit == u16::from(b' '));
    let kept = match space {
        Some(space) if space > size / 2 => &cut[..space],
        _ => cut,
    };
    format!("{}…", from_units(kept))
}

fn search_terms(query: &str) -> Vec<String> {
    let lower = query.to_lowercase();
    let mut terms = Vec::new();
    let mut rest = lower.as_str();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(after) = rest.strip_prefix('"')
            && let Some(end) = after.find('"')
            && end > 0
        {
            let term = after[..end].trim();
            if !term.is_empty() {
                terms.push(term.to_string());
            }
            rest = &after[end + 1..];
            continue;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let term = rest[..end].trim_matches('"').trim();
        if !term.is_empty() {
            terms.push(term.to_string());
        }
        rest = &rest[end..];
    }
    terms
}

/// `searchMatch(text, terms)`: the first UTF-16 index of a term, `-1` when a term is missing.
fn search_match(text: &str, terms: &[String]) -> i64 {
    let lower = units(&text.to_lowercase());
    let mut first = if terms.is_empty() { 0 } else { lower.len() };
    for term in terms {
        let needle = units(term);
        let found = if needle.is_empty() {
            Some(0)
        } else {
            lower.windows(needle.len()).position(|window| window == needle.as_slice())
        };
        match found {
            Some(index) => first = first.min(index),
            None => return -1,
        }
    }
    first as i64
}

// ------------------------------------------------------------------ base64url cursors

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for index in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * index)) & 63) as usize] as char);
        }
    }
    out
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut count = 0;
    let mut out = Vec::new();
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

fn decode_json(text: &str) -> Option<Value> {
    serde_json::from_slice(&decode(text)?).ok()
}

fn bounded_id(value: Option<&Value>, max: usize) -> Option<String> {
    let text = value?.as_str()?;
    let length = js_len(text);
    (1..=max).contains(&length).then(|| text.to_string())
}

fn only_keys(record: &Map<String, Value>, keys: &[&str]) -> bool {
    record.keys().all(|key| keys.contains(&key.as_str())) && keys.iter().all(|key| record.contains_key(*key))
}

struct ListCursor {
    after: Option<String>,
    last: Option<ThreadListPosition>,
}

/// `readListCursor(text)`.
fn read_list_cursor(text: &str) -> Option<ListCursor> {
    let value = decode_json(text)?;
    let record = value.as_object()?;
    if !only_keys(record, &["version", "list", "after", "last"])
        || record.get("version") != Some(&json!(1))
        || record.get("list") != Some(&json!("threads"))
    {
        return None;
    }
    let after = match record.get("after")? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        _ => return None,
    };
    let last = match record.get("last")? {
        Value::Null => None,
        Value::Object(last) => {
            if !only_keys(last, &["updatedAt", "threadId"]) {
                return None;
            }
            Some(ThreadListPosition {
                updated_at: bounded_id(last.get("updatedAt"), 512)?,
                thread_id: bounded_id(last.get("threadId"), 512)?,
            })
        }
        _ => return None,
    };
    Some(ListCursor { after, last })
}

fn list_cursor(after: Option<&str>, last: Option<(&str, &str)>) -> String {
    let value = json!({
        "version": 1,
        "list": "threads",
        "after": after,
        "last": last.map(|(updated_at, thread_id)| json!({ "updatedAt": updated_at, "threadId": thread_id })),
    });
    encode(serde_json::to_string(&value).unwrap_or_default().as_bytes())
}

struct Cursor {
    thread_id: String,
    reset_message_id: Option<String>,
    anchor_message_id: String,
    query: Option<String>,
}

/// `readCursor(text)` (`decodeCursor` without the throw).
fn read_cursor(text: &str) -> Option<Cursor> {
    let value = decode_json(text)?;
    let record = value.as_object()?;
    if !only_keys(record, &["version", "threadId", "resetMessageId", "anchorMessageId", "query"])
        || record.get("version") != Some(&json!(1))
    {
        return None;
    }
    let reset_message_id = match record.get("resetMessageId")? {
        Value::Null => None,
        other => Some(bounded_id(Some(other), 512)?),
    };
    let query = match record.get("query")? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        _ => return None,
    };
    Some(Cursor {
        thread_id: bounded_id(record.get("threadId"), 512)?,
        reset_message_id,
        anchor_message_id: bounded_id(record.get("anchorMessageId"), 512)?,
        query,
    })
}

/// `historyCursorThread(text)`.
pub fn history_cursor_thread(cursor: Option<&Value>) -> Option<String> {
    let text = bounded_id(cursor, 4096)?;
    read_cursor(&text).map(|cursor| cursor.thread_id)
}

// ------------------------------------------------------------------ schemas

fn trimmed_text(max: Option<usize>) -> Z {
    Z::S(S::Str { trim: true, min: None, max, pattern: None })
}

fn after_valid(value: &Value) -> bool {
    value.as_str().is_some_and(|text| window_bound(text, now_ms()).is_some())
}

fn search_cursor_valid(value: &Value) -> bool {
    let Some(cursor) = value.get("cursor").and_then(Value::as_str) else { return true };
    if read_list_cursor(cursor).is_none() {
        value.get("query").is_some()
    } else {
        value.get("query").is_none() && value.get("taskId").is_none()
    }
}

fn search_schema() -> Z {
    let shape = Z::strict(vec![
        ("taskId", text(1, 512).opt()),
        ("query", trimmed_text(Some(200)).opt()),
        ("after", trimmed_text(None).refine(after_valid, "Use 24h, 7d, a date or an ISO time.").opt()),
        ("cursor", text(1, 4096).opt()),
        ("limit", int_range(1.0, 10.0).opt()),
    ]);
    Z::Refine(Box::new(shape), search_cursor_valid, CURSOR_REFINE, &["cursor"])
}

fn read_valid(value: &Value) -> bool {
    let has = |key: &str| value.get(key).is_some();
    let message = value.get("messageId").and_then(Value::as_str).is_some_and(|id| !id.is_empty());
    let steps = value.get("includeWorkSteps") == Some(&Value::Bool(true));
    !(message && value.get("before").and_then(Value::as_str).is_some_and(|before| !before.is_empty()))
        && (!has("offset") || message)
        && (!has("workStepsOffset") || (message && steps))
}

fn read_schema() -> Z {
    let shape = Z::strict(vec![
        ("taskId", text(1, 512).opt()),
        ("messageId", text(1, 512).opt()),
        ("before", text(1, 4096).opt()),
        ("offset", int_range(0.0, 9_007_199_254_740_991.0).opt()),
        ("limit", int_range(1.0, 20.0).opt()),
        ("includeWorkSteps", boolean().opt()),
        ("workStepsOffset", int_range(0.0, 9_007_199_254_740_991.0).opt()),
    ]);
    Z::Refine(Box::new(shape), read_valid, "Invalid input", &[])
}

fn parse_search(args: &Value) -> Res<Value> {
    let empty = json!({});
    let value = if args.is_null() { &empty } else { args };
    search_schema().safe_parse(Some(value)).map_err(ToolError::Invalid)
}

fn parse_read(args: &Value) -> Res<Value> {
    let empty = json!({});
    let value = if args.is_null() { &empty } else { args };
    read_schema().safe_parse(Some(value)).map_err(|mut issues| {
        for found in &mut issues {
            let cursor_key = found.code == Code::UnrecognizedKeys
                && found
                    .fields
                    .iter()
                    .any(|(key, keys)| *key == "keys" && keys.as_array().is_some_and(|keys| keys.contains(&json!("cursor"))));
            if cursor_key {
                found.message = format!("There is no cursor argument. {READ_CURSOR_HINT}");
            }
        }
        ToolError::Invalid(issues)
    })
}

fn unknown_reference(argument: &str, input: &str) -> ToolError {
    let message = if argument == "before" {
        "Use nextCursor or a messageId from an earlier answer of this chat. For another chat, send its taskId again."
    } else {
        "This chat has no such message. Use a messageId from an earlier answer of this chat, or the Message ID of a teammate request. For another chat, send its taskId again."
    };
    ToolError::Invalid(vec![Issue {
        path: vec![Seg::Key(argument.to_string())],
        code: Code::InvalidFormat,
        message: message.to_string(),
        string_too_big: None,
        fields: vec![("code", json!("custom")), ("input", json!(input))],
    }])
}

// ------------------------------------------------------------------ the service

fn s<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn failed(error: crate::error::AgentError) -> ToolError {
    ToolError::Failed(error.message)
}

struct History<'a> {
    host: &'a Arc<AgentHost>,
}

impl History<'_> {
    fn redact(&self, text: &str) -> String {
        crate::service_parts::mcp::redact_for_agent(self.host, &codebot_runtime::redaction::redact_secrets(text))
    }

    fn read_history(&self, agent_id: &str, thread_id: &str, selection: &Value) -> Result<Value, String> {
        let store = self.host.store().map_err(|error| error.message)?;
        store
            .database()
            .with(|db| codebot_db::thread_misc::read_agent_history(db.connection(), agent_id, thread_id, selection))
            .map_err(|error| error.message)
    }

    fn turn_trace(&self, thread_id: &str, turn_id: &str) -> Res<Option<Value>> {
        let store = self.host.store().map_err(failed)?;
        store.database().with(|db| codebot_db::thread_misc::turn_trace(db.connection(), thread_id, turn_id)).map_err(failed)
    }

    fn main_thread_id(&self, agent_id: &str) -> Res<Option<String>> {
        let store = self.host.store().map_err(failed)?;
        Ok(store
            .list()
            .into_iter()
            .find(|agent| crate::store::agent::id(agent) == agent_id)
            .and_then(|agent| agent.get("threadId").and_then(Value::as_str).map(str::to_string)))
    }

    fn recent(&self, agent_id: &str, after: Option<&str>, limit: usize, last: Option<&ThreadListPosition>) -> Res<Vec<ThreadRecord>> {
        crate::threads::tasks::recent(self.host, agent_id, after, limit, last).map_err(failed)
    }

    /// [`History::recent`] with only the threads that `allow` accepts. A dropped thread sets `left_out`.
    fn recent_readable(
        &self,
        agent_id: &str,
        after: Option<&str>,
        want: usize,
        last: Option<&ThreadListPosition>,
        allow: &dyn Fn(&str) -> bool,
        left_out: &mut bool,
    ) -> Res<Vec<ThreadRecord>> {
        readable_page(want, last, allow, left_out, |position| self.recent(agent_id, after, want, position))
    }

    fn latest(&self, agent_id: &str, thread_id: &str, author: &str) -> Res<Option<Value>> {
        let page = self
            .read_history(agent_id, thread_id, &json!({ "author": author, "acrossResets": true, "limit": 1 }))
            .map_err(ToolError::Failed)?;
        Ok(page.pointer("/messages/0/message").cloned())
    }

    /// `entry(taskId, threadId, record)` of `threads`.
    fn thread_entry(&self, agent_id: &str, current: &str, task_id: &str, thread_id: &str, record: Option<&ThreadRecord>) -> Res<Value> {
        let request = self.latest(agent_id, thread_id, "user")?;
        let reply = self.latest(agent_id, thread_id, "assistant")?;
        let mut activity: Vec<String> =
            [&request, &reply].iter().filter_map(|message| message.as_ref().and_then(|m| s(m, "createdAt")).map(str::to_string)).collect();
        if activity.is_empty()
            && let Some(record) = record
        {
            activity.push(record.updated_at.clone());
        }
        activity.sort();
        let kind = match record {
            None => Some("chat"),
            Some(record) if record.routine_id.is_some() => Some("routine"),
            Some(record) if record.branch.is_some() => Some("branch"),
            Some(_) => None,
        };
        let title = match record {
            Some(record) => excerpt_text(&self.redact(&record.title), REQUEST_EXCERPT),
            None => "Main chat".to_string(),
        };
        let last_request = request.as_ref().map(|m| excerpt_text(&self.redact(s(m, "text").unwrap_or_default()), REQUEST_EXCERPT));
        let mut entry = Map::new();
        entry.insert("taskId".into(), json!(task_id));
        entry.insert("title".into(), json!(title));
        if let Some(kind) = kind {
            entry.insert("kind".into(), json!(kind));
        }
        if record.is_some_and(|record| record.closed_at.as_deref().is_some_and(|at| !at.is_empty())) {
            entry.insert("archived".into(), json!(true));
        }
        if thread_id == current {
            entry.insert("current".into(), json!(true));
        }
        if let Some(outcome) = record.and_then(|record| record.outcome.as_deref()).filter(|outcome| !outcome.is_empty()) {
            entry.insert("outcome".into(), json!(outcome));
        }
        entry.insert("lastActivityAt".into(), activity.last().map_or(Value::Null, |at| json!(at)));
        if let Some(last_request) = last_request.filter(|text| !text.is_empty() && *text != title) {
            entry.insert("lastRequest".into(), json!(last_request));
        }
        if let Some(reply) = &reply {
            entry.insert("lastReply".into(), json!(excerpt_text(&self.redact(s(reply, "text").unwrap_or_default()), REPLY_EXCERPT)));
        }
        Ok(Value::Object(entry))
    }

    /// `threads(agentId, currentThreadId, args)`.
    fn threads(&self, agent_id: &str, current: &str, args: &Value, readable: Option<&dyn Fn(&str) -> bool>) -> Res<Value> {
        let allow = |thread: &str| thread == current || readable.is_none_or(|readable| readable(thread));
        let mut left_out = false;
        let input = parse_search(args)?;
        if input.get("query").is_some() || input.get("taskId").is_some() {
            return Err(unavailable());
        }
        let cursor = s(&input, "cursor").and_then(read_list_cursor);
        let now = now_ms();
        let after = match &cursor {
            Some(cursor) => cursor.after.clone(),
            None => s(&input, "after").and_then(|after| window_bound(after, now)),
        };
        let limit = input.get("limit").and_then(Value::as_u64).unwrap_or(8) as usize;
        let shown = |entry: &Value| match &after {
            None => true,
            Some(after) => s(entry, "lastActivityAt").unwrap_or("") >= after.as_str(),
        };
        let main_thread = if input.get("cursor").is_none() { self.main_thread_id(agent_id)? } else { None };
        let main = match &main_thread {
            Some(thread) if allow(thread) => Some(self.thread_entry(agent_id, current, MAIN_CHAT_TASK_ID, thread, None)?),
            Some(_) => {
                left_out = true;
                None
            }
            None => None,
        };
        let main = main.filter(|entry| shown(entry));
        let records = self.recent_readable(
            agent_id,
            after.as_deref(),
            limit + 1,
            cursor.as_ref().and_then(|cursor| cursor.last.as_ref()),
            &allow,
            &mut left_out,
        )?;
        let take = limit.saturating_sub(usize::from(main.is_some()));
        let mut page: Vec<(&ThreadRecord, Value)> = Vec::new();
        for record in records.iter().take(take) {
            page.push((record, self.thread_entry(agent_id, current, &record.task_id, &record.thread_id, Some(record))?));
        }
        let mut more = records.len() > page.len();
        let answer = |page: &[(&ThreadRecord, Value)], more: bool| {
            let mut threads: Vec<Value> = main.iter().cloned().collect();
            threads.extend(page.iter().map(|(_, entry)| entry.clone()).filter(|entry| shown(entry)));
            threads.sort_by(|left, right| {
                s(right, "lastActivityAt").unwrap_or("").cmp(s(left, "lastActivityAt").unwrap_or(""))
            });
            let mut result = Map::new();
            result.insert("now".into(), json!(iso(now)));
            result.insert(
                "timeZone".into(),
                json!(jiff::tz::TimeZone::system().iana_name().filter(|name| !name.is_empty()).unwrap_or("UTC")),
            );
            result.insert("threads".into(), Value::Array(threads));
            result.insert("more".into(), json!(more));
            if more {
                let last = page.last().map(|(record, _)| (record.updated_at.as_str(), record.thread_id.as_str()));
                result.insert("nextCursor".into(), json!(list_cursor(after.as_deref(), last)));
            }
            result.insert(
                "next".into(),
                json!(if more {
                    "Send nextCursor as cursor, with no query, for older chats. history_read with a taskId reads one."
                } else {
                    "history_read with a taskId reads one."
                }),
            );
            tool_result(&Value::Object(result))
        };
        let mut result = answer(&page, more);
        while json_len(&result) > THREADS_RESULT_CHARACTERS && page.len() > usize::from(main.is_none()) {
            page.pop();
            more = true;
            result = answer(&page, more);
        }
        Ok(if left_out { super::share::with_left_out(result) } else { result })
    }

    /// `#conversations(agentId, after, limit)`.
    fn conversations(
        &self,
        agent_id: &str,
        after: Option<&str>,
        limit: usize,
        allow: &dyn Fn(&str) -> bool,
        left_out: &mut bool,
    ) -> Res<Vec<(Option<String>, String, bool)>> {
        let mut out = Vec::new();
        if let Some(main) = self.main_thread_id(agent_id)? {
            if allow(&main) {
                out.push((Some(MAIN_CHAT_TASK_ID.to_string()), main, false));
            } else {
                *left_out = true;
            }
        }
        for record in self.recent_readable(agent_id, after, limit, None, allow, left_out)? {
            out.push((Some(record.task_id), record.thread_id, true));
        }
        Ok(out)
    }

    /// `searchAll(agentId, currentThreadId, args)`.
    async fn search_all(
        &self,
        agent_id: &str,
        current: &str,
        args: &Value,
        readable: Option<&dyn Fn(&str) -> bool>,
    ) -> Res<Value> {
        let input = parse_search(args)?;
        let Some(query) = s(&input, "query").map(str::to_string) else { return Err(unavailable()) };
        if input.get("taskId").is_some() || input.get("cursor").is_some() {
            return Err(unavailable());
        }
        let after_text = s(&input, "after").map(str::to_string);
        let after = after_text.as_deref().and_then(|after| window_bound(after, now_ms()));
        let limit = input.get("limit").and_then(Value::as_u64).unwrap_or(5) as usize;
        let allow = |thread: &str| thread == current || readable.is_none_or(|readable| readable(thread));
        let mut left_out = false;
        let conversations = self.conversations(agent_id, after.as_deref(), SEARCH_ALL_THREADS, &allow, &mut left_out)?;
        let mut ordered: Vec<(Option<String>, String)> = Vec::new();
        ordered.extend(conversations.iter().filter(|c| c.1 == current).map(|c| (c.0.clone(), c.1.clone())));
        ordered.extend(conversations.iter().filter(|c| c.1 != current).map(|c| (c.0.clone(), c.1.clone())));
        if !ordered.iter().any(|(_, thread)| thread == current) {
            ordered.insert(0, (None, current.to_string()));
        }
        let mut messages: Vec<Value> = Vec::new();
        let mut next_cursor: Option<String> = None;
        let mut more = conversations.iter().filter(|c| c.2).count() >= SEARCH_ALL_THREADS;
        let mut next = "nextCursor continues this chat; a taskId searches another one further.".to_string();
        let build = |messages: &[Value], next_cursor: &Option<String>, more: bool, next: &str| {
            let mut result = Map::new();
            result.insert("messages".into(), Value::Array(messages.to_vec()));
            if let Some(cursor) = next_cursor {
                result.insert("nextCursor".into(), json!(cursor));
            }
            result.insert("more".into(), json!(more));
            result.insert("next".into(), json!(next));
            Value::Object(result)
        };
        for (task_id, thread_id) in &ordered {
            if messages.len() == limit {
                more = true;
                break;
            }
            let is_current = thread_id == current;
            let mut read = Map::new();
            read.insert("query".into(), json!(query));
            read.insert("limit".into(), json!(limit - messages.len()));
            if let Some(after) = &after_text {
                read.insert("after".into(), json!(after));
            }
            let page = self.page(agent_id, thread_id, "history_search", &Value::Object(read)).await;
            let page = match page {
                Ok(page) => page,
                Err(error) if is_current => return Err(error),
                Err(_) => continue,
            };
            if let Some(cursor) = page.get("nextCursor").and_then(Value::as_str) {
                more = true;
                if is_current {
                    next_cursor = Some(cursor.to_string());
                }
            }
            for message in page.get("messages").and_then(Value::as_array).cloned().unwrap_or_default() {
                match task_id {
                    Some(task) if !is_current => {
                        let mut entry = Map::new();
                        entry.insert("taskId".into(), json!(task));
                        if let Value::Object(fields) = message {
                            entry.extend(fields);
                        }
                        messages.push(Value::Object(entry));
                    }
                    _ => messages.push(message),
                }
            }
            let mut cut = false;
            while json_len(&tool_result(&build(&messages, &next_cursor, more, &next))) > SEARCH_ALL_CHARACTERS
                && messages.len() > 1
            {
                messages.pop();
                cut = true;
            }
            if cut {
                more = true;
                break;
            }
        }
        if messages.is_empty() && !more {
            next = format!("{NO_MATCH_HINT} {next}");
        }
        let result = tool_result(&build(&messages, &next_cursor, more, &next));
        Ok(if left_out { super::share::with_left_out(result) } else { result })
    }

    /// `pageText(attachmentId)`: the text of a visual reply page.
    async fn page_text(&self, attachment_id: &str) -> Option<String> {
        let file = self.host.mailbox().resolve_attachment(attachment_id, crate::mailbox::Io::Spawn).await.ok()??;
        let html = tokio::fs::read_to_string(&file.path).await.ok()?;
        Some(visual_page_text(&html))
    }

    /// `#page(agentId, threadId, tool, args)`.
    async fn page(&self, agent_id: &str, thread_id: &str, tool: &str, args: &Value) -> Res<Value> {
        let search = if tool == "history_search" { Some(parse_search(args)?) } else { None };
        let read = if search.is_none() { Some(parse_read(args)?) } else { None };
        let query = search.as_ref().and_then(|search| s(search, "query")).map(str::to_string);
        if search.is_some() && query.is_none() {
            return Err(unavailable());
        }
        let terms = query.as_deref().map(search_terms).unwrap_or_default();
        let after = search.as_ref().and_then(|search| s(search, "after")).and_then(|after| window_bound(after, now_ms()));
        let field = |key: &str| search.as_ref().or(read.as_ref()).and_then(|args| args.get(key)).cloned();
        let limit = field("limit").and_then(|limit| limit.as_u64()).map_or(if search.is_some() { 5 } else { 10 }, |l| l as usize);
        let read_message_id = read.as_ref().and_then(|read| s(read, "messageId")).map(str::to_string);
        let read_before = read.as_ref().and_then(|read| s(read, "before")).map(str::to_string);
        let cursor = match search.as_ref().and_then(|search| s(search, "cursor")) {
            Some(text) => Some(read_cursor(text).ok_or_else(unavailable)?),
            None => read_before.as_deref().and_then(read_cursor),
        };
        let before_message_id = if cursor.is_none() { read_before.clone() } else { None };
        if let Some(cursor) = &cursor
            && (cursor.thread_id != thread_id || cursor.query != query)
        {
            return Err(unavailable());
        }
        let scan_limit = if search.is_some() { SEARCH_SCAN_ROWS } else { limit };
        let mut selection = Map::new();
        selection.insert("outgoing".into(), json!(true));
        selection.insert("acrossResets".into(), json!(true));
        selection.insert("limit".into(), json!(if read_message_id.is_some() { 1 } else { scan_limit + 1 }));
        if let Some(cursor) = &cursor {
            selection.insert("before".into(), json!(cursor.anchor_message_id));
        } else if let Some(before) = &before_message_id {
            selection.insert("before".into(), json!(before));
        }
        if let Some(message_id) = &read_message_id {
            selection.insert("messageId".into(), json!(message_id));
        }
        let page = match self.read_history(agent_id, thread_id, &Value::Object(selection)) {
            Ok(page) => page,
            Err(message) if message.contains(REFERENCE_UNAVAILABLE) => {
                if let Some(id) = &read_message_id {
                    return Err(unknown_reference("messageId", id));
                }
                if let Some(id) = &before_message_id {
                    return Err(unknown_reference("before", id));
                }
                return Err(ToolError::Failed(message));
            }
            Err(message) => return Err(ToolError::Failed(message)),
        };
        let reset = page.get("resetMessageId").and_then(Value::as_str).map(str::to_string);
        if let Some(cursor) = &cursor
            && cursor.reset_message_id != reset
        {
            return Err(unavailable());
        }
        let next_cursor_for = |message_id: &str| {
            let value = json!({
                "version": 1,
                "threadId": thread_id,
                "resetMessageId": reset,
                "anchorMessageId": message_id,
                "query": query,
            });
            encode(serde_json::to_string(&value).unwrap_or_default().as_bytes())
        };
        let mut messages: Vec<Value> = Vec::new();
        let mut next_cursor: Option<String> = None;
        let with_next = read.is_some();
        let build = |messages: &[Value], next_cursor: &Option<String>, keep_next: bool| {
            let mut result = Map::new();
            result.insert("messages".into(), Value::Array(messages.to_vec()));
            result.insert("nextCursor".into(), next_cursor.as_ref().map_or(Value::Null, |cursor| json!(cursor)));
            result.insert("order".into(), json!("newest-first"));
            if keep_next {
                result.insert("next".into(), json!(READ_CURSOR_HINT));
            }
            Value::Object(result)
        };
        let maximum = if search.is_some() { 8000 } else { 16000 };
        let include_steps = read.as_ref().is_some_and(|read| read.get("includeWorkSteps") == Some(&Value::Bool(true)));
        let mut traces: HashMap<String, Option<String>> = HashMap::new();
        let rows = page.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut more = rows.len() > scan_limit;
        for row in rows.iter().take(scan_limit) {
            if messages.len() == limit {
                more = true;
                break;
            }
            let message = row.get("message").cloned().unwrap_or(Value::Null);
            let message_id = s(&message, "id").unwrap_or_default().to_string();
            let created_at = s(&message, "createdAt").unwrap_or_default().to_string();
            if let Some(after) = &after
                && created_at.as_str() < after.as_str()
            {
                more = false;
                break;
            }
            let visual = visual_attachment(&message);
            let page_text = match (&visual, &read_message_id) {
                (Some(id), Some(_)) => self.page_text(id).await,
                _ => None,
            };
            let raw = s(&message, "text").unwrap_or_default();
            let text = self.redact(&match &page_text {
                Some(page) => format!("{raw}\n\n{page}"),
                None => raw.to_string(),
            });
            let text_units = units(&text);
            let found = search_match(&text, &terms);
            if found < 0 {
                next_cursor = Some(next_cursor_for(&message_id));
                continue;
            }
            let mut offset = field("offset").and_then(|offset| offset.as_u64()).unwrap_or(0) as usize;
            if offset > text_units.len() {
                return Err(unavailable());
            }
            if search.is_some() {
                offset = (found as usize).saturating_sub(100);
            }
            let size = if search.is_some() { 400 } else { 12000 };
            let end = (offset + size).min(text_units.len());
            let excerpt_units = &text_units[offset.min(end)..end];
            let excerpt = from_units(excerpt_units);
            let sent_to = message
                .get("exchange")
                .filter(|exchange| s(exchange, "direction") == Some("outgoing"))
                .and_then(|exchange| exchange.get("recipientAgentIds"))
                .cloned();
            let answered_by = message.pointer("/uiBlock/state/respondedBy").filter(|value| value.is_object());
            let mut entry = Map::new();
            entry.insert("messageId".into(), json!(message_id));
            entry.insert(
                "author".into(),
                if sent_to.is_some() { json!("assistant") } else { message.get("author").cloned().unwrap_or(Value::Null) },
            );
            if let Some(sent_to) = &sent_to {
                entry.insert("sentTo".into(), sent_to.clone());
            }
            entry.insert("createdAt".into(), json!(created_at));
            if let Some(answered_by) = answered_by {
                entry.insert(
                    "answeredBy".into(),
                    json!({ "id": answered_by.get("id"), "name": self.redact(s(answered_by, "name").unwrap_or_default()) }),
                );
            }
            if row.get("beforeReset") == Some(&Value::Bool(true)) {
                entry.insert("beforeNewChat".into(), json!(true));
            }
            entry.insert("text".into(), json!(excerpt));
            entry.insert("offset".into(), json!(offset));
            entry.insert(
                "nextOffset".into(),
                if offset + excerpt_units.len() < text_units.len() { json!(offset + excerpt_units.len()) } else { Value::Null },
            );
            entry.insert("totalCharacters".into(), json!(text_units.len()));
            let attachments: Vec<Value> = if search.is_some() {
                Vec::new()
            } else {
                message
                    .get("attachments")
                    .and_then(Value::as_array)
                    .map(|files| {
                        files
                            .iter()
                            .map(|file| {
                                json!({
                                    "id": file.get("id"),
                                    "name": self.redact(s(file, "name").unwrap_or_default()),
                                    "mimeType": self.redact(s(file, "mimeType").unwrap_or_default()),
                                    "size": file.get("size"),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            entry.insert("attachments".into(), Value::Array(attachments));
            if visual.is_some() && read_message_id.is_none() {
                entry.insert(
                    "page".into(),
                    json!("history_read with this messageId, and the taskId of this entry if it has one, gives the page text."),
                );
            }
            if s(&message, "itemType") == Some(ROUTINE_QUIET_ANSWER_ITEM_TYPE) {
                entry.insert(
                    "quiet".into(),
                    json!("Ended with nothing to report: no notification. The chat folds it under its run or update; the phone app does not show it."),
                );
            }
            if include_steps {
                // `capturedSteps` has no Rust part: the turn trace gives the steps.
                let steps = match s(&message, "turnId") {
                    Some(turn_id) => {
                        if !traces.contains_key(turn_id) {
                            let trace = self.turn_trace(thread_id, turn_id)?;
                            traces.insert(turn_id.to_string(), trace.as_ref().and_then(trace_steps));
                        }
                        traces.get(turn_id).cloned().flatten()
                    }
                    None => None,
                };
                let step_text = units(&self.redact(steps.as_deref().unwrap_or("Captured work steps are unavailable.")));
                let step_offset = field("workStepsOffset").and_then(|offset| offset.as_u64()).unwrap_or(0) as usize;
                if step_offset > step_text.len() {
                    return Err(unavailable());
                }
                let mut size = 4000.min(step_text.len() - step_offset);
                while json_len(&json!(serde_json::to_string(&json!(from_units(&step_text[step_offset..step_offset + size]))).unwrap_or_default())) > 6000 {
                    size /= 2;
                }
                entry.insert("workSteps".into(), json!(from_units(&step_text[step_offset..step_offset + size])));
                entry.insert("workStepsOffset".into(), json!(step_offset));
                entry.insert(
                    "nextWorkStepsOffset".into(),
                    if step_offset + size < step_text.len() { json!(step_offset + size) } else { Value::Null },
                );
            }
            messages.push(Value::Object(entry));
            next_cursor = Some(next_cursor_for(&message_id));
            if json_len(&tool_result(&build(&messages, &next_cursor, with_next))) > maximum {
                if messages.len() > 1 {
                    messages.pop();
                    let last = messages.last().and_then(|m| s(m, "messageId")).unwrap_or(&message_id).to_string();
                    next_cursor = Some(next_cursor_for(&last));
                    more = true;
                    break;
                }
                let Some(Value::Object(entry)) = messages.last_mut() else { break };
                let omitted = entry.get("attachments").and_then(Value::as_array).map_or(0, Vec::len);
                entry.insert("attachments".into(), json!([]));
                entry.insert("attachmentsOmitted".into(), json!(omitted));
                let original = excerpt_units.to_vec();
                let (mut low, mut high) = (0usize, original.len());
                while low < high {
                    let mid = (low + high).div_ceil(2);
                    if let Some(Value::Object(entry)) = messages.last_mut() {
                        entry.insert("text".into(), json!(from_units(&original[..mid])));
                        entry.insert("nextOffset".into(), json!(offset + mid));
                    }
                    if json_len(&tool_result(&build(&messages, &next_cursor, with_next))) <= maximum {
                        low = mid;
                    } else {
                        high = mid - 1;
                    }
                }
                if let Some(Value::Object(entry)) = messages.last_mut() {
                    entry.insert("text".into(), json!(from_units(&original[..low])));
                    entry.insert(
                        "nextOffset".into(),
                        if offset + low < text_units.len() { json!(offset + low) } else { Value::Null },
                    );
                }
            }
        }
        if !more {
            next_cursor = None;
        }
        let keep_next = with_next && next_cursor.is_some();
        for entry in &messages {
            let id = s(entry, "messageId").unwrap_or_default();
            let checked = self
                .read_history(agent_id, thread_id, &json!({ "messageId": id, "outgoing": true, "acrossResets": true, "limit": 1 }))
                .map_err(ToolError::Failed)?;
            let checked_rows = checked.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
            let original = rows.iter().find(|row| row.pointer("/message/id").and_then(Value::as_str) == Some(id));
            if checked.get("resetMessageId").and_then(Value::as_str).map(str::to_string) != reset
                || checked_rows.len() != 1
                || read_content(checked_rows[0].get("message")) != read_content(original.and_then(|row| row.get("message")))
            {
                return Err(unavailable());
            }
        }
        let result = build(&messages, &next_cursor, keep_next);
        if json_len(&tool_result(&result)) > maximum {
            return Err(unavailable());
        }
        Ok(result)
    }
}

/// `readContent(message)`: the message without the deliveries of its exchange.
fn read_content(message: Option<&Value>) -> String {
    let mut message = message.cloned().unwrap_or(Value::Null);
    if let Some(exchange) = message.get_mut("exchange").filter(|exchange| exchange.is_object()) {
        exchange["deliveries"] = json!([]);
    }
    serde_json::to_string(&message).unwrap_or_default()
}

/// The attachment id of `chatVisualReply(message)`.
fn visual_attachment(message: &Value) -> Option<String> {
    if !s(message, "itemType").is_some_and(|kind| kind.starts_with(CHAT_VISUAL_ITEM_TYPE_PREFIX)) {
        return None;
    }
    match message.get("attachments").and_then(Value::as_array).map(Vec::as_slice) {
        Some([only]) => {
            let mime = s(only, "mimeType").unwrap_or_default();
            let base = mime.split(';').next().unwrap_or("").trim().to_lowercase();
            (base == "text/html").then(|| s(only, "id").unwrap_or_default().to_string())
        }
        _ => None,
    }
}

/// `traceSteps(trace)`.
fn trace_steps(trace: &Value) -> Option<String> {
    let all = trace.get("steps").and_then(Value::as_array)?;
    let steps: Vec<String> = all
        .iter()
        .filter(|step| s(step, "kind") == Some("tool"))
        .map(|step| {
            let status = if step.get("failed") == Some(&Value::Bool(true)) {
                "failed"
            } else if step.get("endedAt").is_none_or(Value::is_null) {
                "unfinished"
            } else {
                "completed"
            };
            let name = match s(step, "command").filter(|command| !command.is_empty()) {
                Some(command) => format!("$ {command}"),
                None => format!("tool {}", s(step, "text").filter(|text| !text.is_empty()).unwrap_or("step")),
            };
            let mut lines = vec![format!("{name} ({status})")];
            if let Some(error) = s(step, "error").filter(|error| !error.is_empty()) {
                lines.push(error.to_string());
            }
            lines.join("\n")
        })
        .collect();
    if steps.is_empty() {
        return None;
    }
    let mut lines = vec!["[work steps]".to_string()];
    lines.extend(steps);
    if all.len() >= CONVERSATION_TRACE_STEP_LIMIT {
        lines.push("(later steps left out)".into());
    }
    lines.push("[end work steps]".into());
    Some(lines.join("\n"))
}

/// `visualPageText(html)`.
pub fn visual_page_text(html: &str) -> String {
    const CELLS: [&str; 2] = ["td", "th"];
    const BLOCKS: &str = "p div br hr li ul ol dl dt dd tr table h1 h2 h3 h4 h5 h6 section article header footer main aside nav blockquote pre figure figcaption details summary text";
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut parts = String::new();
    let mut index = 0;
    while index < html.len() {
        let Some(open) = html[index..].find('<').map(|at| at + index) else { break };
        parts.push_str(&html[index..open]);
        index = html.len();
        if html[open..].starts_with("<!--") {
            if let Some(end) = html[open + 4..].find("-->") {
                index = open + 4 + end + 3;
            }
            continue;
        }
        let rest = &bytes[open + 1..];
        let rest = rest.strip_prefix(b"/").unwrap_or(rest);
        let name_len = if rest.first().is_some_and(u8::is_ascii_alphabetic) {
            rest.iter().take_while(|b| b.is_ascii_alphanumeric()).count()
        } else {
            0
        };
        let name = (name_len > 0).then(|| String::from_utf8_lossy(&rest[..name_len]).to_ascii_lowercase());
        let next = bytes.get(open + 1).copied();
        if name.is_none() && next != Some(b'!') && next != Some(b'?') {
            parts.push('<');
            index = open + 1;
            continue;
        }
        let close = if name.is_some() {
            let mut quote = 0u8;
            let mut found = None;
            for (at, &byte) in bytes.iter().enumerate().skip(open + 1) {
                if quote != 0 {
                    if byte == quote {
                        quote = 0;
                    }
                } else if byte == b'"' || byte == b'\'' {
                    quote = byte;
                } else if byte == b'>' {
                    found = Some(at);
                    break;
                }
            }
            found
        } else {
            html[open..].find('>').map(|at| at + open)
        };
        let Some(close) = close else { continue };
        index = close + 1;
        let Some(name) = name else { continue };
        let closing = next == Some(b'/');
        let hidden = !closing && matches!(name.as_str(), "script" | "style" | "template" | "head");
        if hidden {
            let end = if name == "head" {
                let tag = lower[index..].find("</head").map(|at| {
                    let after = index + at + 6;
                    let rest = &lower[after..];
                    let spaces = rest.len() - rest.trim_start().len();
                    rest[spaces..].starts_with('>').then_some(after + spaces + 1)
                });
                let body = lower[index..].find("<body").map(|at| index + at);
                match (tag.flatten(), body) {
                    (Some(tag), Some(body)) => Some(tag.min(body)),
                    (tag, body) => tag.or(body),
                }
            } else {
                let needle = format!("</{name}");
                lower[index..].find(&needle).and_then(|at| {
                    let after = index + at + needle.len();
                    let rest = &lower[after..];
                    let spaces = rest.len() - rest.trim_start().len();
                    rest[spaces..].starts_with('>').then_some(after + spaces + 1)
                })
            };
            index = end.unwrap_or(html.len());
        } else if CELLS.contains(&name.as_str()) {
            parts.push(' ');
        } else if BLOCKS.split(' ').any(|block| block == name) {
            parts.push('\n');
        }
    }
    if index < html.len() {
        parts.push_str(&html[index..]);
    }
    let decoded = decode_entities(&parts);
    let text = decoded
        .split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() { html.trim().to_string() } else { text }
}

fn decode_entities(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let end = tail.find(';').filter(|end| *end <= 9);
        let replaced = end.and_then(|end| {
            let name = tail[..end].to_ascii_lowercase();
            let value = if let Some(hex) = name.strip_prefix("#x") {
                (1..=6).contains(&hex.len()).then(|| u32::from_str_radix(hex, 16).ok()).flatten().and_then(char::from_u32).map(String::from)
            } else if let Some(decimal) = name.strip_prefix('#') {
                (1..=7).contains(&decimal.len()).then(|| decimal.parse::<u32>().ok()).flatten().filter(|code| *code > 0).and_then(char::from_u32).map(String::from)
            } else {
                match name.as_str() {
                    "amp" => Some("&".into()),
                    "lt" => Some("<".into()),
                    "gt" => Some(">".into()),
                    "quot" => Some("\"".into()),
                    "apos" => Some("'".into()),
                    "nbsp" => Some(" ".into()),
                    "ndash" => Some("–".into()),
                    "mdash" => Some("—".into()),
                    "hellip" => Some("…".into()),
                    _ => None,
                }
            };
            value.map(|value| (value, end))
        });
        match replaced {
            Some((value, end)) => {
                out.push_str(&value);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------------ the entry points of `HostEnv`

/// `history.threads(agentId, threadId, args)`.
pub fn threads(
    host: &Arc<AgentHost>,
    agent_id: &str,
    thread_id: &str,
    args: &Value,
    readable: Option<&dyn Fn(&str) -> bool>,
) -> Res<Value> {
    History { host }.threads(agent_id, thread_id, args, readable)
}

/// `history.searchAll(agentId, threadId, args)`.
pub async fn search_all(
    host: &Arc<AgentHost>,
    agent_id: &str,
    thread_id: &str,
    args: &Value,
    readable: Option<&dyn Fn(&str) -> bool>,
) -> Res<Value> {
    History { host }.search_all(agent_id, thread_id, args, readable).await
}

/// `history.call(agentId, threadId, tool, args)`.
pub async fn call(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str, tool: &str, args: &Value) -> Res<Value> {
    History { host }.page(agent_id, thread_id, tool, args).await.map(|page| tool_result(&page))
}

/// `want` threads that `allow` accepts, from the pages that `fetch` gives (each page has up to `want` threads, after the
/// position). A dropped thread sets `left_out`. The walk stops when a page is short, when `want` is reached, or after
/// [`RECENT_BATCHES`] pages, and then counts as left out.
fn readable_page(
    want: usize,
    last: Option<&ThreadListPosition>,
    allow: &dyn Fn(&str) -> bool,
    left_out: &mut bool,
    mut fetch: impl FnMut(Option<&ThreadListPosition>) -> Res<Vec<ThreadRecord>>,
) -> Res<Vec<ThreadRecord>> {
    let mut kept: Vec<ThreadRecord> = Vec::new();
    let mut position = last.cloned();
    for _ in 0..RECENT_BATCHES {
        let batch = fetch(position.as_ref())?;
        for record in &batch {
            if allow(&record.thread_id) {
                if kept.len() < want {
                    kept.push(record.clone());
                }
            } else {
                *left_out = true;
            }
        }
        let Some(tail) = batch.last().filter(|_| batch.len() >= want && kept.len() < want) else { return Ok(kept) };
        position = Some(ThreadListPosition { updated_at: tail.updated_at.clone(), thread_id: tail.thread_id.clone() });
    }
    *left_out = true;
    Ok(kept)
}

#[cfg(test)]
mod readable_tests {
    use super::*;

    fn record(n: usize) -> ThreadRecord {
        ThreadRecord {
            task_id: format!("t{n}"),
            agent_id: "a".into(),
            thread_id: format!("th{n}"),
            origin: "user".into(),
            title: format!("title {n}"),
            title_source: "auto".into(),
            outcome: None,
            error: None,
            created_at: String::new(),
            updated_at: format!("{n:06}"),
            closed_at: None,
            branch: None,
            routine_id: None,
        }
    }

    fn pages(all: Vec<ThreadRecord>, size: usize) -> impl FnMut(Option<&ThreadListPosition>) -> Res<Vec<ThreadRecord>> {
        move |position| {
            let start = match position {
                Some(position) => all.iter().position(|record| record.thread_id == position.thread_id).map_or(all.len(), |index| index + 1),
                None => 0,
            };
            Ok(all.iter().skip(start).take(size).cloned().collect())
        }
    }

    #[test]
    fn the_walk_skips_a_thread_that_is_not_readable_and_fills_the_page_from_the_next_one() {
        let all: Vec<ThreadRecord> = (1..=9).map(record).collect();
        let allow = |thread: &str| !["th1", "th2", "th3", "th4", "th5"].contains(&thread);
        let mut left_out = false;
        let kept = readable_page(3, None, &allow, &mut left_out, pages(all, 3)).unwrap();
        assert_eq!(kept.iter().map(|record| record.task_id.as_str()).collect::<Vec<_>>(), ["t6", "t7", "t8"]);
        assert!(left_out);
    }

    #[test]
    fn nothing_is_left_out_when_every_thread_is_readable() {
        let all: Vec<ThreadRecord> = (1..=5).map(record).collect();
        let mut left_out = false;
        let kept = readable_page(4, None, &|_| true, &mut left_out, pages(all, 4)).unwrap();
        assert_eq!(kept.len(), 4);
        assert!(!left_out);
    }

    #[test]
    fn a_list_with_no_readable_thread_ends_empty_and_left_out() {
        let all: Vec<ThreadRecord> = (1..=7).map(record).collect();
        let mut left_out = false;
        let kept = readable_page(3, None, &|_| false, &mut left_out, pages(all, 3)).unwrap();
        assert!(kept.is_empty());
        assert!(left_out);
    }

    #[test]
    fn a_walk_that_never_ends_stops_and_counts_as_left_out() {
        let mut left_out = false;
        let mut calls = 0;
        let kept = readable_page(2, None, &|_| false, &mut left_out, |_| {
            calls += 1;
            Ok(vec![record(calls), record(calls + 1000)])
        })
        .unwrap();
        assert!(kept.is_empty() && left_out);
        assert_eq!(calls, RECENT_BATCHES);
    }
}
