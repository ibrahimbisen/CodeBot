//! Thread tables, piece 5 (WIP): conversation reads. Port of `database/conversation-queries.ts`.
//! Everything returns `serde_json::Value`s shaped like the TypeScript results. `readConversationRuntime` has no
//! cache here (the TS one only saved a query). Message order for snapshots follows `sortConversationMessages`.

use crate::schema::{DbError, Result};
use crate::store::is_js_whitespace;
use crate::thread_messages::is_conversation_attachment;
use crate::unreadable_messages::StoredMessage;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::collections::BTreeMap;

fn err(text: impl Into<String>) -> DbError {
    DbError::Message(text.into())
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

const PAGE_MESSAGE_LIMIT: usize = 100;

const ORDERED_THREAD_MESSAGES: &str = "WITH ordered AS (
  SELECT created_at, ordinal, message_id, author, item_type, group_start, group_first, group_id, turn_rank
  FROM projection_thread_messages WHERE thread_id = ?
)";
const ORDER_KEY_COLUMNS: &str = "group_start, group_first, group_id, turn_rank, created_at, ordinal, message_id";
const ORDER_KEY_DESC: &str = "group_start DESC, group_first DESC, group_id DESC, turn_rank DESC, created_at DESC, ordinal DESC, message_id DESC";

const CHANNEL_THREAD_EXCLUSION: &str = "AND message.thread_id NOT IN (SELECT thread_id FROM projection_channel_contexts)";
const SIDE_THREAD_EXCLUSION: &str = "AND message.thread_id NOT IN (SELECT thread_id FROM projection_channel_contexts)
             AND message.thread_id NOT IN (SELECT thread_id FROM projection_agent_threads)";
const ARCHIVED_SIDE_THREAD_EXCLUSION: &str = "AND message.thread_id NOT IN (SELECT thread_id FROM projection_channel_contexts)
             AND message.thread_id NOT IN (SELECT thread_id FROM projection_agent_threads WHERE archived_at IS NOT NULL)";

// ---- sortConversationMessages

const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// `Date.parse` for the ISO forms the app writes (`YYYY-MM-DDTHH:MM:SS(.fff)(Z|+hh:mm)`); anything else is NaN in
/// this port (deliberate gap: JS also accepts other date formats).
fn parse_time(value: &str) -> Option<f64> {
    let bytes = value.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let part = value.get(from..from + len)?;
        part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok()).flatten()
    };
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let (year, month, day, hour, minute, second) = (num(0, 4)?, num(5, 2)?, num(8, 2)?, num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let mut at = 19;
    let mut millis = 0.0;
    if bytes.get(at) == Some(&b'.') {
        let digits: String = value[at + 1..].chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        let padded = format!("{digits:0<3}");
        millis = padded[..3].parse::<f64>().ok()?;
        at += 1 + digits.len();
    }
    let offset_minutes = match &value[at..] {
        "Z" => 0,
        rest if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) && &rest[3..4] == ":" => {
            let h: i64 = rest[1..3].parse().ok()?;
            let m: i64 = rest[4..6].parse().ok()?;
            let total = h * 60 + m;
            if rest.starts_with('-') { -total } else { total }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 24 || minute > 59 || second > 59 {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hour) * 60 + minute - offset_minutes) as f64 * 60_000.0 + second as f64 * 1000.0 + millis)
}

fn message_time(message: &Value) -> f64 {
    text(message, "createdAt").and_then(parse_time).unwrap_or(MAX_SAFE)
}

fn turn_id(message: &Value) -> Option<&str> {
    text(message, "turnId").filter(|t| !t.is_empty())
}

fn turn_message_rank(message: &Value) -> i32 {
    let direction = message.get("exchange").and_then(|e| e.get("direction")).and_then(Value::as_str);
    let author = text(message, "author");
    let item = text(message, "itemType");
    if direction == Some("incoming") || author == Some("user") {
        0
    } else if author == Some("assistant") && matches!(item, Some("commentary" | "plan")) {
        1
    } else if direction == Some("outgoing") {
        2
    } else if author == Some("assistant") {
        3
    } else {
        2
    }
}

fn truthy_value(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(_) => true,
    }
}

fn turn_steer_times(messages: &[Value]) -> BTreeMap<String, f64> {
    let mut user_times: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut first_times: BTreeMap<String, f64> = BTreeMap::new();
    let mut question_times: BTreeMap<String, f64> = BTreeMap::new();
    for message in messages {
        let Some(turn) = turn_id(message) else { continue };
        let time = message_time(message);
        let first = first_times.entry(turn.to_string()).or_insert(time);
        *first = first.min(time);
        if truthy_value(message.get("questionPrompt")) {
            let q = question_times.entry(turn.to_string()).or_insert(time);
            *q = q.min(time);
        }
        if turn_message_rank(message) != 0 {
            continue;
        }
        user_times.entry(turn.to_string()).or_default().push(time);
    }
    let mut steered: BTreeMap<String, f64> = BTreeMap::new();
    for (turn, mut times) in user_times {
        times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
        if let Some(second) = times.get(1) {
            steered.insert(turn, *second);
        }
    }
    for message in messages {
        let Some(turn) = turn_id(message) else { continue };
        if turn_message_rank(message) != 0 {
            continue;
        }
        let time = message_time(message);
        let starts_after = if truthy_value(message.get("steered")) { first_times.get(turn) } else { question_times.get(turn) };
        let steer_at = steered.get(turn).copied();
        if let Some(after) = starts_after
            && time > *after
            && steer_at.is_none_or(|s| time < s)
        {
            steered.insert(turn.to_string(), time);
        }
    }
    steered
}

