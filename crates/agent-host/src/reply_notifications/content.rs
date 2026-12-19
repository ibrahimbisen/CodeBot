//! What each kind of agent event says and when it counts: `agent-notifications.ts` (`agentEventCanNotify`,
//! `notificationRequestKey`, `settledRequestKeys`, `agentNotificationLevel`, `notificationForAgentEvent`,
//! `notificationForUsageLimit`, `notificationForLeftover`) and `desktopAgentEventLevel` of `desktop-notifications.ts`.
//! Pure functions over the event JSON.
use super::{plain_preview, preview_text, redact_slice, summary};
use crate::notification_text::{Param, Translator, provider_name};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub type Levels = HashMap<String, String>;

pub fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `START_FAILED_CODE`.
const START_FAILED_CODE: &str = "delivery_start_failed";

/// `agentEventCanNotify`.
pub fn can_notify(event: &Value) -> bool {
    match str_of(event, "type") {
        Some("prompt" | "approval" | "browser-takeover-requested") => true,
        Some("turn-completed") => matches!(str_of(event, "status"), Some("completed" | "failed")),
        Some("error") => str_of(event, "code") == Some(START_FAILED_CODE) && event.get("agentId").is_some_and(|id| !id.is_null()),
        _ => false,
    }
}

/// `agentEventNeedsUser`.
pub fn needs_user(event: &Value) -> bool {
    matches!(str_of(event, "type"), Some("prompt" | "approval" | "browser-takeover-requested"))
}

/// `agentEventRequestThread`.
pub fn request_thread(event: &Value) -> Option<&str> {
    match str_of(event, "type")? {
        "prompt" => str_of(event, "threadId"),
        "approval" => event.get("approval").and_then(|a| str_of(a, "threadId")),
        "browser-takeover-requested" => event.get("request").and_then(|r| str_of(r, "threadId")),
        _ => None,
    }
}

/// `agentEventAgentId`.
pub fn agent_id(event: &Value) -> Option<&str> {
    match str_of(event, "type")? {
        "prompt" | "turn-completed" | "subagent-failed" | "error" => str_of(event, "agentId"),
        "approval" => event.get("approval").and_then(|a| str_of(a, "agentId")),
        "browser-takeover-requested" => event.get("request").and_then(|r| str_of(r, "agentId")),
        _ => None,
    }
}

fn id_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn request_key_of(server_id: &str, agent_id: &str, kind: &str, request_id: &str) -> String {
    format!("{server_id}:{agent_id}:{kind}:{request_id}")
}

/// `notificationRequestKey(serverId, event)`.
pub fn request_key(server_id: &str, event: &Value) -> Option<String> {
    let key = |agent: Option<&Value>, kind: &str, request: Option<&Value>| {
        Some(request_key_of(server_id, str_of_opt(agent)?, kind, &id_text(request)?))
    };
    match str_of(event, "type")? {
        "prompt" => key(event.get("agentId"), "prompt", event.get("requestId")),
        "approval" => {
            let approval = event.get("approval")?;
            key(approval.get("agentId"), "approval", approval.get("requestId"))
        }
        "agent-input-resolved" => {
            let kind = str_of(event, "kind")?.to_owned();
            key(event.get("agentId"), &kind, event.get("requestId"))
        }
        "browser-takeover-requested" => {
            let request = event.get("request")?;
            key(request.get("agentId"), "browser", request.get("requestId"))
        }
        "browser-takeover-resolved" => key(event.get("agentId"), "browser", event.get("requestId")),
        _ => None,
    }
}

fn str_of_opt(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// `settledRequestKeys(serverId, snapshot, shownKeys)`: the shown keys of this server that are no longer pending.
pub fn settled_request_keys<'a>(server_id: &str, snapshot: &Value, shown: impl Iterator<Item = &'a str>) -> Vec<String> {
    if snapshot.get("attentionComplete").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let mut pending = HashSet::new();
    for (list, kind) in [("pendingPrompts", "prompt"), ("pendingApprovals", "approval"), ("pendingBrowserTakeovers", "browser")] {
        for item in snapshot.get(list).and_then(Value::as_array).into_iter().flatten() {
            if let (Some(agent), Some(request)) = (str_of(item, "agentId"), id_text(item.get("requestId"))) {
                pending.insert(request_key_of(server_id, agent, kind, &request));
            }
        }
    }
    let prefix = format!("{server_id}:");
    shown.filter(|key| key.starts_with(&prefix) && !pending.contains(*key)).map(str::to_owned).collect()
}

/// `agentNotificationLevel(serverLevel, agentLevels, agentId, hidden)`. The own level `nothing` of an agent or chat is
/// the mute: the reply and the message stay silent, a question, an approval and a mention come through, as for
/// `needs-me`. Only the level of the whole server is "nothing at all".
pub fn agent_level<'a>(server_level: &'a str, agent_levels: Option<&'a Levels>, agent_id: Option<&str>, hidden: bool) -> &'a str {
    let Some(agent_id) = agent_id else { return server_level };
    if server_level == "nothing" {
        return server_level;
    }
    if let Some(own) = agent_levels.and_then(|levels| levels.get(agent_id)) {
        return if own == "nothing" { "needs-me" } else { own };
    }
    if hidden && server_level == "all" { "needs-me" } else { server_level }
}

