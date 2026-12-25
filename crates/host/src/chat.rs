//! `TeamChatStore` (`src/backend/team-chat-store.ts`): the direct messages between the team members of this host, over
//! the app database (`db:channels.q` statements, `db:channels.sendDirectMessage`, `db:channels.markDirectRead`), the
//! same calls the TypeScript store makes when the channels area runs in Rust.
use std::sync::Arc;

use base64::Engine;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use codebot_db::endpoints::MainDb;
use codebot_db::line_json::parse_stored;
use codebot_team::js::js_trim;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::HostError;
use crate::ports::HostResult;
use crate::texts::{Param, text, text_with};

/// `INPUT_LIMITS.directMessageText`.
pub const DIRECT_MESSAGE_TEXT_LIMIT: usize = 20_000;

/// The database calls of the store (the app's `MainDb`; tests give a fake).
pub trait ChatDb: Send + Sync {
    fn call(&self, method: &str, input: &Value) -> HostResult<Value>;
}

/// The app database.
pub struct MainChatDb(pub Arc<MainDb>);

impl ChatDb for MainChatDb {
    fn call(&self, method: &str, input: &Value) -> HostResult<Value> {
        self.0.call(method, input).map_err(|error| HostError::plain(error.message))
    }
}

pub struct TeamChatStore {
    db: Arc<dyn ChatDb>,
}

fn column_text(row: &Value, name: &str) -> HostResult<String> {
    row.get(name)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| HostError::plain(format!("Database column {name} is not a string.")))
}

fn column_number(row: &Value, name: &str) -> HostResult<i64> {
    row.get(name)
        .and_then(Value::as_i64)
        .ok_or_else(|| HostError::plain(format!("Database column {name} is not a number.")))
}

fn optional_number(row: &Value, name: &str) -> Option<i64> {
    row.get(name).and_then(Value::as_i64)
}

/// The message of a row. The columns hold the same data, so they stand in for JSON that cannot be read.
fn stored_message(row: &Value) -> HostResult<Value> {
    let stored = parse_stored(&column_text(row, "message_json")?).ok();
    if let Some(message) = stored.and_then(|value| decode_direct_message(&value).ok()) {
        return Ok(message);
    }
    decode_direct_message(&json!({
        "id": row["message_id"],
        "threadId": row["thread_id"],
        "senderMemberId": row["sender_member_id"],
        "recipientMemberId": row["recipient_member_id"],
        "text": row["text"],
        "createdAt": row["created_at"],
        "sequence": row["last_event_sequence"],
    }))
}

impl TeamChatStore {
    pub fn new(db: Arc<dyn ChatDb>) -> Self {
        Self { db }
    }

    /// One catalogue statement (`db:channels.q`): every row.
    fn all(&self, op: &str, args: Value) -> HostResult<Vec<Value>> {
        match self.db.call("db:channels.q", &json!({ "op": op, "args": args }))? {
            Value::Array(rows) => Ok(rows),
            Value::Null => Ok(Vec::new()),
            _ => Err(HostError::plain("Database rows are not an array.")),
        }
    }

    /// One catalogue statement: the first row.
    fn get(&self, op: &str, args: Value) -> HostResult<Option<Value>> {
        match self.db.call("db:channels.q", &json!({ "op": op, "args": args }))? {
            Value::Null => Ok(None),
            Value::Array(rows) => Ok(rows.into_iter().next()),
            row => Ok(Some(row)),
        }
    }

    /// `listThreads(memberId): DirectThreadSummary[]`.
    pub fn list_threads(&self, member_id: &str) -> HostResult<Value> {
        let rows = self.all("dmThreads", json!([member_id, member_id, member_id, member_id]))?;
        let mut threads = Vec::with_capacity(rows.len());
        for row in rows {
            let member_a = column_text(&row, "member_a_id")?;
            let other = if member_a == member_id { column_text(&row, "member_b_id")? } else { member_a };
            threads.push(json!({
                "threadId": column_text(&row, "thread_id")?,
                "otherMemberId": other,
                "lastMessage": stored_message(&row)?,
                "unreadCount": column_number(&row, "unread_count")?,
                "updatedAt": column_text(&row, "updated_at")?,
            }));
        }
        Ok(Value::Array(threads))
    }

