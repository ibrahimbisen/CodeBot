use super::content::{Levels, str_of};
use super::plain_preview;
use crate::notification_text::Translator;
use serde_json::Value;

pub const BURST_WINDOW_MS: u64 = 4_000;
pub const FOCUSED_READ_WAIT_MS: u64 = 1_500;
pub const SEEN_LIMIT: usize = 200;
pub const OLD_MESSAGE_MS: i64 = 10 * 60 * 1000;

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn unread(channel: &Value) -> f64 {
    number(channel.get("unreadCount")).unwrap_or(0.0)
}

fn person_message(channel: &Value) -> Option<&Value> {
    let last = channel.get("lastMessage")?;
    (str_of(last.get("author")?, "kind") == Some("member")).then_some(last)
}

fn same_message(one: &Value, other: &Value) -> bool {
    one.get("author").and_then(|author| author.get("id")) == other.get("author").and_then(|author| author.get("id"))
        && one.get("at") == other.get("at")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMessage {
    pub channel_id: String,
    pub channel_name: String,
    pub sender: String,
    pub text: String,
    pub count: u64,
    pub mentioned: bool,
}

pub fn new_messages(previous: Option<&[Value]>, next: &[Value], own_ids: Option<&[String]>) -> Vec<NewMessage> {
    let Some(previous) = previous else { return Vec::new() };
    let mut messages = Vec::new();
    for channel in next {
        let Some(id) = str_of(channel, "id") else { continue };
        if channel.get("archived").and_then(Value::as_bool) == Some(true) || unread(channel) <= 0.0 {
            continue;
        }
        let Some(last) = person_message(channel) else { continue };
        let Some(earlier) = previous.iter().find(|candidate| str_of(candidate, "id") == Some(id)) else { continue };
        if earlier.get("lastMessage").is_some_and(|before| same_message(before, last)) {
            continue;
        }
        let author = last.get("author").and_then(|author| str_of(author, "id"));
        let more = unread(channel) - unread(earlier);
        match own_ids {
            Some(own) if author.is_some_and(|author| own.iter().any(|id| id == author)) => continue,
            Some(_) => {}
            None if more < 1.0 => continue,
            None => {}
        }
        messages.push(NewMessage {
            channel_id: id.to_owned(),
            channel_name: str_of(channel, "name").unwrap_or_default().trim().to_owned(),
            sender: str_of(last, "authorName").unwrap_or_default().trim().to_owned(),
            text: str_of(last, "text").unwrap_or_default().to_owned(),
            count: if more >= 1.0 { more as u64 } else { 1 },
            mentioned: last.get("mentionsReader") == Some(&Value::Bool(true)),
        });
    }
    messages
}

pub fn chat_notifies(server_level: Option<&str>, levels: &Levels, chat_id: &str, mentioned: bool) -> bool {
    match server_level {
        None | Some("nothing") => false,
        Some(_) => mentioned || !matches!(levels.get(chat_id).map(String::as_str), Some("nothing" | "needs-me")),
    }
}

pub fn body(t: &Translator, text: &str, count: u64, redact: Option<&dyn Fn(&str) -> String>) -> String {
    let preview = redact.and_then(|redact| plain_preview(&redact(text)));
    match (preview, count > 1) {
        (Some(preview), false) => preview,
        (Some(preview), true) => t.t("notification.andMoreMessages", &[("text", preview.into()), ("count", ((count - 1) as i64).into())]),
        (None, false) => t.t("notification.channelMessage", &[]),
        (None, true) => t.t("notification.sentMessages", &[("count", (count as i64).into())]),
    }
}

pub fn chat_title(t: &Translator, sender: &str, chat: &str) -> String {
    match (sender.is_empty(), chat.is_empty()) {
        (false, false) => t.t("notification.channelTitle", &[("agent", sender.into()), ("channel", chat.into())]),
        (false, true) => sender.to_owned(),
        (true, false) => chat.to_owned(),
        (true, true) => t.t("notification.newMessage", &[]),
    }
}

pub fn direct_title(t: &Translator, sender: &str) -> String {
    if sender.is_empty() { t.t("notification.newMessage", &[]) } else { sender.to_owned() }
}

pub fn old_message(created_at: Option<&str>, now_ms: i64) -> bool {
    created_at
        .and_then(|at| at.parse::<jiff::Timestamp>().ok())
        .is_some_and(|at| now_ms - at.as_millisecond() > OLD_MESSAGE_MS)
}

#[derive(Default)]
pub struct Seen(std::collections::VecDeque<String>);

impl Seen {
    pub fn first_time(&mut self, id: &str) -> bool {
        if self.0.iter().any(|seen| seen == id) {
            return false;
        }
        self.0.push_back(id.to_owned());
        while self.0.len() > SEEN_LIMIT {
            self.0.pop_front();
        }
        true
    }
}
