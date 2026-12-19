//! `channel-notifications.ts`: the channel's settled agent replies that are new between two reads of the channel list.
use super::content::{Channel, Levels, agent_level, str_of};
use super::plain_preview;
use crate::notification_text::Translator;
use serde_json::Value;

/// A settled reply: the channel's last message, an agent's, completed or failed, with no open task.
struct Settled<'a> {
    author: &'a str,
    at: Option<&'a Value>,
    status: &'a str,
    text: &'a str,
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn settled(channel: &Value) -> Option<Settled<'_>> {
    // `(channel.openTasks ?? channel.activeTasks) > 0`
    let open = number(channel.get("openTasks")).or_else(|| number(channel.get("activeTasks")));
    if open.is_some_and(|open| open > 0.0) {
        return None;
    }
    let last = channel.get("lastMessage")?;
    let author = last.get("author")?;
    if str_of(author, "kind") != Some("agent") {
        return None;
    }
    let status = str_of(last, "status").filter(|status| matches!(*status, "completed" | "failed"))?;
    Some(Settled { author: str_of(author, "id")?, at: last.get("at"), status, text: str_of(last, "text").unwrap_or_default() })
}

/// `newChannelReplies(previous, next)`: the indexes in `next` of the channels with a new reply, and the reply.
/// A channel with its new reply: the author, the status and the text.
pub type NewReply<'a> = (&'a Value, &'a str, &'a str, &'a str);

pub fn new_replies<'a>(previous: Option<&'a [Value]>, next: &'a [Value]) -> Vec<NewReply<'a>> {
    let Some(previous) = previous else { return Vec::new() };
    let mut replies = Vec::new();
    for channel in next {
        if channel.get("archived").and_then(Value::as_bool) == Some(true) || number(channel.get("unreadCount")) == Some(0.0) {
            continue;
        }
        let Some(reply) = settled(channel) else { continue };
        let earlier = previous
            .iter()
            .find(|candidate| str_of(candidate, "id") == str_of(channel, "id"))
            .and_then(settled);
        if earlier.is_some_and(|earlier| earlier.author == reply.author && earlier.at == reply.at) {
            continue;
        }
        replies.push((channel, reply.author, reply.status, reply.text));
    }
    replies
}

/// One channel notification (`ChannelNotificationContent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelContent {
    pub title: String,
    pub body: String,
    pub channel_id: String,
    pub agent_id: String,
}

/// `channelReplyNotifications(previous, next, options)`; `redact` is `None` when message previews are off.
pub fn notifications(
    previous: Option<&[Value]>,
    next: &[Value],
    agents: &[Value],
    t: &Translator,
    level: &str,
    agent_levels: &Levels,
    redact: Option<&dyn Fn(&str) -> String>,
) -> Vec<ChannelContent> {
    if level != "all" {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (channel, agent_id, status, text) in new_replies(previous, next) {
        let Some(agent) = agents.iter().find(|agent| str_of(agent, "id") == Some(agent_id)) else { continue };
        // The member muted this chat (`nothing`), or wants "mentions only" (`needs-me`): a reply is silent.
        if str_of(channel, "id").is_some_and(|id| agent_levels.get(id).is_some_and(|own| own != "all")) {
            continue;
        }
        if agent.get("notifications").and_then(Value::as_bool) != Some(true)
            || agent_level(level, Some(agent_levels), Some(agent_id), false) != "all"
        {
            continue;
        }
        let body = if status == "failed" {
            t.t("notification.failed", &[])
        } else {
            redact
                .and_then(|redact| plain_preview(&redact(text)))
                .unwrap_or_else(|| t.t("notification.channelMessage", &[]))
        };
        let name = str_of(channel, "name").unwrap_or_default();
        let title = t.t("notification.channelTitle", &[("agent", str_of(agent, "name").unwrap_or_default().into()), ("channel", name.into())]);
        out.push(ChannelContent { title, body, channel_id: str_of(channel, "id").unwrap_or_default().to_owned(), agent_id: agent_id.to_owned() });
    }
    out
}

/// `channelForThread(channels, threadId)`.
pub fn channel_for_thread(channels: &[Value], thread_id: &str) -> Option<Channel> {
    channels
        .iter()
        .find(|channel| {
            channel.get("threads").and_then(Value::as_array).is_some_and(|threads| threads.iter().any(|thread| str_of(thread, "threadId") == Some(thread_id)))
        })
        .map(|channel| Channel { id: str_of(channel, "id").unwrap_or_default().to_owned(), name: str_of(channel, "name").unwrap_or_default().to_owned() })
}