    fn revision(&self, thread_id: &str, member_id: &str) -> HostResult<i64> {
        match self.get("dmThread", json!([thread_id, member_id, member_id]))? {
            Some(thread) => column_number(&thread, "last_event_sequence"),
            None => Ok(0),
        }
    }

    /// `readConversation(memberId, otherMemberId): DirectConversationSnapshot`.
    pub fn read_conversation(&self, member_id: &str, other_member_id: &str) -> HostResult<Value> {
        let thread_id = direct_thread_id(member_id, other_member_id);
        let revision = self.revision(&thread_id, member_id)?;
        let messages = self.all("dmMessages", json!([thread_id]))?.iter().map(stored_message).collect::<HostResult<Vec<_>>>()?;
        let read_state = self.read_state(member_id, &thread_id, &messages)?;
        Ok(json!({
            "threadId": thread_id,
            "otherMemberId": other_member_id,
            "messages": messages,
            "revision": revision,
            "readState": read_state,
        }))
    }

    /// `readConversationPage(memberId, otherMemberId, anchor, limit): DirectConversationPage`.
    pub fn read_conversation_page(
        &self,
        member_id: &str,
        other_member_id: &str,
        anchor: &Value,
        requested_limit: f64,
    ) -> HostResult<Value> {
        let limit = direct_page_limit(requested_limit)?;
        let thread_id = direct_thread_id(member_id, other_member_id);
        let revision = self.revision(&thread_id, member_id)?;
        let rows = match anchor.get("type").and_then(Value::as_str).unwrap_or("latest") {
            "latest" => {
                let mut rows = self.all("dmPageLatest", json!([thread_id, limit]))?;
                rows.reverse();
                rows
            }
            "before" => {
                let sequence = decode_direct_cursor(anchor.get("cursor").and_then(Value::as_str).unwrap_or_default())?;
                let mut rows = self.all("dmPageBefore", json!([thread_id, sequence, limit]))?;
                rows.reverse();
                rows
            }
            _ => {
                let message_id = anchor.get("messageId").cloned().unwrap_or(Value::Null);
                match self.get("dmAnchor", json!([thread_id, message_id]))? {
                    None => Vec::new(),
                    Some(anchor_row) => {
                        let sequence = column_number(&anchor_row, "last_event_sequence")?;
                        let older_limit = limit / 2 + 1;
                        let mut older = self.all("dmPageOlder", json!([thread_id, sequence, older_limit]))?;
                        older.reverse();
                        let newer_limit = limit.saturating_sub(older.len() as i64).max(0);
                        let newer = self.all("dmPageNewer", json!([thread_id, sequence, newer_limit]))?;
                        older.extend(newer);
                        older
                    }
                }
            }
        };
        let messages = rows.iter().map(stored_message).collect::<HostResult<Vec<_>>>()?;
        let first_sequence = match rows.first() {
            Some(row) => column_number(row, "last_event_sequence")?,
            None => 0,
        };
        let older = if first_sequence > 0 {
            self.get("dmOlder", json!([thread_id, thread_id, first_sequence]))?
        } else {
            None
        };
        let older_count = match &older {
            Some(row) => column_number(row, "older_count")?,
            None => 0,
        };
        let oldest_at = older.as_ref().and_then(|row| row.get("oldest_at")).and_then(Value::as_str).map(str::to_string);
        let has_older = older_count > 0;
        let mut page_info = serde_json::Map::new();
        page_info.insert("hasOlder".into(), json!(has_older));
        page_info.insert(
            "olderCursor".into(),
            if has_older { json!(encode_direct_cursor(first_sequence)) } else { Value::Null },
        );
        if has_older {
            page_info.insert("olderCount".into(), json!(older_count));
        }
        if let Some(oldest_at) = oldest_at.filter(|at| !at.is_empty()) {
            page_info.insert("oldestAt".into(), json!(oldest_at));
        }
        Ok(json!({
            "threadId": thread_id,
            "otherMemberId": other_member_id,
            "messages": messages,
            "revision": revision,
            "pageInfo": page_info,
            "readState": self.read_state_from_database(member_id, &thread_id)?,
        }))
    }

