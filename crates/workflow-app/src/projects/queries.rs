//! `ProjectChatQueries` (src/backend/projects/project-chat-queries.ts): the chat rows of project agents, their pages,
//! counts and the text search, over `projection_agent_threads` and `cb_project_chats`.
use super::store::{ChatSettings, decode_chat_settings};
use crate::contracts::project_limits;
use crate::db::{Database, optional_string, required_number, required_string};
use crate::fail::{Failure, Outcome};
use crate::js;
use crate::text::text as source_text;
use base64::Engine;
use serde_json::{Value, json};

/// `AGENT_TASK_OUTCOMES`.
const TASK_OUTCOMES: &[&str] = &["completed", "failed", "interrupted"];

/// `SEARCH_EXCLUDED_TYPES`: "commentary", `ROUTINE_QUIET_ANSWER_ITEM_TYPE`, `AGENT_WELCOME_ITEM_TYPE`,
/// `CHANNEL_RESUME_ITEM_TYPE`.
pub const SEARCH_EXCLUDED_TYPES: &[&str] = &["commentary", "routine_quiet_answer", "agent_welcome", "channel_resume"];
/// `SEARCH_EXCLUDED_PREFIXES`: the skill, routine, routine run, hosted site, marketplace suggestion and setting link
/// item type prefixes.
pub const SEARCH_EXCLUDED_PREFIXES: &[&str] =
    &["skill-event:", "routine-event:", "routine-run-event:", "hosted-site-event:", "marketplace-suggestion:", "setting-link:"];

/// `ProjectChatRow`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRow {
    pub thread_id: String,
    pub task_id: String,
    pub agent_id: String,
    pub title: String,
    pub outcome: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub settings: ChatSettings,
}

pub struct ChatRowPage {
    pub rows: Vec<ChatRow>,
    pub next_cursor: Option<String>,
}

pub struct ChatMatch {
    pub row: ChatRow,
    pub kind: &'static str,
    pub message_id: Option<String>,
    pub text: String,
    pub at: String,
}

pub struct ChatMatchPage {
    pub matches: Vec<ChatMatch>,
    pub next_cursor: Option<String>,
}

/// `ProjectUnseenChat`.
pub struct UnseenChat {
    pub thread_id: String,
    pub agent_id: String,
    pub outcome: String,
}

pub struct ProjectChatQueries {
    db: Database,
}

impl ProjectChatQueries {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    fn rows(&self, op: &str, args: Vec<Value>) -> Outcome<Vec<Value>> {
        let found = self.db.run(|db| {
            codebot_db::projects::call(db, "q", &json!({ "op": op, "args": args })).map_err(Failure::from)
        })?;
        Ok(match found {
            Value::Array(rows) => rows,
            Value::Null => Vec::new(),
            row => vec![row],
        })
    }

    pub fn page(&self, agent_ids: &[String], archived: &str, cursor: Option<&str>, limit: usize) -> Outcome<ChatRowPage> {
        if agent_ids.is_empty() {
            return Ok(ChatRowPage { rows: Vec::new(), next_cursor: None });
        }
        let after = cursor.map(decode_list_cursor).transpose()?;
        let pinned = after.as_ref().map_or(json!(0), |a| a.pinned.clone());
        let rows = self
            .rows(
                "cqPage",
                vec![
                    json!(js::stringify(&json!(agent_ids))),
                    json!(archived),
                    json!(i32::from(archived == "only")),
                    after.as_ref().map_or(Value::Null, |a| json!(a.thread_id)),
                    pinned.clone(),
                    pinned,
                    json!(after.as_ref().map_or("", |a| a.updated_at.as_str())),
                    json!(after.as_ref().map_or("", |a| a.updated_at.as_str())),
                    json!(after.as_ref().map_or("", |a| a.thread_id.as_str())),
                    json!(limit + 1),
                ],
            )?
            .iter()
            .map(decode_chat_row)
            .collect::<Outcome<Vec<_>>>()?;
        let more = rows.len() > limit;
        let shown: Vec<ChatRow> = rows.into_iter().take(limit).collect();
        let next_cursor = match shown.last() {
            Some(last) if more => Some(encode_cursor(&json!({
                "pinned": i32::from(last.settings.pinned),
                "updatedAt": last.updated_at,
                "threadId": last.thread_id,
            }))),
            _ => None,
        };
        Ok(ChatRowPage { rows: shown, next_cursor })
    }