fn merge_sort<T: Clone>(items: &mut [T], compare: &impl Fn(&T, &T) -> Ordering) {
    let len = items.len();
    if len < 2 {
        return;
    }
    let mut right = items.split_off_clone(len / 2);
    let mut left = items[..len / 2].to_vec();
    merge_sort(&mut left, compare);
    merge_sort(&mut right, compare);
    let (mut i, mut j) = (0, 0);
    for slot in items.iter_mut() {
        if j >= right.len() || (i < left.len() && compare(&left[i], &right[j]) != Ordering::Greater) {
            *slot = left[i].clone();
            i += 1;
        } else {
            *slot = right[j].clone();
            j += 1;
        }
    }
}

trait SplitClone<T> {
    fn split_off_clone(&self, at: usize) -> Vec<T>;
}

impl<T: Clone> SplitClone<T> for [T] {
    fn split_off_clone(&self, at: usize) -> Vec<T> {
        self[at..].to_vec()
    }
}

/// `sortConversationMessages` (stable merge sort, so an inconsistent comparator cannot panic).
pub fn sort_conversation_messages(messages: Vec<Value>) -> Vec<Value> {
    struct Group {
        started_at: f64,
        first_index: usize,
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut keys: Vec<String> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let key = match turn_id(message) {
            Some(turn) => format!("turn:{turn}"),
            None => format!("message:{index}"),
        };
        let time = message_time(message);
        match groups.get_mut(&key) {
            Some(group) => {
                group.started_at = group.started_at.min(time);
                group.first_index = group.first_index.min(index);
            }
            None => {
                groups.insert(key.clone(), Group { started_at: time, first_index: index });
            }
        }
        keys.push(key);
    }
    let steered_at = turn_steer_times(&messages);
    let mut order: Vec<usize> = (0..messages.len()).collect();
    let sign = |d: f64| if d < 0.0 { Ordering::Less } else if d > 0.0 { Ordering::Greater } else { Ordering::Equal };
    merge_sort(&mut order, &|&l: &usize, &r: &usize| {
        let (left, right) = (&messages[l], &messages[r]);
        if keys[l] != keys[r] {
            let (lg, rg) = (&groups[&keys[l]], &groups[&keys[r]]);
            if lg.started_at != rg.started_at {
                return sign(lg.started_at - rg.started_at);
            }
            if lg.first_index != rg.first_index {
                return lg.first_index.cmp(&rg.first_index);
            }
        }
        if let (Some(lt), Some(rt)) = (turn_id(left), turn_id(right))
            && lt == rt
        {
            let steer = steered_at.get(lt).copied();
            let left_steered = steer.is_some_and(|s| message_time(left) >= s);
            let right_steered = steer.is_some_and(|s| message_time(right) >= s);
            if left_steered != right_steered {
                return if left_steered { Ordering::Greater } else { Ordering::Less };
            }
            let rank = if left_steered { 0 } else { turn_message_rank(left) - turn_message_rank(right) };
            if rank != 0 {
                return rank.cmp(&0);
            }
        }
        let time = message_time(left) - message_time(right);
        if time != 0.0 {
            return sign(time);
        }
        l.cmp(&r)
    });
    order.into_iter().map(|i| messages[i].clone()).collect()
}