    /// `sendMessage({ clientMessageId, senderMemberId, recipientMemberId, text, createdAt })`.
    pub fn send_message(
        &self,
        client_message_id: &str,
        sender_member_id: &str,
        recipient_member_id: &str,
        message_text: &str,
        created_at: String,
    ) -> HostResult<Value> {
        let message_text = js_trim(message_text);
        if message_text.is_empty() {
            return Err(HostError::plain(text("error.backend.directMessageRequired")));
        }
        if message_text.encode_utf16().count() > DIRECT_MESSAGE_TEXT_LIMIT {
            return Err(HostError::plain(text_with(
                "error.backend.directMessageTooLong",
                &[("limit", Param::Number(DIRECT_MESSAGE_TEXT_LIMIT as f64))],
            )));
        }
        if sender_member_id == recipient_member_id {
            return Err(HostError::plain(text("error.backend.directMessageSelf")));
        }
        let (member_a, member_b) = sorted_member_ids(sender_member_id, recipient_member_id);
        let thread_id = direct_thread_id(member_a, member_b);
        let message = json!({
            "id": client_message_id,
            "threadId": thread_id,
            "senderMemberId": sender_member_id,
            "recipientMemberId": recipient_member_id,
            "text": message_text,
            "createdAt": created_at,
            "sequence": 0,
        });
        let stored = self.db.call(
            "db:channels.sendDirectMessage",
            &json!({
                "commandId": format!("direct-message:{sender_member_id}:{client_message_id}"),
                "message": message,
                "memberA": member_a,
                "memberB": member_b,
            }),
        )?;
        decode_direct_message(&stored)
    }

    /// `markRead(memberId, otherMemberId, throughSequence): DirectConversationReadState`.
    pub fn mark_read(
        &self,
        member_id: &str,
        other_member_id: &str,
        through_sequence: f64,
        updated_at: String,
    ) -> HostResult<Value> {
        let thread_id = direct_thread_id(member_id, other_member_id);
        let Some(state) = self.get("dmReadState", json!([member_id, thread_id, member_id, member_id]))? else {
            return Ok(json!({ "unreadCount": 0, "firstUnreadMessageId": null, "throughSequence": 0 }));
        };
        let last_event_sequence = column_number(&state, "last_event_sequence")? as f64;
        let last_read_sequence = optional_number(&state, "last_read_sequence").unwrap_or(0) as f64;
        let next_sequence = last_read_sequence.max(through_sequence.max(0.0).min(last_event_sequence));
        if last_read_sequence >= next_sequence {
            return self.read_state_from_database(member_id, &thread_id);
        }
        let sequence = next_sequence as i64;
        self.db.call(
            "db:channels.markDirectRead",
            &json!({
                "commandId": format!("direct-read:{thread_id}:{member_id}:{}", js_number(next_sequence)),
                "threadId": thread_id,
                "memberId": member_id,
                "sequence": sequence,
                "updatedAt": updated_at,
                "payloadJson": json!({ "memberId": member_id, "throughSequence": number_value(next_sequence) }).to_string(),
            }),
        )?;
        self.read_state_from_database(member_id, &thread_id)
    }

    fn read_sequence(&self, member_id: &str, thread_id: &str) -> HostResult<i64> {
        match self.get("dmReadSeq", json!([thread_id, member_id]))? {
            Some(row) => column_number(&row, "last_read_sequence"),
            None => Ok(0),
        }
    }

    /// `#readState(memberId, threadId, messages)`.
    fn read_state(&self, member_id: &str, thread_id: &str, messages: &[Value]) -> HostResult<Value> {
        let through_sequence = self.read_sequence(member_id, thread_id)?;
        let unread: Vec<&Value> = messages
            .iter()
            .filter(|message| {
                message["senderMemberId"].as_str() != Some(member_id)
                    && message["sequence"].as_i64().unwrap_or(0) > through_sequence
            })
            .collect();
        Ok(json!({
            "unreadCount": unread.len(),
            "firstUnreadMessageId": unread.first().map_or(Value::Null, |message| message["id"].clone()),
            "throughSequence": through_sequence,
        }))
    }