    /// Like `page`, but only rows that `readable` accepts. It filters before it pages, so the cursor shows nothing of
    /// other rows (`pageReadable`).
    pub fn page_readable(
        &self,
        agent_ids: &[String],
        archived: &str,
        cursor: Option<&str>,
        limit: usize,
        readable: &dyn Fn(&ChatRow) -> bool,
    ) -> Outcome<ChatRowPage> {
        let mut kept: Vec<ChatRow> = Vec::new();
        let mut at = cursor.map(str::to_owned);
        loop {
            let raw = self.page(agent_ids, archived, at.as_deref(), project_limits::CHATS_PAGE)?;
            for row in raw.rows {
                if !readable(&row) {
                    continue;
                }
                if kept.len() >= limit
                    && let Some(last) = kept.last()
                {
                    let next_cursor = Some(encode_cursor(&json!({
                        "pinned": i32::from(last.settings.pinned),
                        "updatedAt": last.updated_at,
                        "threadId": last.thread_id,
                    })));
                    return Ok(ChatRowPage { rows: kept, next_cursor });
                }
                kept.push(row);
            }
            match raw.next_cursor {
                None => return Ok(ChatRowPage { rows: kept, next_cursor: None }),
                Some(next) => at = Some(next),
            }
        }
    }

    /// Every chat row of these agents, newest first (`allRows`).
    pub fn all_rows(&self, agent_ids: &[String]) -> Outcome<Vec<ChatRow>> {
        let mut rows = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self.page(agent_ids, "include", cursor.as_deref(), project_limits::CHATS_PAGE)?;
            rows.extend(page.rows);
            match page.next_cursor {
                None => return Ok(rows),
                Some(next) => cursor = Some(next),
            }
        }
    }

    /// Like `search`, but only hits in chats that `readable` accepts (`searchReadable`).
    pub fn search_readable(
        &self,
        agent_ids: &[String],
        query: &str,
        cursor: Option<&str>,
        limit: usize,
        readable: &dyn Fn(&ChatRow) -> bool,
    ) -> Outcome<ChatMatchPage> {
        let mut kept: Vec<ChatMatch> = Vec::new();
        let mut offset = cursor.map(decode_offset_cursor).transpose()?.unwrap_or(0);
        let mut resume = offset;
        loop {
            let raw = self.search(agent_ids, query, Some(&encode_cursor(&json!({ "offset": offset }))), project_limits::CHATS_PAGE)?;
            let count = raw.matches.len() as u64;
            let mut seen = 0u64;
            for found in raw.matches {
                seen += 1;
                if !readable(&found.row) {
                    continue;
                }
                if kept.len() >= limit {
                    return Ok(ChatMatchPage { matches: kept, next_cursor: Some(encode_cursor(&json!({ "offset": resume }))) });
                }
                kept.push(found);
                resume = offset + seen;
            }
            if raw.next_cursor.is_none() {
                return Ok(ChatMatchPage { matches: kept, next_cursor: None });
            }
            offset += count;
        }
    }

    pub fn chat(&self, agent_id: &str, task_id: &str) -> Outcome<Option<ChatRow>> {
        let rows = self.rows("cqChat", vec![json!(agent_id), json!(task_id), json!(task_id)])?;
        rows.first().map(decode_chat_row).transpose()
    }

    pub fn chats_of_threads(&self, thread_ids: &[String]) -> Outcome<Vec<ChatRow>> {
        if thread_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.rows("cqChatsOfThreads", vec![json!(js::stringify(&json!(thread_ids)))])?.iter().map(decode_chat_row).collect()
    }

    /// `counts`: chats per agent.
    pub fn counts(&self, agent_ids: &[String]) -> Outcome<Vec<(String, f64)>> {
        if agent_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.rows("cqCounts", vec![json!(js::stringify(&json!(agent_ids)))])?
            .iter()
            .map(|row| Ok((required_string(row, "agent_id")?, required_number(row, "count")?)))
            .collect()
    }

    pub fn thread_ids(&self, agent_ids: &[String]) -> Outcome<Vec<String>> {
        if agent_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.rows("cqThreadIds", vec![json!(js::stringify(&json!(agent_ids)))])?
            .iter()
            .map(|row| required_string(row, "thread_id"))
            .collect()
    }

    pub fn unseen(&self) -> Outcome<Vec<UnseenChat>> {
        let mut out = Vec::new();
        for row in self.rows("cqUnseen", Vec::new())? {
            let outcome = required_string(&row, "unseen_outcome")?;
            if outcome != "completed" && outcome != "failed" {
                continue;
            }
            out.push(UnseenChat {
                thread_id: required_string(&row, "thread_id")?,
                agent_id: required_string(&row, "agent_id")?,
                outcome,
            });
        }
        Ok(out)
    }

    pub fn search(&self, agent_ids: &[String], query: &str, cursor: Option<&str>, limit: usize) -> Outcome<ChatMatchPage> {
        let normalized = normalize_query(query);
        if normalized.is_empty() || agent_ids.is_empty() {
            return Ok(ChatMatchPage { matches: Vec::new(), next_cursor: None });
        }
        let offset = cursor.map(decode_offset_cursor).transpose()?.unwrap_or(0);
        let pattern = format!("%{}%", escape_like(&normalized));
        let agents = js::stringify(&json!(agent_ids));
        let terms: Vec<&str> = normalized.split(' ').collect();
        let mut longest = terms[0];
        for term in &terms {
            if js::len(term) > js::len(longest) {
                longest = term;
            }
        }
        let mut args = vec![json!(agents), json!(pattern), json!(agents)];
        if terms.len() > 1 {
            args.push(json!(format!("%{}%", escape_like(longest))));
        }
        args.push(json!(pattern));
        args.push(json!(limit + 1));
        args.push(json!(offset));
        let input = json!({
            "args": args,
            "multipleTerms": terms.len() > 1,
            "excludedTypes": SEARCH_EXCLUDED_TYPES,
            "excludedPrefixes": SEARCH_EXCLUDED_PREFIXES,
        });
        let found = self.db.run(|db| codebot_db::projects::call(db, "chatSearch", &input).map_err(Failure::from))?;
        let Value::Array(rows) = found else { return Err(Failure::text("Invalid SQLite result set.")) };
        let more = rows.len() > limit;
        let mut matches = Vec::new();
        for (index, row) in rows.iter().enumerate().take(limit) {
            if !row.is_object() {
                return Err(Failure::text(format!("Invalid SQLite row at index {index}.")));
            }
            let kind = required_string(row, "kind")?;
            matches.push(ChatMatch {
                row: decode_chat_row(row)?,
                kind: if kind == "title" { "title" } else { "message" },
                message_id: optional_string(row, "message_id")?,
                text: optional_string(row, "text")?.unwrap_or_default(),
                at: required_string(row, "at")?,
            });
        }
        let next_cursor = more.then(|| encode_cursor(&json!({ "offset": offset + limit as u64 })));
        Ok(ChatMatchPage { matches, next_cursor })
    }
}