// ---- base64url (no padding)

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64_encode(input: &[u8]) -> String {
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..=chunk.len() {
            out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn b64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in input.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

// ---- cursors

#[derive(Clone)]
struct PageCursor {
    group_start: String,
    group_first: i64,
    group_id: String,
    turn_rank: i64,
    created_at: String,
    ordinal: i64,
    message_id: String,
}

impl PageCursor {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PageCursor> {
        Ok(PageCursor {
            group_start: row.get("group_start")?,
            group_first: row.get("group_first")?,
            group_id: row.get("group_id")?,
            turn_rank: row.get("turn_rank")?,
            created_at: row.get("created_at")?,
            ordinal: row.get("ordinal")?,
            message_id: row.get("message_id")?,
        })
    }

    fn key(&self) -> Vec<Sql> {
        vec![
            Sql::Text(self.group_start.clone()),
            Sql::Integer(self.group_first),
            Sql::Text(self.group_id.clone()),
            Sql::Integer(self.turn_rank),
            Sql::Text(self.created_at.clone()),
            Sql::Integer(self.ordinal),
            Sql::Text(self.message_id.clone()),
        ]
    }

    fn encode(&self) -> String {
        let mut map = Map::new();
        map.insert("version".into(), json!(2));
        map.insert("groupStart".into(), json!(self.group_start));
        map.insert("groupFirst".into(), json!(self.group_first));
        map.insert("groupId".into(), json!(self.group_id));
        map.insert("turnRank".into(), json!(self.turn_rank));
        map.insert("createdAt".into(), json!(self.created_at));
        map.insert("ordinal".into(), json!(self.ordinal));
        map.insert("messageId".into(), json!(self.message_id));
        b64_encode(Value::Object(map).to_string().as_bytes())
    }
}

fn is_int(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0).then_some(number as i64)
}

fn cursor_error() -> DbError {
    err("The conversation page cursor is invalid.")
}

/// `decodeConversationCursor`: a v1 cursor is completed with the stored group keys (`#pageCursor`).
fn decode_page_cursor(conn: &Connection, thread_id: &str, value: &str) -> Result<PageCursor> {
    let parsed: Value = b64_decode(value).and_then(|b| String::from_utf8(b).ok()).and_then(|s| serde_json::from_str(&s).ok()).ok_or_else(cursor_error)?;
    let version = is_int(parsed.get("version")).ok_or_else(cursor_error)?;
    let created_at = text(&parsed, "createdAt").ok_or_else(cursor_error)?.to_string();
    let ordinal = is_int(parsed.get("ordinal")).ok_or_else(cursor_error)?;
    let message_id = text(&parsed, "messageId").ok_or_else(cursor_error)?.to_string();
    match version {
        2 => Ok(PageCursor {
            group_start: text(&parsed, "groupStart").ok_or_else(cursor_error)?.to_string(),
            group_first: is_int(parsed.get("groupFirst")).ok_or_else(cursor_error)?,
            group_id: text(&parsed, "groupId").ok_or_else(cursor_error)?.to_string(),
            turn_rank: is_int(parsed.get("turnRank")).ok_or_else(cursor_error)?,
            created_at,
            ordinal,
            message_id,
        }),
        1 => {
            let row: Option<(String, i64, String, i64)> = conn
                .query_row(
                    &format!("{ORDERED_THREAD_MESSAGES} SELECT group_start, group_first, group_id, turn_rank FROM ordered WHERE message_id = ?"),
                    params![thread_id, message_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            Ok(match row {
                Some((group_start, group_first, group_id, turn_rank)) => PageCursor { group_start, group_first, group_id, turn_rank, created_at, ordinal, message_id },
                None => PageCursor { group_start: created_at.clone(), group_first: ordinal, group_id: format!("message:{message_id}"), turn_rank: 0, created_at, ordinal, message_id },
            })
        }
        _ => Err(cursor_error()),
    }
}

fn encode_search_cursor(offset: i64) -> String {
    b64_encode(json!({ "version": 1, "offset": offset }).to_string().as_bytes())
}

fn decode_search_cursor(value: &str) -> Result<i64> {
    let bad = || err("The conversation search cursor is invalid.");
    let parsed: Value = b64_decode(value).and_then(|b| String::from_utf8(b).ok()).and_then(|s| serde_json::from_str(&s).ok()).ok_or_else(bad)?;
    if is_int(parsed.get("version")) != Some(1) {
        return Err(bad());
    }
    match is_int(parsed.get("offset")) {
        Some(offset) if offset >= 0 => Ok(offset),
        _ => Err(bad()),
    }
}

fn page_limit(value: i64) -> Result<usize> {
    if value < 1 {
        return Err(err("The conversation page limit is invalid."));
    }
    Ok((value as usize).min(PAGE_MESSAGE_LIMIT))
}

/// `conversationMarkerSqlFilter(exclusions)`; `exclusions` holds the five booleans.
fn marker_filter(exclusions: &Value) -> String {
    let flag = |key: &str| exclusions.get(key).and_then(Value::as_bool).unwrap_or(false);
    let mut parts = vec!["AND COALESCE(item_type, '') NOT IN ('agent_welcome', 'channel_resume')".to_string()];
    if flag("excludeRoutineEvents") {
        parts.push("AND COALESCE(item_type, '') NOT LIKE 'skill-event:%' AND COALESCE(item_type, '') NOT LIKE 'routine-event:%' AND COALESCE(item_type, '') NOT LIKE 'marketplace-suggestion:%'".into());
    }
    if flag("excludeRoutineRunEvents") {
        parts.push("AND COALESCE(item_type, '') NOT LIKE 'routine-run-event:%'".into());
    }
    if flag("excludeHostedSiteEvents") {
        parts.push("AND COALESCE(item_type, '') NOT LIKE 'hosted-site-event:%'".into());
    }
    if flag("excludeRoutineQuietAnswers") {
        parts.push("AND COALESCE(item_type, '') != 'routine_quiet_answer'".into());
    }
    if flag("excludeSettingLinks") {
        parts.push("AND COALESCE(item_type, '') NOT LIKE 'setting-link:%'".into());
    }
    parts.join("\n")
}

fn thread_row(conn: &Connection, agent_id: &str, thread_id: &str) -> Result<Option<(Option<String>, i64)>> {
    Ok(conn
        .query_row(
            "SELECT active_turn_id, last_event_sequence
           FROM projection_threads WHERE thread_id = ? AND agent_id = ?",
            params![thread_id, agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// `rest` starts with the table `projection_thread_messages` under the name `message`.
fn stored_messages(conn: &Connection, rest: &str, args: Vec<Sql>) -> Result<Vec<StoredMessage>> {
    let mut statement = conn.prepare(&format!("SELECT {} FROM {rest}", StoredMessage::COLUMNS))?;
    let rows = statement.query_map(params_from_iter(args), StoredMessage::from_row)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn shown(rows: &[StoredMessage]) -> Vec<Value> {
    rows.iter().map(StoredMessage::shown).collect()
}

fn readable(rows: &[StoredMessage]) -> Vec<Value> {
    rows.iter().filter_map(StoredMessage::readable).collect()
}

// ---- snapshots and turn reads

fn snapshot(conn: &Connection, agent_id: &str, thread_id: &str, rest: &str, args: Vec<Sql>) -> Result<Value> {
    let thread = thread_row(conn, agent_id, thread_id)?;
    let messages = match &thread {
        Some(_) => sort_conversation_messages(shown(&stored_messages(conn, rest, args)?)),
        None => Vec::new(),
    };
    Ok(json!({
        "agentId": agent_id,
        "threadId": thread_id,
        "activeTurnId": thread.as_ref().and_then(|t| t.0.clone()),
        "revision": thread.as_ref().map_or(0, |t| t.1),
        "messages": messages,
    }))
}

pub fn read_conversation(conn: &Connection, agent_id: &str, thread_id: Option<&str>) -> Result<Value> {
    let Some(thread_id) = thread_id.filter(|t| !t.is_empty()) else {
        return Ok(json!({ "agentId": agent_id, "threadId": null, "activeTurnId": null, "revision": 0, "messages": [] }));
    };
    snapshot(
        conn,
        agent_id,
        thread_id,
        "projection_thread_messages AS message WHERE thread_id = ? ORDER BY created_at, ordinal, message_id",
        vec![Sql::Text(thread_id.into())],
    )
}

pub fn read_turn_conversation(conn: &Connection, agent_id: &str, thread_id: &str, turn_id: &str) -> Result<Value> {
    snapshot(
        conn,
        agent_id,
        thread_id,
        "projection_thread_messages AS message
               WHERE thread_id = ? AND turn_id = ? ORDER BY created_at, ordinal, message_id",
        vec![Sql::Text(thread_id.into()), Sql::Text(turn_id.into())],
    )
}

pub fn read_latest_turn_id(conn: &Connection, turn_ids: &[String]) -> Result<Option<String>> {
    if turn_ids.is_empty() {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT turn_id FROM projection_turns
           WHERE turn_id IN (SELECT value FROM json_each(?))
           ORDER BY started_at DESC, last_event_sequence DESC LIMIT 1",
            [json!(turn_ids).to_string()],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn read_turn_assistant_messages(conn: &Connection, agent_id: &str, turn_id: &str) -> Result<Vec<Value>> {
    Ok(readable(&stored_messages(
        conn,
        "projection_turns AS turn
           JOIN projection_threads AS thread ON thread.thread_id = turn.thread_id
           JOIN projection_thread_messages AS message INDEXED BY thread_messages_turn
             ON message.thread_id = turn.thread_id AND message.turn_id = turn.turn_id
           WHERE turn.turn_id = ? AND thread.agent_id = ? AND message.author = 'assistant'
           ORDER BY message.created_at, message.ordinal, message.message_id",
        vec![Sql::Text(turn_id.into()), Sql::Text(agent_id.into())],
    )?))
}

pub fn read_active_turn_id(conn: &Connection, agent_id: &str, thread_id: Option<&str>) -> Result<Option<String>> {
    let Some(thread_id) = thread_id.filter(|t| !t.is_empty()) else { return Ok(None) };
    Ok(conn
        .query_row("SELECT active_turn_id FROM projection_threads WHERE thread_id = ? AND agent_id = ?", params![thread_id, agent_id], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten())
}

pub fn read_running_turn_ids(conn: &Connection) -> Result<Value> {
    let mut turns: Map<String, Value> = Map::new();
    let mut statement = conn.prepare("SELECT thread_id, turn_id FROM projection_turns WHERE status = 'running'")?;
    let rows = statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (thread, turn) = row?;
        let entry = turns.entry(thread).or_insert_with(|| json!([]));
        if let Value::Array(list) = entry {
            list.push(Value::String(turn));
        }
    }
    Ok(Value::Object(turns))
}

pub fn read_sent_message_stats(conn: &Connection) -> Result<Value> {
    let (first, count): (Option<String>, i64) = conn.query_row(
        "SELECT MIN(created_at) AS first_sent_at, COUNT(*) AS sent_count FROM projection_thread_messages WHERE author = 'user' AND item_type IS NOT 'routine'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(json!({ "firstSentAt": first, "sentCount": count }))
}

pub fn read_conversation_revision(conn: &Connection, agent_id: &str, thread_id: Option<&str>) -> Result<i64> {
    let Some(thread_id) = thread_id.filter(|t| !t.is_empty()) else { return Ok(0) };
    Ok(conn
        .query_row("SELECT last_event_sequence FROM projection_threads WHERE thread_id = ? AND agent_id = ?", params![thread_id, agent_id], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

pub fn read_conversation_runtime(conn: &Connection, agent_id: &str, thread_id: Option<&str>) -> Result<Value> {
    let empty = json!({ "activeTurnId": null, "latestMessage": null });
    let Some(thread_id) = thread_id.filter(|t| !t.is_empty()) else { return Ok(empty) };
    let Some((active, _)) = thread_row(conn, agent_id, thread_id)? else { return Ok(empty) };
    let mut statement = conn.prepare(&format!(
        "SELECT {} FROM projection_thread_messages AS message
                   WHERE message.thread_id = ?
                     AND json_extract(message.message_json, '$.author') IN ('assistant', 'agent')
                     AND COALESCE(json_extract(message.message_json, '$.itemType'), '') != 'commentary'
                     AND COALESCE(json_extract(message.message_json, '$.itemType'), '') != 'question_prompt'
                     AND COALESCE(json_extract(message.message_json, '$.itemType'), '') != 'agent_attachment'
                     AND COALESCE(json_extract(message.message_json, '$.itemType'), '') NOT LIKE 'visual-reply:%'
                     AND COALESCE(json_extract(message.message_json, '$.itemType'), '') != 'plan'
                     AND COALESCE(json_extract(message.message_json, '$.itemType'), '') != 'subagents'
                     AND COALESCE(json_extract(message.message_json, '$.itemType'), '') != 'routine_quiet_answer'
                     AND json_extract(message.message_json, '$.senderAgentId') IS NULL
                   ORDER BY message.created_at DESC, message.ordinal DESC, message.message_id DESC
                   LIMIT 1 OFFSET ?",
        StoredMessage::COLUMNS
    ))?;
    let mut latest = None;
    let mut unreadable = 0;
    while latest.is_none()
        && let Some(row) = statement.query_row(params![thread_id, unreadable], StoredMessage::from_row).optional()?
    {
        latest = row.readable();
        unreadable += 1;
    }
    Ok(json!({ "activeTurnId": active, "latestMessage": latest }))
}

pub fn read_conversation_messages(conn: &Connection, agent_id: &str, thread_id: Option<&str>, ids: &[String]) -> Result<Vec<Value>> {
    let Some(thread_id) = thread_id.filter(|t| !t.is_empty()) else { return Ok(Vec::new()) };
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; ids.len()].join(", ");
    let mut args = vec![Sql::Text(thread_id.into())];
    args.extend(ids.iter().map(|i| Sql::Text(i.clone())));
    args.push(Sql::Text(agent_id.into()));
    Ok(shown(&stored_messages(
        conn,
        &format!(
            "projection_thread_messages AS message
           WHERE thread_id = ? AND message_id IN ({marks})
           AND EXISTS (SELECT 1 FROM projection_threads AS owner WHERE owner.thread_id = message.thread_id AND owner.agent_id = ?)
           ORDER BY created_at, ordinal, message_id"
        ),
        args,
    )?))
}

pub fn read_messages_of_item_type(conn: &Connection, agent_id: &str, thread_id: &str, item_type: &str) -> Result<Vec<Value>> {
    Ok(readable(&stored_messages(
        conn,
        "projection_thread_messages AS message
           WHERE thread_id = ? AND item_type = ?
           AND EXISTS (SELECT 1 FROM projection_threads AS owner WHERE owner.thread_id = message.thread_id AND owner.agent_id = ?)
           ORDER BY created_at, ordinal, message_id",
        vec![Sql::Text(thread_id.into()), Sql::Text(item_type.into()), Sql::Text(agent_id.into())],
    )?))
}

pub fn read_recovery_messages(conn: &Connection, agent_id: &str, thread_id: Option<&str>, active: Option<&str>) -> Result<Vec<Value>> {
    let Some(thread_id) = thread_id.filter(|t| !t.is_empty()) else { return Ok(Vec::new()) };
    let active = active.map_or(Sql::Null, |a| Sql::Text(a.into()));
    Ok(readable(&stored_messages(
        conn,
        "projection_thread_messages AS message
           WHERE thread_id = ?
             AND EXISTS (SELECT 1 FROM projection_threads AS owner WHERE owner.thread_id = message.thread_id AND owner.agent_id = ?)
             AND (
               (? IS NOT NULL AND turn_id = ? AND status = 'streaming')
               OR json_type(message_json, '$.questionPrompt.resolution') = 'null'
                  AND json_type(message_json, '$.questionPrompt') = 'object'
               OR json_extract(message_json, '$.itemType') = 'subagents'
                  AND EXISTS (
                    SELECT 1 FROM json_each(message_json, '$.subagents')
                    WHERE json_extract(value, '$.status') = 'running'
                  )
             )
           ORDER BY created_at, ordinal, message_id",
        vec![Sql::Text(thread_id.into()), Sql::Text(agent_id.into()), active.clone(), active],
    )?))
}

// ---- pages

fn whole_groups(rows: &[(PageCursor, ())], target: usize, cap: usize) -> Vec<PageCursor> {
    let mut taken: Vec<PageCursor> = Vec::new();
    let mut start = 0;
    while start < rows.len() && taken.len() < target {
        let group = &rows[start].0.group_id;
        let mut end = start + 1;
        while end < rows.len() && &rows[end].0.group_id == group {
            end += 1;
        }
        if end > cap {
            if taken.is_empty() {
                taken.extend(rows[..cap].iter().map(|r| r.0.clone()));
            }
            break;
        }
        taken.extend(rows[start..end].iter().map(|r| r.0.clone()));
        start = end;
    }
    taken
}

fn key_rows(conn: &Connection, sql: String, args: Vec<Sql>) -> Result<Vec<(PageCursor, ())>> {
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(params_from_iter(args), |r| Ok((PageCursor::from_row(r)?, ())))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn with_key(thread_id: &str, key: Vec<Sql>, tail: Sql) -> Vec<Sql> {
    let mut args = vec![Sql::Text(thread_id.into())];
    args.extend(key);
    args.push(tail);
    args
}

fn page_keys(conn: &Connection, thread_id: &str, anchor: &Value, limit: usize, filter: &str) -> Result<Vec<PageCursor>> {
    let kind = text(anchor, "type").unwrap_or("latest");
    let cap = PAGE_MESSAGE_LIMIT as i64;
    if kind == "latest" {
        let rows = key_rows(
            conn,
            format!("{ORDERED_THREAD_MESSAGES} SELECT {ORDER_KEY_COLUMNS} FROM ordered WHERE 1 = 1 {filter} ORDER BY {ORDER_KEY_DESC} LIMIT ?"),
            vec![Sql::Text(thread_id.into()), Sql::Integer(cap + 1)],
        )?;
        let mut taken = whole_groups(&rows, limit, PAGE_MESSAGE_LIMIT);
        taken.reverse();
        return Ok(taken);
    }
    if kind == "before" {
        let cursor = decode_page_cursor(conn, thread_id, text(anchor, "cursor").unwrap_or(""))?;
        let rows = key_rows(
            conn,
            format!("{ORDERED_THREAD_MESSAGES} SELECT {ORDER_KEY_COLUMNS} FROM ordered WHERE ({ORDER_KEY_COLUMNS}) < (?, ?, ?, ?, ?, ?, ?) {filter} ORDER BY {ORDER_KEY_DESC} LIMIT ?"),
            with_key(thread_id, cursor.key(), Sql::Integer(cap + 1)),
        )?;
        let mut taken = whole_groups(&rows, limit, PAGE_MESSAGE_LIMIT);
        taken.reverse();
        return Ok(taken);
    }
    let message_id = text(anchor, "messageId").unwrap_or("");
    let anchor_row = key_rows(
        conn,
        format!("{ORDERED_THREAD_MESSAGES} SELECT {ORDER_KEY_COLUMNS} FROM ordered WHERE message_id = ? {filter}"),
        vec![Sql::Text(thread_id.into()), Sql::Text(message_id.into())],
    )?
    .into_iter()
    .next();
    let Some((anchor_row, _)) = anchor_row else { return Ok(Vec::new()) };
    let newer = key_rows(
        conn,
        format!("{ORDERED_THREAD_MESSAGES} SELECT {ORDER_KEY_COLUMNS} FROM ordered WHERE ({ORDER_KEY_COLUMNS}) > (?, ?, ?, ?, ?, ?, ?) {filter} ORDER BY {ORDER_KEY_COLUMNS} LIMIT ?"),
        with_key(thread_id, anchor_row.key(), Sql::Integer(cap + 1)),
    )?;
    let after_in_turn = newer.iter().position(|r| r.0.group_id != anchor_row.group_id);
    let reserved = after_in_turn.unwrap_or(newer.len()).min(PAGE_MESSAGE_LIMIT - 1).max(limit.div_ceil(2));
    let older_cap = PAGE_MESSAGE_LIMIT - reserved;
    let older_rows = key_rows(
        conn,
        format!("{ORDERED_THREAD_MESSAGES} SELECT {ORDER_KEY_COLUMNS} FROM ordered WHERE ({ORDER_KEY_COLUMNS}) <= (?, ?, ?, ?, ?, ?, ?) {filter} ORDER BY {ORDER_KEY_DESC} LIMIT ?"),
        with_key(thread_id, anchor_row.key(), Sql::Integer(older_cap as i64 + 1)),
    )?;
    let mut older = whole_groups(&older_rows, limit / 2 + 1, older_cap);
    older.reverse();
    let newer_taken = whole_groups(&newer, (limit.saturating_sub(older.len())).max(1), PAGE_MESSAGE_LIMIT - older.len());
    older.extend(newer_taken);
    Ok(older)
}

fn rows_before(conn: &Connection, thread_id: &str, cursor: &PageCursor, filter: &str) -> Result<(i64, Option<String>)> {
    let mut args = vec![Sql::Text(thread_id.into()), Sql::Text(thread_id.into())];
    args.extend(cursor.key());
    Ok(conn.query_row(
        &format!(
            "{ORDERED_THREAD_MESSAGES}
           SELECT COUNT(*) AS older_count,
             (SELECT created_at FROM projection_thread_messages WHERE thread_id = ? {filter}
              ORDER BY created_at, ordinal, message_id LIMIT 1) AS oldest_at
           FROM ordered
           WHERE ({ORDER_KEY_COLUMNS}) < (?, ?, ?, ?, ?, ?, ?)
           {filter}"
        ),
        params_from_iter(args),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

/// `readConversationPage(agentId, threadId, anchor, limit, exclusions)`.
pub fn read_conversation_page(conn: &Connection, agent_id: &str, thread_id: Option<&str>, anchor: &Value, requested: i64, exclusions: &Value) -> Result<Value> {
    let empty = json!({
        "agentId": agent_id, "threadId": thread_id, "activeTurnId": null, "revision": 0, "messages": [], "references": {},
        "pageInfo": { "hasOlder": false, "olderCursor": null },
    });
    let Some(thread_id) = thread_id.filter(|t| !t.is_empty()) else { return Ok(empty) };
    let limit = page_limit(requested)?;
    let Some((active, revision)) = thread_row(conn, agent_id, thread_id)? else { return Ok(empty) };
    let filter = marker_filter(exclusions);
    let keys = page_keys(conn, thread_id, anchor, limit, &filter)?;
    let mut messages: Vec<Value> = Vec::new();
    if !keys.is_empty() {
        let marks = vec!["?"; keys.len()].join(", ");
        let mut args = vec![Sql::Text(thread_id.into())];
        args.extend(keys.iter().map(|k| Sql::Text(k.message_id.clone())));
        let rows = stored_messages(conn, &format!("projection_thread_messages AS message WHERE thread_id = ? AND message_id IN ({marks})"), args)?;
        let found: std::collections::HashMap<&str, &StoredMessage> = rows.iter().map(|row| (row.id.as_str(), row)).collect();
        for key in &keys {
            messages.push(found.get(key.message_id.as_str()).ok_or_else(|| err("Invalid SQLite column message_json."))?.shown());
        }
    }
    let present: std::collections::BTreeSet<&str> = messages.iter().filter_map(|m| text(m, "id")).collect();
    let mut reference_ids: Vec<String> = Vec::new();
    for message in &messages {
        if let Some(reference) = text(message, "replyToMessageId").filter(|r| !r.is_empty())
            && !present.contains(reference)
            && !reference_ids.iter().any(|r| r == reference)
        {
            reference_ids.push(reference.to_string());
        }
    }
    let mut references = Map::new();
    if !reference_ids.is_empty() {
        let marks = vec!["?"; reference_ids.len()].join(", ");
        let mut args = vec![Sql::Text(thread_id.into())];
        args.extend(reference_ids.iter().map(|r| Sql::Text(r.clone())));
        for row in stored_messages(conn, &format!("projection_thread_messages AS message WHERE thread_id = ? AND message_id IN ({marks}) {filter}"), args)? {
            references.insert(row.id.clone(), row.shown());
        }
    }
    let (count, oldest) = match keys.first() {
        Some(first) => rows_before(conn, thread_id, first, &filter)?,
        None => (0, None),
    };
    let has_older = count > 0;
    let mut info = Map::new();
    info.insert("hasOlder".into(), json!(has_older));
    info.insert("olderCursor".into(), match (has_older, keys.first()) {
        (true, Some(first)) => json!(first.encode()),
        _ => Value::Null,
    });
    if has_older {
        info.insert("olderCount".into(), json!(count));
    }
    if let Some(oldest) = oldest.filter(|o| !o.is_empty()) {
        info.insert("oldestAt".into(), json!(oldest));
    }
    Ok(json!({
        "agentId": agent_id, "threadId": thread_id, "activeTurnId": active, "revision": revision,
        "messages": messages, "references": Value::Object(references), "pageInfo": Value::Object(info),
    }))
}

fn message_order_row(conn: &Connection, thread_id: &str, message_id: &str) -> Result<Option<PageCursor>> {
    Ok(key_rows(
        conn,
        format!("{ORDERED_THREAD_MESSAGES} SELECT {ORDER_KEY_COLUMNS} FROM ordered WHERE message_id = ?"),
        vec![Sql::Text(thread_id.into()), Sql::Text(message_id.into())],
    )?
    .into_iter()
    .next()
    .map(|r| r.0))
}

pub fn conversation_cursor_at(conn: &Connection, thread_id: &str, message_id: &str) -> Result<Option<String>> {
    Ok(message_order_row(conn, thread_id, message_id)?.map(|c| c.encode()))
}

pub fn conversation_count_before(conn: &Connection, thread_id: &str, message_id: &str, exclusions: &Value) -> Result<i64> {
    Ok(match message_order_row(conn, thread_id, message_id)? {
        Some(cursor) => rows_before(conn, thread_id, &cursor, &marker_filter(exclusions))?.0,
        None => 0,
    })
}

pub fn conversation_has_after(conn: &Connection, thread_id: &str, message_id: &str, exclusions: &Value) -> Result<bool> {
    let Some(cursor) = message_order_row(conn, thread_id, message_id)? else { return Ok(false) };
    let mut args = vec![Sql::Text(thread_id.into())];
    args.extend(cursor.key());
    Ok(conn
        .query_row(
            &format!(
                "{ORDERED_THREAD_MESSAGES}
           SELECT 1 AS found FROM ordered
           WHERE ({ORDER_KEY_COLUMNS}) > (?, ?, ?, ?, ?, ?, ?)
           {}
           LIMIT 1",
                marker_filter(exclusions)
            ),
            params_from_iter(args),
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub fn supported_conversation_cursor(conn: &Connection, thread_id: &str, through: Option<&str>, exclusions: &Value) -> Result<Option<String>> {
    let Some(through) = through.filter(|t| !t.is_empty()) else { return Ok(None) };
    let Some(boundary) = message_order_row(conn, thread_id, through)? else { return Ok(None) };
    let mut args = vec![Sql::Text(thread_id.into())];
    args.extend(boundary.key());
    Ok(conn
        .query_row(
            &format!(
                "{ORDERED_THREAD_MESSAGES}
           SELECT message_id FROM ordered
           WHERE ({ORDER_KEY_COLUMNS}) <= (?, ?, ?, ?, ?, ?, ?)
             {}
           ORDER BY {ORDER_KEY_DESC}
           LIMIT 1",
                marker_filter(exclusions)
            ),
            params_from_iter(args),
            |r| r.get(0),
        )
        .optional()?)
}

// ---- search

fn normalize_query(query: &str) -> String {
    let mut out = String::new();
    let mut in_run = false;
    for c in query.trim_matches(is_js_whitespace).chars() {
        if is_js_whitespace(c) {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            in_run = false;
            out.push(c);
        }
    }
    // TS `.toLocaleLowerCase()`: the locale rules of the request.
    crate::case::lowercase(&out)
}

fn escape_like(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

const AGENTS_FILTER: &str = " AND thread.agent_id IN (SELECT value FROM json_each(?))";

/// `searchConversationMessages(query, agentId, cursor, limit, includeSideThreads)`.
pub fn search_conversation_messages(conn: &Connection, query: &str, agent_id: Option<&str>, cursor: Option<&str>, requested: i64, include_side: bool) -> Result<Value> {
    search_messages_of_agents(conn, query, agent_id, None, cursor, requested, include_side)
}

pub fn search_messages_of_agents(
    conn: &Connection,
    query: &str,
    agent_id: Option<&str>,
    agents: Option<&[String]>,
    cursor: Option<&str>,
    requested: i64,
    include_side: bool,
) -> Result<Value> {
    let normalized = normalize_query(query);
    if normalized.is_empty() {
        return Ok(json!({ "results": [], "total": 0, "nextCursor": null }));
    }
    let limit = page_limit(requested)? as i64;
    let offset = match cursor.filter(|c| !c.is_empty()) {
        Some(c) => decode_search_cursor(c)?,
        None => 0,
    };
    let pattern = format!("%{}%", escape_like(&normalized));
    let stored = "json_extract(message.message_json, '$.text')";
    let text_match = format!("LOWER({stored}) LIKE ? ESCAPE '\\'");
    let terms: Vec<&str> = normalized.split(' ').collect();
    let mut longest = terms[0];
    for term in &terms {
        if term.encode_utf16().count() > longest.encode_utf16().count() {
            longest = term;
        }
    }
    let (text_filter, mut args): (String, Vec<Sql>) = if terms.len() > 1 {
        (
            format!("{text_match} AND LOWER({}({stored})) LIKE ? ESCAPE '\\'", crate::store::COLLAPSE_WHITESPACE_FUNCTION),
            vec![Sql::Text(format!("%{}%", escape_like(longest))), Sql::Text(pattern)],
        )
    } else {
        (text_match, vec![Sql::Text(pattern)])
    };
    let agent = agent_id.filter(|a| !a.is_empty());
    let mut filter = String::new();
    if let Some(agent) = agent {
        filter.push_str("AND thread.agent_id = ?");
        args.push(Sql::Text(agent.into()));
    }
    if let Some(agents) = agents {
        filter.push_str(AGENTS_FILTER);
        args.push(Sql::Text(json!(agents).to_string()));
    }
    args.push(Sql::Integer(limit));
    args.push(Sql::Integer(offset));
    let side = if include_side { ARCHIVED_SIDE_THREAD_EXCLUSION } else { SIDE_THREAD_EXCLUSION };
    let sql = format!(
        "WITH matches AS MATERIALIZED (
             SELECT message.rowid AS message_rowid, thread.agent_id, message.created_at, message.ordinal, message.message_id
             FROM projection_thread_messages message
             JOIN projection_threads thread ON thread.thread_id = message.thread_id
             WHERE {text_filter}
               AND COALESCE(json_extract(message.message_json, '$.delivery.status'), '') NOT IN ('queued', 'cancelled')
               AND COALESCE(message.item_type, '') NOT IN ('commentary', 'routine_quiet_answer', 'agent_welcome', 'channel_resume')
               AND COALESCE(message.item_type, '') NOT LIKE 'skill-event:%' AND COALESCE(message.item_type, '') NOT LIKE 'routine-event:%'
               AND COALESCE(message.item_type, '') NOT LIKE 'routine-run-event:%'
               AND COALESCE(message.item_type, '') NOT LIKE 'hosted-site-event:%'
               AND COALESCE(message.item_type, '') NOT LIKE 'marketplace-suggestion:%'
               AND COALESCE(message.item_type, '') NOT LIKE 'setting-link:%'
               AND json_extract(message.message_json, '$.routine') IS NULL
               {side}
               {filter}
           )
           SELECT counted.count, page.agent_id, COALESCE(side.legacy_task_id, side.thread_id) AS task_id, {}
           FROM (SELECT COUNT(*) AS count FROM matches) counted
           LEFT JOIN (
             SELECT * FROM matches
             ORDER BY created_at DESC, ordinal DESC, message_id DESC
             LIMIT ? OFFSET ?
           ) page
           LEFT JOIN projection_thread_messages message ON message.rowid = page.message_rowid
           LEFT JOIN projection_agent_threads side ON side.thread_id = message.thread_id
           ORDER BY page.created_at DESC, page.ordinal DESC, page.message_id DESC",
        StoredMessage::COLUMNS
    );
    let mut statement = conn.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(args))?;
    let (mut total, mut next) = (0, offset);
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        total = row.get(0)?;
        let Some(agent) = row.get::<_, Option<String>>(1)? else { continue };
        next += 1;
        let Some(message) = StoredMessage::from_columns(row, 3)?.readable() else { continue };
        let mut item = Map::new();
        item.insert("agentId".into(), json!(agent));
        item.insert("message".into(), message);
        if let Some(task) = row.get::<_, Option<String>>(2)? {
            item.insert("taskId".into(), json!(task));
        }
        results.push(Value::Object(item));
    }
    Ok(json!({ "results": results, "total": total, "nextCursor": if next < total { json!(encode_search_cursor(next)) } else { Value::Null } }))
}

/// `searchConversationFiles(query, cursor, limit)`.
pub fn search_conversation_files(conn: &Connection, query: &str, cursor: Option<&str>, requested: i64) -> Result<Value> {
    search_files_of_agents(conn, query, None, cursor, requested)
}

pub fn search_files_of_agents(conn: &Connection, query: &str, agents: Option<&[String]>, cursor: Option<&str>, requested: i64) -> Result<Value> {
    let normalized = normalize_query(query);
    let limit = page_limit(requested)? as i64;
    let offset = match cursor.filter(|c| !c.is_empty()) {
        Some(c) => decode_search_cursor(c)?,
        None => 0,
    };
    let thread = "substr(attachment.owner_id, 1, instr(attachment.owner_id, ':') - 1)";
    let message = "substr(attachment.owner_id, instr(attachment.owner_id, ':') + 1)";
    let name_filter = if normalized.is_empty() {
        String::new()
    } else {
        format!("AND {}({}(attachment.name)) LIKE ? ESCAPE '\\'", crate::store::LOWERCASE_FUNCTION, crate::store::COLLAPSE_WHITESPACE_FUNCTION)
    };
    let mut args: Vec<Sql> = Vec::new();
    if !normalized.is_empty() {
        args.push(Sql::Text(format!("%{}%", escape_like(&normalized))));
    }
    let agents_filter = if agents.is_some() { AGENTS_FILTER } else { "" };
    if let Some(agents) = agents {
        args.push(Sql::Text(json!(agents).to_string()));
    }
    args.push(Sql::Integer(limit + 1));
    args.push(Sql::Integer(offset));
    let sql = format!(
        "SELECT thread.agent_id, message.message_id, attachment.created_at, attachment.metadata_json
           FROM projection_attachments attachment
           JOIN projection_threads thread ON thread.thread_id = {thread}
           JOIN projection_thread_messages message
             ON message.thread_id = thread.thread_id AND message.message_id = {message}
           WHERE attachment.owner_kind = 'thread-message'
             AND instr(attachment.owner_id, ':') > 1
             AND COALESCE(json_extract(message.message_json, '$.delivery.status'), '') NOT IN ('queued', 'cancelled')
             {name_filter}
             {agents_filter}
             {SIDE_THREAD_EXCLUSION}
           ORDER BY attachment.created_at DESC, attachment.attachment_id DESC
           LIMIT ? OFFSET ?"
    );
    let _ = CHANNEL_THREAD_EXCLUSION;
    let mut statement = conn.prepare(&sql)?;
    let rows: Vec<(String, String, String, String)> =
        statement.query_map(params_from_iter(args), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<std::result::Result<_, _>>()?;
    let has_more = rows.len() as i64 > limit;
    let mut results = Vec::new();
    for (agent, message_id, created_at, metadata) in rows.into_iter().take(limit as usize) {
        let attachment = crate::line_json::parse_stored(&metadata)?;
        if !is_conversation_attachment(&attachment) {
            continue;
        }
        results.push(json!({ "agentId": agent, "messageId": message_id, "createdAt": created_at, "attachment": attachment }));
    }
    Ok(json!({ "results": results, "nextCursor": if has_more { json!(encode_search_cursor(offset + limit)) } else { Value::Null } }))
}