/// `desktopAgentEventLevel(event, server, enabled, agentLevels, hiddenAgentIds)`.
pub fn event_level(
    event: &Value,
    server: &Value,
    enabled: bool,
    agent_levels: Option<&Levels>,
    hidden: Option<&HashSet<String>>,
) -> Option<&'static str> {
    let server_level = str_of(server, "notificationLevel").unwrap_or("nothing");
    if !enabled || server.get("notificationsMuted").and_then(Value::as_bool) == Some(true) || server_level == "nothing" {
        return None;
    }
    let normal = |level: &str| match level {
        "all" => Some("all"),
        "needs-me" => Some("needs-me"),
        _ => None,
    };
    if str_of(event, "type") == Some("usage-limit-reached") {
        return normal(server_level);
    }
    if !can_notify(event) && str_of(event, "type") != Some("subagent-failed") {
        return None;
    }
    let id = agent_id(event);
    let is_hidden = id.is_some_and(|id| hidden.is_some_and(|set| set.contains(id)));
    match agent_level(server_level, agent_levels, id, is_hidden) {
        "all" => Some("all"),
        "needs-me" if needs_user(event) => Some("needs-me"),
        _ => None,
    }
}

/// `AgentNotificationContent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content {
    pub title: String,
    pub body: String,
    pub agent_id: String,
    pub thread_id: Option<String>,
    pub channel_id: Option<String>,
}

/// `AgentNotificationChannel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    pub id: String,
    pub name: String,
}

/// `AgentNotificationPreview`: `reply` is the answer of a finished turn; the redaction is `redactText`.
pub struct Preview {
    pub reply: Option<String>,
}

fn redact(text: &str) -> String {
    codebot_runtime::redaction::redact_text(text)
}