    /// `#readStateFromDatabase(memberId, threadId)`.
    fn read_state_from_database(&self, member_id: &str, thread_id: &str) -> HostResult<Value> {
        let through_sequence = self.read_sequence(member_id, thread_id)?;
        let unread_count = match self.get("dmUnreadCount", json!([thread_id, member_id, through_sequence]))? {
            Some(row) => column_number(&row, "unread_count")?,
            None => 0,
        };
        let first_unread = match self.get("dmFirstUnread", json!([thread_id, member_id, through_sequence]))? {
            Some(row) => Value::String(column_text(&row, "message_id")?),
            None => Value::Null,
        };
        Ok(json!({
            "unreadCount": unread_count,
            "firstUnreadMessageId": first_unread,
            "throughSequence": through_sequence,
        }))
    }
}

/// A JSON number as JavaScript writes it (an integer without `.0`).
fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 { json!(value as i64) } else { json!(value) }
}

/// `String(number)` for the numbers of a command id.
fn js_number(value: f64) -> String {
    number_value(value).to_string()
}

/// `String.prototype.localeCompare` (ICU root collation, as V8 compares without a locale).
fn locale_compare(left: &str, right: &str) -> std::cmp::Ordering {
    use icu_collator::options::CollatorOptions;
    use icu_collator::{Collator, CollatorBorrowed};
    use std::sync::LazyLock;
    static ROOT: LazyLock<Option<CollatorBorrowed<'static>>> =
        LazyLock::new(|| Collator::try_new(Default::default(), CollatorOptions::default()).ok());
    match ROOT.as_ref() {
        Some(collator) => collator.compare(left, right),
        None => left.encode_utf16().cmp(right.encode_utf16()),
    }
}

/// `sortedMemberIds(left, right)`.
fn sorted_member_ids<'a>(left: &'a str, right: &'a str) -> (&'a str, &'a str) {
    if locale_compare(left, right) != std::cmp::Ordering::Greater { (left, right) } else { (right, left) }
}

/// `directThreadId(left, right)`: `dm-` and the first 32 hex digits of the SHA-256 of the sorted ids.
pub fn direct_thread_id(left: &str, right: &str) -> String {
    let (first, second) = sorted_member_ids(left, right);
    let digest = Sha256::digest(format!("{first}\0{second}").as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("dm-{}", &hex[..32])
}

/// `directPageLimit(value)`.
fn direct_page_limit(value: f64) -> HostResult<i64> {
    if value.fract() != 0.0 || !value.is_finite() || value < 1.0 {
        return Err(HostError::plain("The direct-message page limit is invalid."));
    }
    Ok(value.min(100.0) as i64)
}

/// `encodeDirectCursor(sequence)`: base64url of `{"version":1,"sequence":N}`.
pub fn encode_direct_cursor(sequence: i64) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json!({ "version": 1, "sequence": sequence }).to_string())
}

