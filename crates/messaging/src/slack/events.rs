//! Slack event payloads to inbound events (`slack-events.ts`).
use crate::js::js_trim;
use crate::types::{
    ActionBase, Decision, InboundAction, InboundFile, InboundMessage, MessageTarget,
};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::LazyLock;

pub const SLACK_ACTION_ACCEPT: &str = "codebot_accept";
pub const SLACK_ACTION_DECLINE: &str = "codebot_decline";
pub const SLACK_ACTION_STOP: &str = "codebot_stop";
const USER_SUBTYPES: [&str; 2] = ["file_share", "thread_broadcast"];

static MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<@([A-Z0-9]+)(?:\|[^>]*)?>").unwrap());
static LEADING_MENTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]*<@([A-Z0-9]+)(?:\|[^>]*)?>").unwrap()
});
static USER_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<@([A-Z0-9]+)(?:\|[^>]*)?>").unwrap());
static SUBTEAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<!subteam\^([A-Z0-9]+)(?:\|([^>]+))?>").unwrap());
static CHANNEL_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<#[A-Z0-9]+\|([^>]*)>").unwrap());
static BROADCAST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<!(here|channel|everyone)>").unwrap());
static MAILTO_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<mailto:([^|>]+)\|([^>]+)>").unwrap());
static MAILTO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<mailto:([^>]+)>").unwrap());
static URL_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<(https?:[^|>]+)\|([^>]+)>").unwrap());
static URL_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<(https?:[^>]+)>").unwrap());

fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

pub fn slack_inbound_message(
    payload: &Value,
    workspace_id: &str,
    bot_user_id: &str,
) -> Option<InboundMessage> {
    let payload = payload.as_object()?;
    if text(payload.get("team_id")) != Some(workspace_id) {
        return None;
    }
    let event = record(payload.get("event"))?;
    let (channel, ts, user) = (
        text(event.get("channel"))?,
        text(event.get("ts"))?,
        text(event.get("user"))?,
    );
    if event.get("bot_id").is_some() || user == bot_user_id {
        return None;
    }
    if event
        .get("subtype")
        .is_some_and(|subtype| !subtype.as_str().is_some_and(|s| USER_SUBTYPES.contains(&s)))
    {
        return None;
    }
    let thread_ts = text(event.get("thread_ts"));
    let raw = text(event.get("text")).unwrap_or("");
    let base = |thread_key: &str, is_direct: bool, requires_link: bool| InboundMessage {
        dedup_key: format!("{channel}:{ts}"),
        platform_channel_id: channel.to_string(),
        thread_key: thread_key.to_string(),
        target: MessageTarget {
            platform_channel_id: channel.to_string(),
            reply_thread_id: Some(thread_key.to_string()),
        },
        platform_message_id: ts.to_string(),
        is_direct,
        requires_link,
        author_id: user.to_string(),
        text: plain_text(raw, bot_user_id),
        mentioned_user_ids: slack_mention_ids(raw, bot_user_id),
        files: inbound_files(event.get("files")),
        author_role_ids: None,
        reply_to: None,
    };
    let kind = text(event.get("type"));
    if kind == Some("app_mention") {
        return Some(base(thread_ts.unwrap_or(ts), false, false));
    }
    if kind != Some("message") {
        return None;
    }
    if text(event.get("channel_type")) == Some("im") {
        return Some(base(thread_ts.unwrap_or(ts), true, false));
    }
    let thread_ts = thread_ts.filter(|t| !t.is_empty())?;
    if thread_ts == ts {
        return None;
    }
    if let Some(message_text) = text(event.get("text")) {
        if message_text.contains(&format!("<@{bot_user_id}>")) {
            return None;
        }
        if let Some(caps) = LEADING_MENTION.captures(message_text)
            && &caps[1] != bot_user_id
        {
            return None;
        }
    }
    Some(base(thread_ts, false, true))
}

pub fn slack_inbound_action(payload: &Value, workspace_id: &str) -> Option<InboundAction> {
    let payload = payload.as_object()?;
    if text(payload.get("type")) != Some("block_actions") {
        return None;
    }
    let team = record(payload.get("team"))?;
    if text(team.get("id")) != Some(workspace_id) {
        return None;
    }
    let user = text(record(payload.get("user"))?.get("id"))?;
    let channel = text(record(payload.get("channel"))?.get("id"))?;
    let message = record(payload.get("message"))?;
    let ts = text(message.get("ts"))?;
    let action = payload
        .get("actions")
        .and_then(Value::as_array)
        .and_then(|a| a.first())?
        .as_object()?;
    let value = text(action.get("value"))?;
    let base = ActionBase {
        token: value.to_string(),
        actor_id: user.to_string(),
        target: MessageTarget {
            platform_channel_id: channel.to_string(),
            reply_thread_id: text(message.get("thread_ts")).map(str::to_string),
        },
        platform_message_id: ts.to_string(),
        reply_handle: None,
    };
    match text(action.get("action_id"))? {
        SLACK_ACTION_ACCEPT => Some(InboundAction::Approval {
            decision: Decision::Accept,
            base,
        }),
        SLACK_ACTION_DECLINE => Some(InboundAction::Approval {
            decision: Decision::Decline,
            base,
        }),
        SLACK_ACTION_STOP => Some(InboundAction::Stop { base }),
        _ => None,
    }
}