fn truthy(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

/// `notificationSubject`: the body, agent and thread of the event, before the title.
fn subject(event: &Value, level: &str, t: &Translator, preview: Option<&Preview>) -> Option<(String, String, Option<String>)> {
    let owned = |value: Option<&str>| value.map(str::to_owned);
    match str_of(event, "type")? {
        "prompt" => {
            let question = preview
                .and_then(|_| event.get("questions")?.get(0)?.get("question")?.as_str())
                .and_then(|question| truthy(Some(question)))
                .and_then(|question| plain_preview(&redact(question)));
            let body = question.unwrap_or_else(|| t.t("notification.needsInput", &[]));
            Some((body, str_of(event, "agentId")?.to_owned(), owned(str_of(event, "threadId"))))
        }
        "approval" => {
            let approval = event.get("approval")?;
            let (command, reason) = (truthy(str_of(approval, "command")), truthy(str_of(approval, "reason")));
            let action = preview.and_then(|_| match (str_of(approval, "kind"), command) {
                (Some("command"), Some(command)) => preview_text(&summary::hide_redaction_marks(&redact(command))),
                _ => reason.and_then(|reason| plain_preview(&redact(reason))),
            });
            let body = match action {
                Some(action) => t.t("notification.needsApprovalFor", &[("action", action.into())]),
                None => t.t("notification.needsApproval", &[]),
            };
            Some((body, str_of(approval, "agentId")?.to_owned(), owned(str_of(approval, "threadId"))))
        }
        "browser-takeover-requested" => {
            let request = event.get("request")?;
            Some((t.t("notification.needsBrowserStep", &[]), str_of(request, "agentId")?.to_owned(), owned(str_of(request, "threadId"))))
        }
        _ if level != "all" => None,
        "subagent-failed" => {
            let task = preview.and_then(|_| plain_preview(&redact(str_of(event, "title")?)));
            let body = match task {
                Some(task) => t.t("notification.subagentFailedFor", &[("task", task.into())]),
                None => t.t("notification.subagentFailed", &[]),
            };
            Some((body, str_of(event, "agentId")?.to_owned(), owned(str_of(event, "threadId"))))
        }
        "error" if can_notify(event) => Some((t.t("notification.failed", &[]), str_of(event, "agentId")?.to_owned(), None)),
        "turn-completed" if event.get("quiet").is_none() && event.get("continues").is_none() => {
            let agent = str_of(event, "agentId")?.to_owned();
            let thread = owned(str_of(event, "threadId"));
            match str_of(event, "status")? {
                "completed" => {
                    let reply = preview
                        .and_then(|preview| preview.reply.as_deref())
                        .and_then(|reply| plain_preview(&redact_slice(reply)));
                    Some((reply.unwrap_or_else(|| t.t("notification.finished", &[])), agent, thread))
                }
                "failed" => Some((t.t("notification.failed", &[]), agent, thread)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `notificationForAgentEvent(event, agents, translate, level, preview, channel)`.
pub fn for_agent_event(
    event: &Value,
    agents: &[Value],
    t: &Translator,
    level: &str,
    preview: Option<&Preview>,
    channel: Option<&Channel>,
) -> Option<Content> {
    if level == "nothing" {
        return None;
    }
    let (body, agent_id, thread_id) = subject(event, level, t, preview)?;
    let agent = agents.iter().find(|agent| str_of(agent, "id") == Some(agent_id.as_str()))?;
    if agent.get("notifications").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let name = str_of(agent, "name").unwrap_or_default();
    if let Some(channel) = channel {
        let title = t.t("notification.channelTitle", &[("agent", name.into()), ("channel", channel.name.clone().into())]);
        return Some(Content { title, body, agent_id, thread_id, channel_id: Some(channel.id.clone()) });
    }
    let own = str_of(agent, "threadId").map(str::to_owned);
    Some(Content { title: name.to_owned(), body, agent_id, thread_id: thread_id.or(own), channel_id: None })
}

/// The reset time, `format.date(...)` of the English locale with a 12-hour clock (`3:45 PM`; with the weekday
/// `Mon 3:45 PM`).
pub fn clock(zoned: &jiff::civil::DateTime, weekday: Option<&str>) -> String {
    let hour = i32::from(zoned.hour());
    let (twelve, mark) = (if hour % 12 == 0 { 12 } else { hour % 12 }, if hour < 12 { "AM" } else { "PM" });
    let time = format!("{twelve}:{:02} {mark}", zoned.minute());
    match weekday {
        Some(style) => format!("{} {time}", weekday_name(zoned, style == "long")),
        None => time,
    }
}

fn weekday_name(zoned: &jiff::civil::DateTime, long: bool) -> String {
    use jiff::civil::Weekday::*;
    let name = match zoned.weekday() {
        Monday => "Monday",
        Tuesday => "Tuesday",
        Wednesday => "Wednesday",
        Thursday => "Thursday",
        Friday => "Friday",
        Saturday => "Saturday",
        Sunday => "Sunday",
    };
    if long { name.to_owned() } else { name[..3].to_owned() }
}

fn zoned(seconds: f64) -> Option<jiff::civil::DateTime> {
    let timestamp = jiff::Timestamp::from_millisecond((seconds * 1000.0) as i64).ok()?;
    Some(jiff::tz::TimeZone::system().to_datetime(timestamp))
}

/// `notificationForUsageLimit(event, agents, translate, format, level)`.
pub fn for_usage_limit(event: &Value, agents: &[Value], t: &Translator, now: &jiff::civil::DateTime, level: &str) -> Option<Content> {
    if level == "nothing" {
        return None;
    }
    let count = event.get("agentCount").and_then(Value::as_i64).unwrap_or(0);
    let reset = event.get("resetsAt").and_then(Value::as_f64).and_then(zoned).map(|reset| {
        let same_day = reset.date() == now.date();
        clock(&reset, if same_day { None } else { Some("short") })
    });
    let provider = provider_name(str_of(event, "provider").unwrap_or_default()).to_owned();
    let body = match reset {
        Some(reset) => t.t("notification.usageLimit.bodyResets", &[("count", Param::from(count)), ("reset", reset.into())]),
        None => t.t("notification.usageLimit.body", &[("count", Param::from(count))]),
    };
    let agent_id = str_of(event, "agentId")?.to_owned();
    let thread_id = agents.iter().find(|a| str_of(a, "id") == Some(agent_id.as_str())).and_then(|a| str_of(a, "threadId")).map(str::to_owned);
    Some(Content { title: t.t("notification.usageLimit.title", &[("provider", provider.into())]), body, agent_id, thread_id, channel_id: None })
}

/// `notificationForLeftover(event, translate, format, now)`: the title and body.
pub fn for_leftover(event: &Value, t: &Translator, now: &jiff::civil::DateTime) -> (String, String) {
    let left = event.get("leftPercent").and_then(Value::as_f64).unwrap_or(0.0).round() as i64;
    let job = str_of(event, "job").unwrap_or_default().to_owned();
    let title = t.t("notification.leftover.title", &[("provider", provider_name(str_of(event, "provider").unwrap_or_default()).into())]);
    match str_of(event, "kind") {
        Some("job-ask") => return (title, t.t("notification.leftover.jobAsk", &[("job", job.into())])),
        Some("job-started") => {
            return (title, t.t("notification.leftover.jobStarted", &[("job", job.into()), ("left", left.into())]));
        }
        _ => {}
    }
    let reset = event.get("resetsAt").and_then(Value::as_f64).and_then(zoned).map(|reset| {
        let time = clock(&reset, None);
        if reset.date() == now.date() {
            t.t("notification.leftover.resetToday", &[("time", time.into())])
        } else if now.date().tomorrow().is_ok_and(|tomorrow| tomorrow == reset.date()) {
            t.t("notification.leftover.resetTomorrow", &[("time", time.into())])
        } else {
            t.t("notification.leftover.resetLater", &[("day", clock(&reset, Some("long")).into())])
        }
    });
    let body = match reset {
        Some(reset) => t.t("notification.leftover.reminder", &[("left", left.into()), ("reset", reset.into())]),
        None => t.t("notification.leftover.reminderNoReset", &[("left", left.into())]),
    };
    (title, body)
}