/// `query.trim().replace(/\s+/g, " ").toLocaleLowerCase()`.
pub fn normalize_query(query: &str) -> String {
    js::lower(&js::collapse_spaces(js::trim(query)))
}

/// `searchExcerpt`.
pub fn search_excerpt(text: &str, query: &str) -> String {
    let limit = project_limits::SEARCH_EXCERPT;
    let collapsed = js::collapse_spaces(text);
    let flat = js::trim(&collapsed);
    let length = js::len(flat);
    if length <= limit {
        return flat.to_owned();
    }
    let at = js::index_of(&js::lower(flat), &normalize_query(query));
    let wanted = at.map_or(0, |at| at as i64 - (limit / 4) as i64);
    let start = wanted.min(length as i64 - (limit as i64 - 2)).max(0) as usize;
    let end = length.min(start + limit - 2);
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        js::slice(flat, start, end),
        if end < length { "…" } else { "" }
    )
}

/// `decodeChatRow`.
fn decode_chat_row(row: &Value) -> Outcome<ChatRow> {
    let thread_id = required_string(row, "thread_id")?;
    let outcome = optional_string(row, "outcome")?;
    Ok(ChatRow {
        task_id: required_string(row, "task_id")?,
        agent_id: required_string(row, "agent_id")?,
        title: required_string(row, "title")?,
        outcome: outcome.filter(|o| TASK_OUTCOMES.contains(&o.as_str())),
        error: optional_string(row, "error")?,
        created_at: required_string(row, "created_at")?,
        updated_at: required_string(row, "updated_at")?,
        closed_at: optional_string(row, "archived_at")?,
        settings: decode_chat_settings(row, &thread_id)?,
        thread_id,
    })
}