fn inbound_files(value: Option<&Value>) -> Vec<InboundFile> {
    let Some(files) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    files
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|file| {
            let id = text(file.get("id"))?;
            let url = text(file.get("url_private_download"))?;
            Some(InboundFile {
                id: id.to_string(),
                name: text(file.get("name")).unwrap_or(id).to_string(),
                mime_type: text(file.get("mimetype"))
                    .unwrap_or("application/octet-stream")
                    .to_string(),
                size: file
                    .get("size")
                    .and_then(Value::as_f64)
                    .map_or(0, |n| n as u64),
                url: url.to_string(),
                path: None,
            })
        })
        .collect()
}

pub fn slack_mention_ids(text: &str, bot_user_id: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for caps in MENTION.captures_iter(text) {
        let id = caps[1].to_string();
        if !id.is_empty() && id != bot_user_id && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// Slack text with its markup turned into plain text.
pub fn plain_text(text: &str, bot_user_id: &str) -> String {
    let text = text.replace(&format!("<@{bot_user_id}>"), "");
    let text = USER_TAG.replace_all(&text, "@$1");
    let text = SUBTEAM.replace_all(&text, |caps: &regex::Captures| {
        caps.get(2).map_or_else(
            || format!("@group:{}", &caps[1]),
            |label| label.as_str().to_string(),
        )
    });
    let text = CHANNEL_TAG.replace_all(&text, "#$1");
    let text = BROADCAST.replace_all(&text, "@$1");
    let text = MAILTO_LABEL.replace_all(&text, |caps: &regex::Captures| {
        if caps[2] == caps[1] {
            caps[1].to_string()
        } else {
            format!("{} ({})", &caps[2], &caps[1])
        }
    });
    let text = MAILTO.replace_all(&text, "$1");
    let text = URL_LABEL.replace_all(&text, "$2 ($1)");
    let text = URL_TAG.replace_all(&text, "$1");
    let text = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    js_trim(&text).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plain_text_unwraps_markup() {
        assert_eq!(
            plain_text(
                "<@U0BOT> hi <@U1ABC|ann> <!here> <#C1|general> <https://a.b|site> &lt;ok&gt;",
                "U0BOT"
            ),
            "hi @U1ABC @here #general site (https://a.b) <ok>"
        );
        assert_eq!(
            slack_mention_ids("<@U0BOT> <@U1ABC> <@U1ABC|x> <@U2DEF>", "U0BOT"),
            vec!["U1ABC", "U2DEF"]
        );
    }

    #[test]
    fn app_mention_and_direct_and_thread_replies() {
        let payload = |event: Value| json!({"team_id": "T1", "event": event});
        let mention = slack_inbound_message(
            &payload(json!({"type": "app_mention", "channel": "C1", "ts": "1.1", "user": "U1", "text": "<@U0BOT> go"})),
            "T1",
            "U0BOT",
        )
        .unwrap();
        assert_eq!(
            (
                mention.text.as_str(),
                mention.thread_key.as_str(),
                mention.is_direct
            ),
            ("go", "1.1", false)
        );
        let direct = slack_inbound_message(
            &payload(json!({"type": "message", "channel_type": "im", "channel": "D1", "ts": "2.2", "user": "U1", "text": "hi"})),
            "T1",
            "U0BOT",
        )
        .unwrap();
        assert!(direct.is_direct && !direct.requires_link);
        let reply = slack_inbound_message(
            &payload(json!({"type": "message", "channel": "C1", "ts": "3.3", "thread_ts": "1.1", "user": "U1", "text": "more"})),
            "T1",
            "U0BOT",
        )
        .unwrap();
        assert!(reply.requires_link);
        assert_eq!(reply.target.reply_thread_id.as_deref(), Some("1.1"));
        let shared_with_channel = slack_inbound_message(
            &payload(json!({"type": "message", "subtype": "thread_broadcast", "channel": "C1", "ts": "3.4", "thread_ts": "1.1", "user": "U1", "text": "for all"})),
            "T1",
            "U0BOT",
        )
        .unwrap();
        assert_eq!(
            (
                shared_with_channel.text.as_str(),
                shared_with_channel.thread_key.as_str()
            ),
            ("for all", "1.1")
        );
        // a reply that mentions the bot arrives as app_mention, a reply that starts with another mention is skipped
        let skipped = slack_inbound_message(
            &payload(
                json!({"type": "message", "channel": "C1", "ts": "4.4", "thread_ts": "1.1", "user": "U1", "text": " <@U9ZZZ> you"}),
            ),
            "T1",
            "U0BOT",
        );
        assert_eq!(skipped, None);
        assert_eq!(
            slack_inbound_message(&json!({"team_id": "T2", "event": {}}), "T1", "U0BOT"),
            None
        );
    }

    #[test]
    fn button_actions() {
        let payload = json!({"type": "block_actions", "team": {"id": "T1"}, "user": {"id": "U1"}, "channel": {"id": "C1"},
            "message": {"ts": "9.9", "thread_ts": "1.1"}, "actions": [{"action_id": "codebot_stop", "value": "tok"}]});
        let Some(InboundAction::Stop { base }) = slack_inbound_action(&payload, "T1") else {
            panic!("stop")
        };
        assert_eq!(
            (base.token.as_str(), base.target.reply_thread_id.as_deref()),
            ("tok", Some("1.1"))
        );
        assert_eq!(slack_inbound_action(&payload, "T2"), None);
    }
}
