//! Stored messages that this version cannot read: their data is damaged, or a newer version wrote them. The row stays as
//! it is, the chat shows a line in the place of the message, and the log names the message once. The other tables with
//! JSON use the same log ([`log_unreadable`]).

use crate::line_json;
use crate::thread_messages::current_conversation_message;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{LazyLock, Mutex, PoisonError};

/// `UNREADABLE_MESSAGE_ITEM_TYPE` (packages/contracts/src/ipc-conversation-events.ts).
pub const UNREADABLE_MESSAGE_ITEM_TYPE: &str = "unreadable-message";
const TEXT: &str = "CodeBot cannot read this message. It is still saved.";
const ID_LIMIT: usize = 128;
const DATE_LIMIT: usize = 80;

static LOGGED: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(Mutex::default);

fn key(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Names a row that cannot be read in the log, once in each run of the app. `owner` is the chat of the row.
pub fn log_unreadable(kind: &str, owner: &str, id: &str) {
    if LOGGED.lock().unwrap_or_else(PoisonError::into_inner).insert(key((kind, owner, id))) {
        tracing::warn!(kind, owner, id, "Stored data cannot be read. It stays as it is, and the rest is used without it.");
    }
}

fn is_id(text: &str) -> bool {
    !text.is_empty() && text.encode_utf16().count() <= ID_LIMIT
}

/// The message of a row, when this version can read it.
pub fn readable_message(thread_id: &str, message_id: &str, json: &str) -> Option<Value> {
    let message = line_json::parse_stored(json).ok().and_then(|value| current_conversation_message(&value));
    if message.is_none() {
        log_unreadable("message", thread_id, message_id);
    }
    message
}

/// The columns of a stored message that its reads need.
#[derive(Debug, Clone)]
pub struct StoredMessage {
    pub thread_id: String,
    pub id: String,
    pub turn_id: Option<String>,
    pub created_at: String,
    pub json: String,
}

impl StoredMessage {
    /// The columns of a query, in the order of [`StoredMessage::from_columns`]. The table has the name `message`.
    pub const COLUMNS: &str = "message.thread_id, message.message_id, message.turn_id, message.created_at, message.message_json";

    pub fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Self::from_columns(row, 0)
    }

    pub fn from_columns(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            thread_id: row.get(first)?,
            id: row.get(first + 1)?,
            turn_id: row.get(first + 2)?,
            created_at: row.get(first + 3)?,
            json: row.get(first + 4)?,
        })
    }

    /// The message, when this version can read it.
    pub fn readable(&self) -> Option<Value> {
        readable_message(&self.thread_id, &self.id, &self.json)
    }

    /// The message, or the line that the chat shows in its place.
    pub fn shown(&self) -> Value {
        self.readable().unwrap_or_else(|| self.line())
    }

    fn line(&self) -> Value {
        let id = if is_id(&self.id) { self.id.clone() } else { format!("{UNREADABLE_MESSAGE_ITEM_TYPE}:{:016x}", key(&self.id)) };
        let mut line = json!({
            "id": id, "author": "system", "source": "system", "text": TEXT, "status": "completed",
            "createdAt": self.created_at.chars().take(DATE_LIMIT).collect::<String>(), "itemType": UNREADABLE_MESSAGE_ITEM_TYPE,
        });
        if let Some(turn_id) = self.turn_id.as_deref().filter(|turn_id| is_id(turn_id)) {
            line["turnId"] = json!(turn_id);
        }
        line
    }
}

/// The line stands for a row that has other data, so it is never saved.
pub fn is_unreadable_line(message: &Value) -> bool {
    message["itemType"] == UNREADABLE_MESSAGE_ITEM_TYPE && message["author"] == "system"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(json: &str) -> StoredMessage {
        StoredMessage { thread_id: "t".into(), id: "m1".into(), turn_id: Some("turn-1".into()), created_at: "2026-12-25T00:00:00.000Z".into(), json: json.into() }
    }

    #[test]
    fn every_line_is_a_valid_message() {
        let good = r#"{"id":"m1","author":"user","text":"hi","status":"completed","createdAt":"2026-12-25T00:00:00.000Z"}"#;
        assert_eq!(stored(good).shown()["text"], "hi");
        for json in ["{}", "[]", "null", "7", "\"text\"", r#"{"id":"m1","author":"nobody"}"#, "not json"] {
            let line = stored(json).shown();
            assert!(crate::validators::is_conversation_message(&line), "{line}");
            assert!(is_unreadable_line(&line));
            assert_eq!((line["id"].as_str(), line["turnId"].as_str()), (Some("m1"), Some("turn-1")));
        }
        let long = StoredMessage { id: "x".repeat(400), turn_id: Some("y".repeat(400)), created_at: "z".repeat(400), ..stored("{}") };
        let line = long.shown();
        assert!(crate::validators::is_conversation_message(&line), "{line}");
        assert_eq!(line["id"], long.shown()["id"]);
    }
}