fn encode_cursor(value: &Value) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(js::stringify(value))
}

/// `Buffer.from(text, "base64url")`: both alphabets, characters outside them skipped, `=` ends the data.
fn node_base64(text: &str) -> Vec<u8> {
    let mut bits = 0u32;
    let mut count = 0u32;
    let mut out = Vec::new();
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    out
}

fn cursor_invalid() -> Failure {
    Failure::text(source_text("error.project.cursorInvalid"))
}

fn decode_cursor_record(cursor: &str) -> Outcome<serde_json::Map<String, Value>> {
    let text = String::from_utf8_lossy(&node_base64(cursor)).into_owned();
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(record)) => Ok(record),
        _ => Err(cursor_invalid()),
    }
}

struct ListCursor {
    pinned: Value,
    updated_at: String,
    thread_id: String,
}

fn decode_list_cursor(cursor: &str) -> Outcome<ListCursor> {
    let value = decode_cursor_record(cursor)?;
    let pinned = value.get("pinned").and_then(Value::as_f64);
    let (Some(pinned @ (0.0 | 1.0)), Some(updated_at), Some(thread_id)) = (
        pinned,
        value.get("updatedAt").and_then(Value::as_str),
        value.get("threadId").and_then(Value::as_str),
    ) else {
        return Err(cursor_invalid());
    };
    Ok(ListCursor { pinned: json!(pinned as i64), updated_at: updated_at.to_owned(), thread_id: thread_id.to_owned() })
}

fn decode_offset_cursor(cursor: &str) -> Outcome<u64> {
    let value = decode_cursor_record(cursor)?;
    match value.get("offset").and_then(Value::as_f64) {
        Some(offset) if offset >= 0.0 && offset.fract() == 0.0 && offset <= 9_007_199_254_740_991.0 => Ok(offset as u64),
        _ => Err(cursor_invalid()),
    }
}

/// `escapeLike`.
fn escape_like(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_read_like_node() {
        let cursor = encode_cursor(&json!({ "offset": 50 }));
        assert_eq!(decode_offset_cursor(&cursor).ok(), Some(50));
        assert_eq!(node_base64("eyJvZmZzZXQiOjF9"), br#"{"offset":1}"#.to_vec());
        assert_eq!(node_base64("eyJvZm Zz\nZXQiOjF9==junk"), br#"{"offset":1}"#.to_vec());
        assert!(decode_offset_cursor(&encode_cursor(&json!({ "offset": -1 }))).is_err());
        assert!(decode_offset_cursor(&encode_cursor(&json!({ "offset": 1.5 }))).is_err());
        assert!(decode_list_cursor(&encode_cursor(&json!({ "pinned": 2, "updatedAt": "a", "threadId": "b" }))).is_err());
        assert!(decode_list_cursor("!!!").is_err());
    }

    #[test]
    fn excerpts_cut_around_the_match() {
        assert_eq!(search_excerpt("  a \n b  ", "x"), "a b");
        let long = format!("{}needle{}", "x".repeat(400), "y".repeat(400));
        let excerpt = search_excerpt(&long, "NEEDLE");
        assert!(excerpt.starts_with('…') && excerpt.ends_with('…'));
        assert_eq!(js::len(&excerpt), 320);
        assert_eq!(js::index_of(&excerpt, "needle"), Some(81));
    }
}