/// `Buffer.from(value, "base64url")`: both alphabets, padding and trailing bits ignored, a last lone digit dropped.
fn node_base64url(value: &str) -> Vec<u8> {
    let digits: String = value
        .chars()
        .take_while(|letter| *letter != '=')
        .filter_map(|letter| match letter {
            '+' => Some('-'),
            '/' => Some('_'),
            letter if letter.is_ascii_alphanumeric() || letter == '-' || letter == '_' => Some(letter),
            _ => None,
        })
        .collect();
    let usable = if digits.len() % 4 == 1 { &digits[..digits.len() - 1] } else { &digits[..] };
    let engine = GeneralPurpose::new(
        &alphabet::URL_SAFE,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    engine.decode(usable).unwrap_or_default()
}

/// `decodeDirectCursor(value)`.
fn decode_direct_cursor(value: &str) -> HostResult<i64> {
    let invalid = || HostError::plain("The direct-message page cursor is invalid.");
    let bytes = node_base64url(value);
    let parsed: Value = serde_json::from_str(&String::from_utf8_lossy(&bytes)).map_err(|_| invalid())?;
    if parsed.get("version") != Some(&json!(1)) {
        return Err(invalid());
    }
    let sequence = parsed.get("sequence").and_then(Value::as_f64).ok_or_else(invalid)?;
    if sequence.fract() != 0.0 || !(0.0..=9_007_199_254_740_991.0).contains(&sequence) {
        return Err(invalid());
    }
    Ok(sequence as i64)
}

/// `decodeDirectMessage(value)`: the message fields in their order.
fn decode_direct_message(value: &Value) -> HostResult<Value> {
    let invalid = || HostError::plain("Invalid direct-message payload.");
    let field = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_string).ok_or_else(invalid);
    let sequence = value.get("sequence").and_then(Value::as_f64).ok_or_else(invalid)?;
    if sequence.fract() != 0.0 || sequence.abs() > 9_007_199_254_740_991.0 {
        return Err(invalid());
    }
    Ok(json!({
        "id": field("id")?,
        "threadId": field("threadId")?,
        "senderMemberId": field("senderMemberId")?,
        "recipientMemberId": field("recipientMemberId")?,
        "text": field("text")?,
        "createdAt": field("createdAt")?,
        "sequence": number_value(sequence),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_ids_and_cursors_are_those_of_typescript() {
        // `directThreadId("a", "b")` of `team-chat-store.ts`.
        let digest = Sha256::digest(b"a\0b");
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(direct_thread_id("b", "a"), format!("dm-{}", &hex[..32]));
        assert_eq!(direct_thread_id("a", "b"), direct_thread_id("b", "a"));
        // `localeCompare`: lower case before upper case, unlike the byte order.
        assert_eq!(sorted_member_ids("B", "a"), ("a", "B"));
        assert_eq!(encode_direct_cursor(7), "eyJ2ZXJzaW9uIjoxLCJzZXF1ZW5jZSI6N30");
        assert_eq!(decode_direct_cursor("eyJ2ZXJzaW9uIjoxLCJzZXF1ZW5jZSI6N30"), Ok(7));
        assert_eq!(decode_direct_cursor("eyJ2ZXJzaW9uIjoxLCJzZXF1ZW5jZSI6N30="), Ok(7));
        let invalid = Err(HostError::plain("The direct-message page cursor is invalid."));
        assert_eq!(decode_direct_cursor("nope"), invalid);
        assert_eq!(decode_direct_cursor(&encode_direct_cursor(-1)), invalid);
        assert_eq!(direct_page_limit(0.0), Err(HostError::plain("The direct-message page limit is invalid.")));
        assert_eq!(direct_page_limit(500.0), Ok(100));
    }

    #[test]
    fn a_damaged_message_comes_from_its_columns() {
        let folder = tempfile::tempdir().unwrap();
        let db = Arc::new(MainDb::new(Some(folder.path().to_path_buf())));
        let store = TeamChatStore::new(Arc::new(MainChatDb(Arc::clone(&db))));
        for (id, text) in [("m1", "one"), ("m2", "two"), ("m3", "three")] {
            store.send_message(id, "pat", "sam", text, "2026-10-02T08:00:00.000Z".into()).unwrap();
        }
        let whole = store.read_conversation("sam", "pat").unwrap();
        let page = store.read_conversation_page("sam", "pat", &json!({}), 50.0).unwrap();
        let threads = store.list_threads("sam").unwrap();
        for damaged in ["{}", "7", r#"{"id":"m1","text":"cut \ud83d"}"#] {
            db.with_db(|db| db.connection().execute_batch(&format!("UPDATE projection_direct_messages SET message_json = '{damaged}'")).unwrap());
            assert_eq!(store.read_conversation("sam", "pat").unwrap(), whole);
            assert_eq!(store.read_conversation_page("sam", "pat", &json!({}), 50.0).unwrap(), page);
            assert_eq!(store.list_threads("sam").unwrap(), threads);
        }
        assert_eq!(whole["messages"].as_array().unwrap().len(), 3);
    }
}
