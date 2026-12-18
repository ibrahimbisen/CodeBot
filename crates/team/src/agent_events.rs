//! `isAgentEvent` (`ipc-agent-events.ts`) and `isTeamRealtimeEvent` (`ipc-team-host.ts`) with every nested validator:
//! conversation snapshots and messages (`ipc-conversations.ts`, `ipc-conversation-messages.ts`, attachments, trace, plan,
//! subagents, memory changes, instructions, skill suggestions, ui blocks), queue, waits, tasks, runtime snapshot,
//! approvals, takeovers, prompt questions, colors, pins, notification levels and hidden agents.
//! The reaction check is the `emoji-regex` pattern (`data/emoji-pattern.txt`, made by `tests/ts/gen-emoji.cjs`) run over
//! the UTF-16 code units of the text, which JavaScript's non-unicode regex does too.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;
use url::Url;

use crate::conversation::is_conversation_plan;
use crate::ipc::{
    bounded, flag, has_text, ident, is_agent_provider, is_agent_provider_ref, is_avatar_color, is_avatar_hue, is_avatar_seed,
    is_client_agent_summary, is_hidden_at, is_model_choice, is_request_id, is_sidebar_layout_snapshot, num, one_of, rec, string, Obj,
};
use crate::js::{is_safe_integer, utf16_len};
use crate::jsdate;
use crate::marks::{is_subagent, normalize_ui_block};

type V<'a> = Option<&'a Value>;

fn list(value: Option<&Value>) -> Option<&Vec<Value>> {
    value.and_then(Value::as_array)
}

fn is_null(value: V) -> bool {
    matches!(value, Some(Value::Null))
}

fn is_true(value: V) -> bool {
    value == Some(&Value::Bool(true))
}

fn nullable_bounded(value: V, max: usize) -> bool {
    is_null(value) || bounded(value, max)
}

fn is_integer_at_least(value: V, minimum: f64) -> bool {
    num(value).is_some_and(|n| n.is_finite() && n.fract() == 0.0 && n >= minimum)
}

fn is_string_or_number(value: V) -> bool {
    string(value).is_some() || num(value).is_some()
}

fn is_finite(value: V) -> bool {
    num(value).is_some_and(f64::is_finite)
}

fn is_count(value: V) -> bool {
    num(value).is_some_and(|n| n.is_finite() && n >= 0.0)
}

pub(crate) fn is_safe_count(value: V) -> bool {
    num(value).is_some_and(|n| is_safe_integer(n) && n >= 0.0)
}

/// `value === undefined || check(value)`.
fn optional(value: V, check: impl Fn(&Value) -> bool) -> bool {
    value.is_none_or(check)
}

/// `value === null || check(value)` (an absent value fails).
fn null_or(value: V, check: impl Fn(&Value) -> bool) -> bool {
    match value {
        Some(Value::Null) => true,
        Some(other) => check(other),
        None => false,
    }
}

fn only_keys(map: &Obj, keys: &[&str]) -> bool {
    map.keys().all(|key| keys.contains(&key.as_str()))
}

fn all(value: V, check: impl Fn(&Value) -> bool) -> bool {
    list(value).is_some_and(|items| items.iter().all(check))
}

fn all_max(value: V, max: usize, check: impl Fn(&Value) -> bool) -> bool {
    list(value).is_some_and(|items| items.len() <= max && items.iter().all(check))
}

fn id_value(value: &Value) -> bool {
    ident(Some(value))
}

fn unique_by(items: &[Value], key: &str) -> bool {
    let mut seen: Vec<&str> = Vec::new();
    for item in items {
        let Some(text) = item.get(key).and_then(Value::as_str) else { return false };
        if seen.contains(&text) {
            return false;
        }
        seen.push(text);
    }
    true
}

// ---- reactions ------------------------------------------------------------------------------------------------------

fn emoji_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        regex::RegexBuilder::new(include_str!("../data/emoji-pattern.txt")).size_limit(200 << 20).build().expect("emoji pattern compiles")
    })
}

/// A UTF-16 unit that is a surrogate half becomes a private-use character (see `gen-emoji.cjs`).
fn to_units(text: &str) -> String {
    text.encode_utf16()
        .map(|unit| {
            let code = if (0xD800..=0xDFFF).contains(&unit) { 0xF0000 + u32::from(unit) - 0xD800 } else { u32::from(unit) };
            char::from_u32(code).expect("a unit maps to a character")
        })
        .collect()
}

/// `isMessageReaction`: the text is exactly one RGI emoji (one match, equal to the text).
pub fn is_message_reaction(value: V) -> bool {
    let Some(text) = string(value) else { return false };
    let units = to_units(text);
    let mut matches = emoji_pattern().find_iter(&units);
    matches.next().is_some_and(|first| first.as_str() == units && matches.next().is_none())
}

// ---- conversation ---------------------------------------------------------------------------------------------------

fn is_attachment_summary(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        ident(m.get("id"))
            && bounded(m.get("name"), 255)
            && num(m.get("size")).is_some_and(|n| n >= 0.0)
            && one_of(&["image", "file"], m.get("kind"))
            && bounded(m.get("mimeType"), 255)
            && one_of(&["image", "pdf", "text", "none"], m.get("previewKind"))
            && nullable_bounded(m.get("previewUrl"), 2_048)
    })
}

const DELIVERY_STATUSES: &[&str] = &["queued", "starting", "running", "completed", "failed", "interrupted", "cancelled"];
const ASPECT_RATIOS: &[&str] = &["square", "portrait", "landscape"];

fn is_position(value: V) -> bool {
    is_null(value) || is_integer_at_least(value, 1.0)
}

fn is_prompt_question(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        bounded(m.get("id"), 128)
            && bounded(m.get("header"), 120)
            && bounded(m.get("question"), 2_000)
            && optional(m.get("detail"), |v| bounded(Some(v), 2_000))
            && flag(m.get("isSecret"))
            && optional(m.get("multiSelect"), |v| flag(Some(v)))
            && null_or(m.get("options"), |options| {
                all_max(Some(options), 5, |option| {
                    rec(Some(option)).is_some_and(|o| bounded(o.get("label"), 120) && bounded(o.get("description"), 2_000))
                })
            })
    })
}

fn is_prompt_resolution(value: &Value) -> bool {
    let Some(m) = rec(Some(value)) else { return false };
    if matches!(m.get("status").and_then(Value::as_str), Some("cancelled" | "expired")) {
        return true;
    }
    if m.get("status").and_then(Value::as_str) != Some("answered") {
        return false;
    }
    let Some(responses) = rec(m.get("responses")) else { return false };
    responses.values().all(|response| {
        rec(Some(response)).is_some_and(|r| {
            r.get("status").and_then(Value::as_str) == Some("skipped")
                || (r.get("status").and_then(Value::as_str) == Some("answered") && optional(r.get("answers"), |a| all(Some(a), Value::is_string)))
        })
    })
}

fn is_question_prompt(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        is_request_id(m.get("requestId"))
            && all_max(m.get("questions"), 32, is_prompt_question)
            && null_or(m.get("resolution"), is_prompt_resolution)
    })
}

fn is_reaction(value: &Value) -> bool {
    let Some(m) = rec(Some(value)) else { return false };
    if !is_message_reaction(m.get("emoji")) {
        return false;
    }
    let Some(actor) = rec(m.get("actor")) else { return false };
    actor.get("kind").and_then(Value::as_str) == Some("user")
        || (actor.get("kind").and_then(Value::as_str) == Some("agent") && string(actor.get("agentId")).is_some_and(|s| !s.is_empty()))
}

fn is_exchange(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        one_of(&["incoming", "outgoing"], m.get("direction"))
            && ident(m.get("messageId"))
            && ident(m.get("senderAgentId"))
            && all_max(m.get("recipientAgentIds"), 32, id_value)
            && null_or(m.get("replyToMessageId"), id_value)
            && all_max(m.get("deliveries"), 32, |delivery| {
                rec(Some(delivery)).is_some_and(|d| {
                    ident(d.get("id"))
                        && ident(d.get("recipientAgentId"))
                        && one_of(DELIVERY_STATUSES, d.get("status"))
                        && is_position(d.get("position"))
                        && nullable_bounded(d.get("error"), 100_000)
                })
            })
            && optional(m.get("expectsReply"), |v| flag(Some(v)))
            && optional(m.get("senderTaskId"), id_value)
    })
}

fn is_image_generation(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        optional(m.get("prompt"), Value::is_string)
            && string(m.get("resolution")).is_some()
            && one_of(ASPECT_RATIOS, m.get("aspectRatio"))
            && optional(m.get("error"), Value::is_string)
    })
}

fn is_video_generation(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        optional(m.get("prompt"), Value::is_string)
            && one_of(ASPECT_RATIOS, m.get("aspectRatio"))
            && optional(m.get("durationSeconds"), |v| num(Some(v)).is_some_and(|n| n.is_finite() && n > 0.0))
            && optional(m.get("resolution"), |v| bounded(Some(v), 40))
            && optional(m.get("error"), Value::is_string)
    })
}

fn is_delivery_summary(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| ident(m.get("id")) && one_of(DELIVERY_STATUSES, m.get("status")) && is_position(m.get("position")))
}

fn is_trace_step(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        ident(m.get("id"))
            && one_of(&["reasoning", "tool", "message"], m.get("kind"))
            && optional(m.get("text"), |v| bounded(Some(v), 500))
            && optional(m.get("command"), |v| bounded(Some(v), 500))
            && optional(m.get("error"), |v| bounded(Some(v), 500))
            && optional(m.get("recipientAgentIds"), |v| all_max(Some(v), 32, id_value))
            && bounded(m.get("startedAt"), 160)
            && nullable_bounded(m.get("endedAt"), 160)
            && optional(m.get("failed"), |v| is_true(Some(v)))
            && optional(m.get("activity"), |v| bounded(Some(v), 32))
            && optional(m.get("targets"), |v| all_max(Some(v), 16, |t| bounded(Some(t), 500)))
    })
}

fn is_turn_trace(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        bounded(m.get("startedAt"), 160)
            && nullable_bounded(m.get("endedAt"), 160)
            && all_max(m.get("steps"), 500, is_trace_step)
            && optional(m.get("tokens"), |v| is_safe_count(Some(v)))
            && optional(m.get("cachedInput"), |v| is_safe_count(Some(v)))
            && optional(m.get("costUsd"), |v| v.is_null() || is_count(Some(v)))
    })
}

fn is_memory_changes(value: &Value) -> bool {
    all_max(Some(value), 50, |change| {
        rec(Some(change)).is_some_and(|c| {
            ident(c.get("memoryId"))
                && one_of(&["saved", "updated", "forgotten", "notChanged"], c.get("action"))
                && bounded(c.get("text"), 500)
                && optional(c.get("previousText"), |v| bounded(Some(v), 500))
        })
    })
}

fn is_instructions_change(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| bounded(m.get("before"), 32_000) && bounded(m.get("after"), 32_000))
}

fn is_skill_suggestion(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| bounded(m.get("name"), 200) && string(m.get("name")).is_some_and(has_text))
}

fn is_sender(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| ident(m.get("id")) && bounded(m.get("name"), 120))
}

/// `isConversationMessage`.
pub fn is_conversation_message(value: &Value) -> bool {
    let Some(m) = rec(Some(value)) else { return false };
    let get = |key: &str| m.get(key);
    ident(get("id"))
        && string(get("text")).is_some()
        && bounded(get("createdAt"), 160)
        && one_of(&["user", "assistant", "agent", "system"], get("author"))
        && one_of(&["streaming", "completed", "failed", "interrupted"], get("status"))
        && optional(get("turnId"), id_value)
        && optional(get("itemType"), |v| bounded(Some(v), 128))
        && optional(get("source"), |v| one_of(&["user", "assistant", "agent", "system", "routine"], Some(v)))
        && optional(get("senderAgentId"), id_value)
        && optional(get("senderMember"), is_sender)
        && (get("replyToMessageId").is_none() || null_or(get("replyToMessageId"), id_value))
        && optional(get("attachments"), |v| all_max(Some(v), 10, is_attachment_summary))
        && optional(get("voiceRecording"), is_attachment_summary)
        && optional(get("delivery"), is_delivery_summary)
        && optional(get("steered"), |v| is_true(Some(v)))
        && optional(get("exchange"), is_exchange)
        && optional(get("reaction"), |v| v.is_null() || is_message_reaction(Some(v)))
        && optional(get("reactions"), |v| all_max(Some(v), 100, is_reaction))
        && optional(get("routine"), |v| {
            rec(Some(v)).is_some_and(|r| ident(r.get("routineId")) && ident(r.get("runId")) && bounded(r.get("name"), 80) && bounded(r.get("scheduledFor"), 160))
        })
        && optional(get("imageGeneration"), is_image_generation)
        && optional(get("videoGeneration"), is_video_generation)
        && optional(get("questionPrompt"), is_question_prompt)
        && optional(get("plan"), is_conversation_plan)
        && optional(get("subagents"), |v| all_max(Some(v), 24, is_subagent))
        && optional(get("memoryChanges"), is_memory_changes)
        && optional(get("instructionsChange"), is_instructions_change)
        && optional(get("skillSuggestion"), is_skill_suggestion)
        && optional(get("uiBlock"), |v| normalize_ui_block(v).is_some())
        && optional(get("trace"), is_turn_trace)
}

/// `isConversationSnapshot`.
pub fn is_conversation_snapshot(value: V) -> bool {
    rec(value).is_some_and(|m| {
        ident(m.get("agentId"))
            && null_or(m.get("threadId"), id_value)
            && null_or(m.get("activeTurnId"), id_value)
            && is_integer_at_least(m.get("revision"), 0.0)
            && all(m.get("messages"), is_conversation_message)
    })
}

/// `isConversationReadState`.
fn is_read_state(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        is_integer_at_least(m.get("unreadCount"), 0.0) && null_or(m.get("firstUnreadMessageId"), id_value) && null_or(m.get("throughMessageId"), id_value)
    })
}

fn is_conversation_page(page: &Obj) -> bool {
    is_conversation_snapshot(Some(&Value::Object(page.clone())))
        && list(page.get("messages")).is_some_and(|messages| messages.len() <= 100)
        && rec(page.get("references")).is_some_and(|references| references.values().all(is_conversation_message))
        && rec(page.get("pageInfo")).is_some_and(|info| flag(info.get("hasOlder")) && null_or(info.get("olderCursor"), Value::is_string))
        && optional(page.get("readState"), is_read_state)
}

// ---- queue, waits, tasks ----------------------------------------------------------------------------------------------

fn is_queue_sender(value: V) -> bool {
    let Some(m) = rec(value) else { return false };
    match m.get("kind").and_then(Value::as_str) {
        Some("user") => true,
        Some("agent") => ident(m.get("agentId")),
        Some("routine") => ident(m.get("routineId")) && ident(m.get("runId")) && bounded(m.get("routineName"), 80) && bounded(m.get("scheduledFor"), 160),
        _ => false,
    }
}

pub(crate) fn is_queue_delivery(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        ident(m.get("id"))
            && ident(m.get("messageId"))
            && ident(m.get("recipientAgentId"))
            && is_queue_sender(m.get("sender"))
            && bounded(m.get("text"), 100_000)
            && all_max(m.get("attachments"), 10, is_attachment_summary)
            && null_or(m.get("replyToMessageId"), id_value)
            && one_of(DELIVERY_STATUSES, m.get("status"))
            && is_position(m.get("position"))
            && null_or(m.get("turnId"), id_value)
            && nullable_bounded(m.get("error"), 100_000)
            && bounded(m.get("createdAt"), 160)
            && optional(m.get("editing"), |v| flag(Some(v)))
            && optional(m.get("expectsReply"), |v| flag(Some(v)))
            && optional(m.get("steerFallback"), |v| one_of(&["provider-unsupported", "steer-failed"], Some(v)))
    })
}

fn is_queue_hold(value: &Value) -> bool {
    let Some(m) = rec(Some(value)) else { return false };
    if !one_of(&["channel-task", "provider-restart", "sign-in"], m.get("reason")) {
        return false;
    }
    if m.get("reason").and_then(Value::as_str) != Some("channel-task") {
        return is_agent_provider_ref(m.get("provider"));
    }
    ident(m.get("channelId")) && bounded(m.get("channelName"), 120) && ident(m.get("agentId"))
}

fn is_queue_snapshot(value: V) -> bool {
    rec(value).is_some_and(|m| {
        ident(m.get("agentId"))
            && all(m.get("deliveries"), is_queue_delivery)
            && optional(m.get("hold"), |v| v.is_null() || is_queue_hold(v))
            && optional(m.get("welcome"), |v| is_true(Some(v)))
    })
}

fn is_agent_wait(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        ident(m.get("id"))
            && ident(m.get("agentId"))
            && bounded(m.get("note"), 500)
            && ident(m.get("requestMessageId"))
            && bounded(m.get("requestText"), 100_000)
            && null_or(m.get("routineId"), id_value)
            && bounded(m.get("createdAt"), 160)
            && nullable_bounded(m.get("wokenAt"), 160)
            && null_or(m.get("wakeDeliveryId"), id_value)
    })
}

fn is_waits_snapshot(value: V) -> bool {
    rec(value).is_some_and(|m| ident(m.get("agentId")) && all_max(m.get("waits"), 20, is_agent_wait))
}

fn is_agent_task(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        let get = |key: &str| m.get(key);
        ident(get("id"))
            && ident(get("agentId"))
            && ident(get("threadId"))
            && one_of(&["user", "agent"], get("origin"))
            && bounded(get("title"), 120)
            && one_of(&["running", "queued", "idle", "closed"], get("state"))
            && null_or(get("outcome"), |v| one_of(&["completed", "failed", "interrupted"], Some(v)))
            && null_or(get("hold"), |v| {
                one_of(&["task-limit", "agent-restarting", "usage-limit", "server-busy", "agent-busy", "one-turn", "sign-in"], Some(v))
            })
            && null_or(get("activeTurnId"), id_value)
            && nullable_bounded(get("progress"), 500)
            && nullable_bounded(get("error"), 2_000)
            && all(get("queuedMessages"), |message| {
                rec(Some(message)).is_some_and(|q| ident(q.get("deliveryId")) && bounded(q.get("text"), 500) && bounded(q.get("createdAt"), 160))
            })
            && optional(get("queue"), |v| all(Some(v), is_queue_delivery))
            && optional(get("awaitedReplies"), |v| {
                all(Some(v), |reply| {
                    rec(Some(reply)).is_some_and(|r| {
                        ident(r.get("messageId")) && ident(r.get("recipientAgentId")) && one_of(&["queued", "starting", "running"], r.get("status"))
                    })
                })
            })
            && bounded(get("createdAt"), 160)
            && bounded(get("updatedAt"), 160)
            && nullable_bounded(get("closedAt"), 160)
            && optional(get("branch"), |v| {
                v.is_null()
                    || rec(Some(v)).is_some_and(|b| {
                        null_or(b.get("sourceTaskId"), id_value)
                            && nullable_bounded(b.get("sourceTitle"), 120)
                            && ident(b.get("sourceMessageId"))
                            && ident(b.get("throughMessageId"))
                    })
            })
            && optional(get("routineId"), |v| v.is_null() || ident(Some(v)))
    })
}

fn is_tasks_snapshot(value: V) -> bool {
    rec(value).is_some_and(|m| {
        ident(m.get("agentId"))
            && all_max(m.get("tasks"), 50, is_agent_task)
            && num(m.get("limit")).is_some_and(|n| n.is_finite() && n.fract() == 0.0 && (1.0..=64.0).contains(&n))
    })
}

// ---- approvals, takeovers, runtime ----------------------------------------------------------------------------------

fn is_approval_permissions(value: &Value, max: usize, text: usize) -> bool {
    rec(Some(value)).is_some_and(|m| {
        rec(m.get("fileSystem")).is_some_and(|fs| {
            all_max(fs.get("read"), max, |p| bounded(Some(p), text)) && all_max(fs.get("write"), max, |p| bounded(Some(p), text))
        }) && flag(m.get("network"))
    })
}

fn is_approval(value: V) -> bool {
    rec(value).is_some_and(|m| {
        is_request_id(m.get("requestId"))
            && ident(m.get("agentId"))
            && ident(m.get("threadId"))
            && ident(m.get("turnId"))
            && one_of(&["command", "file-change", "permissions"], m.get("kind"))
            && nullable_bounded(m.get("command"), 100_000)
            && nullable_bounded(m.get("cwd"), 4_096)
            && nullable_bounded(m.get("reason"), 100_000)
            && nullable_bounded(m.get("grantRoot"), 4_096)
            && null_or(m.get("permissions"), |p| is_approval_permissions(p, 100, 4_096))
    })
}

fn is_takeover_request(value: V) -> bool {
    rec(value).is_some_and(|m| {
        is_request_id(m.get("requestId"))
            && ident(m.get("agentId"))
            && ident(m.get("threadId"))
            && ident(m.get("turnId"))
            && ident(m.get("tabId"))
            && optional(m.get("secret"), crate::event_adapter::is_browser_secret_request)
            && optional(m.get("reason"), |v| one_of(&["sign-in-blocked"], Some(v)))
            && optional(m.get("vaultSkip"), |v| one_of(&["agent-script", "field-kind", "login-choice", "no-secret", "vault-unreadable"], Some(v)))
    })
}

const CONTEXT_CATEGORIES: &[&str] = &["systemPrompt", "memoryFiles", "tools", "skills", "toolResults", "messages", "other"];

fn is_context_categories(value: &Value) -> bool {
    let Some(rows) = value.as_array() else { return false };
    if rows.len() > CONTEXT_CATEGORIES.len() {
        return false;
    }
    let valid = rows.iter().all(|row| rec(Some(row)).is_some_and(|r| one_of(CONTEXT_CATEGORIES, r.get("category")) && is_count(r.get("tokens"))));
    let mut seen: Vec<&str> = Vec::new();
    valid
        && rows.iter().all(|row| {
            let name = row["category"].as_str().unwrap_or("");
            let fresh = !seen.contains(&name);
            seen.push(name);
            fresh
        })
}

fn is_context_state(value: &Value) -> bool {
    let Some(m) = rec(Some(value)) else { return false };
    if !ident(m.get("agentId")) || !ident(m.get("threadId")) {
        return false;
    }
    let usage_ok = null_or(m.get("usage"), |usage| {
        rec(Some(usage)).is_some_and(|u| {
            is_count(u.get("usedTokens"))
                && is_count(u.get("windowTokens"))
                && num(u.get("windowTokens")).is_some_and(|n| n > 0.0)
                && flag(u.get("nativeManaged"))
                && optional(u.get("estimated"), |v| flag(Some(v)))
                && optional(u.get("categories"), is_context_categories)
                && null_or(u.get("autoCompactAt"), |v| is_count(Some(v)) && num(Some(v)).is_some_and(|n| n <= 1.0))
        })
    });
    let compaction_ok = null_or(m.get("compaction"), |compaction| {
        rec(Some(compaction)).is_some_and(|c| {
            ident(c.get("id"))
                && is_count(c.get("startedAt"))
                && one_of(&["running", "completed", "failed"], c.get("status"))
                && optional(c.get("beforeTokens"), |v| is_count(Some(v)))
                && optional(c.get("afterTokens"), |v| is_count(Some(v)))
                && optional(c.get("expectedMs"), |v| is_count(Some(v)))
                && optional(c.get("reason"), |v| one_of(&["cacheExpiry"], Some(v)))
        })
    });
    usage_ok && compaction_ok
}

fn is_runtime_question(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        ident(m.get("id"))
            && bounded(m.get("header"), 80)
            && bounded(m.get("question"), 240)
            && optional(m.get("detail"), |v| bounded(Some(v), 240))
            && flag(m.get("isSecret"))
            && optional(m.get("multiSelect"), |v| flag(Some(v)))
            && null_or(m.get("options"), |options| {
                all_max(Some(options), 5, |option| rec(Some(option)).is_some_and(|o| bounded(o.get("label"), 120) && bounded(o.get("description"), 120)))
            })
    })
}

fn is_runtime_prompt(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        is_request_id(m.get("requestId"))
            && ident(m.get("agentId"))
            && ident(m.get("threadId"))
            && ident(m.get("turnId"))
            && all_max(m.get("questions"), 32, is_runtime_question)
            && optional(m.get("detached"), |v| is_true(Some(v)))
    })
}

fn is_runtime_approval(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        is_request_id(m.get("requestId"))
            && ident(m.get("agentId"))
            && ident(m.get("threadId"))
            && ident(m.get("turnId"))
            && one_of(&["command", "file-change", "permissions"], m.get("kind"))
            && nullable_bounded(m.get("command"), 240)
            && nullable_bounded(m.get("cwd"), 240)
            && nullable_bounded(m.get("reason"), 240)
            && nullable_bounded(m.get("grantRoot"), 240)
            && flag(m.get("truncated"))
            && null_or(m.get("permissions"), |p| is_approval_permissions(p, 3, 240))
    })
}

fn is_background_process(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        ident(m.get("agentId"))
            && ident(m.get("id"))
            && bounded(m.get("kind"), 80)
            && bounded(m.get("title"), 300)
            && nullable_bounded(m.get("command"), 1_000)
            && one_of(&["running", "completed", "failed", "stopped"], m.get("status"))
            && bounded(m.get("startedAt"), 160)
            && nullable_bounded(m.get("endedAt"), 160)
            && null_or(m.get("exitCode"), |v| num(Some(v)).is_some_and(is_safe_integer))
            && nullable_bounded(m.get("summary"), 500)
            && nullable_bounded(m.get("output"), 1_000)
    })
}

fn is_roster_entry(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        ident(m.get("id"))
            && bounded(m.get("name"), 80)
            && flag(m.get("notifications"))
            && bounded(m.get("preview"), 240)
            && nullable_bounded(m.get("updatedAt"), 160)
            && is_avatar_seed(m.get("avatarSeed"))
            && null_or(m.get("avatarHue"), |v| is_avatar_hue(Some(v)))
            && nullable_bounded(m.get("avatarUrl"), 2_048)
    })
}

fn is_runtime_snapshot(value: V) -> bool {
    let Some(m) = rec(value) else { return false };
    let get = |key: &str| m.get(key);
    let count = |key: &str| list(get(key)).map_or(0, Vec::len);
    optional(get("contextStates"), |v| all_max(Some(v), 100, is_context_state))
        && optional(get("threadContextStates"), |v| all_max(Some(v), 5_000, is_context_state))
        && all_max(get("agents"), 100, is_roster_entry)
        && all_max(get("activeTurns"), 100, |t| {
            rec(Some(t)).is_some_and(|t| ident(t.get("agentId")) && ident(t.get("threadId")) && ident(t.get("turnId")))
        })
        && all_max(get("work"), 7, |item| {
            rec(Some(item)).is_some_and(|w| {
                ident(w.get("id"))
                    && ident(w.get("agentId"))
                    && null_or(w.get("turnId"), id_value)
                    && one_of(&["starting", "running", "failed"], w.get("status"))
                    && bounded(w.get("text"), 240)
                    && nullable_bounded(w.get("error"), 240)
            })
        })
        && all_max(get("latestMessages"), 100, |item| {
            rec(Some(item)).is_some_and(|l| ident(l.get("agentId")) && ident(l.get("id")) && bounded(l.get("text"), 240) && bounded(l.get("createdAt"), 160))
        })
        && flag(get("attentionComplete"))
        && all_max(get("pendingPrompts"), 4, is_runtime_prompt)
        && all_max(get("pendingApprovals"), 4, is_runtime_approval)
        && all_max(get("pendingBrowserTakeovers"), 4, |t| is_takeover_request(Some(t)))
        && count("pendingPrompts") + count("pendingApprovals") + count("pendingBrowserTakeovers") <= 4
        && all_max(get("failedTurns"), 100, |t| rec(Some(t)).is_some_and(|t| ident(t.get("agentId")) && ident(t.get("turnId"))))
        && optional(get("usageLimits"), |v| {
            all_max(Some(v), 100, |limit| rec(Some(limit)).is_some_and(|l| ident(l.get("agentId")) && null_or(l.get("resetsAt"), |r| is_finite(Some(r)))))
        })
        && optional(get("usageLimitedModels"), |v| all_max(Some(v), 100, |c| is_model_choice(Some(c))))
        && optional(get("failedModels"), |v| all_max(Some(v), 100, |c| is_model_choice(Some(c))))
        && optional(get("subagentTurns"), |v| {
            all_max(Some(v), 100, |turn| {
                rec(Some(turn)).is_some_and(|t| {
                    ident(t.get("agentId"))
                        && ident(t.get("turnId"))
                        && optional(t.get("running"), |r| is_safe_count(Some(r)))
                        && optional(t.get("since"), |s| is_finite(Some(s)))
                        && optional(t.get("threads"), |threads| {
                            all_max(Some(threads), 100, |thread| rec(Some(thread)).is_some_and(|t| ident(t.get("threadId")) && is_safe_count(t.get("running"))))
                        })
                })
            })
        })
        && optional(get("backgroundWork"), |v| {
            all_max(Some(v), 100, |work| {
                rec(Some(work)).is_some_and(|w| ident(w.get("agentId")) && null_or(w.get("taskId"), id_value) && is_finite(w.get("since")))
            })
        })
        && optional(get("backgroundProcesses"), |v| all_max(Some(v), 100, is_background_process))
}

// ---- small snapshots ------------------------------------------------------------------------------------------------

fn color_entries(value: V, max: usize, id_key: &str) -> bool {
    list(value).is_some_and(|items| {
        items.len() <= max
            && items.iter().all(|entry| rec(Some(entry)).is_some_and(|e| only_keys(e, &[id_key, "color"]) && ident(e.get(id_key)) && is_avatar_color(e.get("color"))))
            && unique_by(items, id_key)
    })
}

fn is_notification_level(value: V) -> bool {
    one_of(&["all", "needs-me", "nothing"], value)
}

fn is_notification_levels(server: V, agents: V) -> bool {
    (is_null(server) || is_notification_level(server))
        && list(agents).is_some_and(|items| {
            items.len() <= 1_000
                && items.iter().all(|entry| rec(Some(entry)).is_some_and(|e| only_keys(e, &["agentId", "level"]) && ident(e.get("agentId")) && is_notification_level(e.get("level"))))
                && unique_by(items, "agentId")
        })
}

fn is_hidden_agents(agents: V) -> bool {
    list(agents).is_some_and(|items| {
        items.len() <= 100
            && items.iter().all(|entry| rec(Some(entry)).is_some_and(|e| only_keys(e, &["agentId", "hiddenAt"]) && ident(e.get("agentId")) && is_hidden_at(e.get("hiddenAt"))))
            && unique_by(items, "agentId")
    })
}

fn is_sidebar_pins(items: V, updated_at: V) -> bool {
    let items_ok = list(items).is_some_and(|pins| {
        let valid = pins.len() <= 1_000
            && pins.iter().all(|pin| rec(Some(pin)).is_some_and(|p| only_keys(p, &["kind", "id"]) && one_of(&["agent", "channel"], p.get("kind")) && ident(p.get("id"))));
        let mut keys: Vec<(&str, &str)> = Vec::new();
        valid
            && pins.iter().all(|pin| {
                let key = (pin["kind"].as_str().unwrap_or(""), pin["id"].as_str().unwrap_or(""));
                let fresh = !keys.contains(&key);
                keys.push(key);
                fresh
            })
    });
    items_ok && (is_null(updated_at) || string(updated_at).is_some_and(|s| !s.is_empty() && utf16_len(s) <= 64 && jsdate::parse(s).is_some()))
}

/// The places of one member (`isSidebarPlacementsSnapshot`): at most 2000 entries, each `{ parentId, beforeSectionId }`.
fn is_sidebar_placements(placements: V, updated_at: V) -> bool {
    let key_ok = |value: Option<&Value>| string(value).is_some_and(|s| !s.is_empty() && utf16_len(s) <= 200);
    let places_ok = rec(placements).is_some_and(|map| {
        map.len() <= 2_000
            && map.iter().all(|(key, place)| {
                !key.is_empty()
                    && utf16_len(key) <= 200
                    && rec(Some(place)).is_some_and(|p| {
                        only_keys(p, &["parentId", "beforeSectionId"])
                            && ["parentId", "beforeSectionId"].iter().all(|name| p.get(*name).is_some_and(|v| v.is_null()) || key_ok(p.get(*name)))
                    })
            })
    });
    places_ok && (is_null(updated_at) || string(updated_at).is_some_and(|s| !s.is_empty() && utf16_len(s) <= 64 && jsdate::parse(s).is_some()))
}

/// The archived agents and channels of one member (`isSidebarArchiveSnapshot`): at most 5000 ids each.
fn is_sidebar_archive(agents: V, channels: V, updated_at: V) -> bool {
    let ids_ok = |value: V| {
        value.and_then(Value::as_array).is_some_and(|ids| ids.len() <= 5_000 && ids.iter().all(|id| ident(Some(id))))
    };
    ids_ok(agents)
        && ids_ok(channels)
        && (is_null(updated_at) || string(updated_at).is_some_and(|s| !s.is_empty() && utf16_len(s) <= 64 && jsdate::parse(s).is_some()))
}

// ---- isAgentEvent -----------------------------------------------------------------------------------------------------

/// `isAgentEvent`.
pub fn is_agent_event(value: &Value) -> bool {
    let Some(m) = rec(Some(value)) else { return false };
    let Some(kind) = m.get("type").and_then(Value::as_str) else { return false };
    let get = |key: &str| m.get(key);
    let strings = |keys: &[&str]| keys.iter().all(|key| string(get(key)).is_some());
    match kind {
        "channels-changed" => ident(get("channelId")) && is_safe_count(get("revision")),
        "status" => rec(get("status")).is_some(),
        "usage-changed" => rec(get("usage")).is_some(),
        "agents-changed" => all_max(get("agents"), 100, |a| is_client_agent_summary(Some(a))),
        "memories-changed" | "routines-changed" => ident(get("agentId")),
        "agent-session-settings-changed" | "message-pins-changed" | "skills-changed" | "routine-flows-changed" => ident(get("agentId")),
        "workflows-changed" => ident(get("workflowId")) && optional(get("agentId"), id_value),
        "crm-changed" | "vault-changed" | "browser-profiles-changed" | "host-turn-limits-changed" | "library-folders-changed" | "workflow-folders-changed"
        | "usage-credits-changed" | "codebot-credits-changed" => true,
        "channel-memories-changed" | "channel-routines-changed" | "channel-people-changed" => ident(get("channelId")),
        "channel-typing" => ident(get("channelId")) && ident(get("memberId")) && matches!(get("typing"), Some(Value::Bool(_))),
        "sidebar-layout-changed" => is_sidebar_layout_snapshot(get("layout")),
        "hidden-agents-changed" => is_hidden_agents(get("agents")),
        "agent-colors-changed" => color_entries(get("agents"), 1_000, "agentId"),
        "chat-colors-changed" => color_entries(get("agents"), 1_000, "agentId") && color_entries(get("members"), 100, "memberId"),
        "agent-notification-levels-changed" => is_notification_levels(get("server"), get("agents")),
        "sidebar-pins-changed" => is_sidebar_pins(get("items"), get("updatedAt")),
        "sidebar-archive-changed" => is_sidebar_archive(get("agents"), get("channels"), get("updatedAt")),
        "sidebar-placements-changed" => is_sidebar_placements(get("placements"), get("updatedAt")),
        "agent-access-changed" => is_safe_count(get("revision")),
        "conversation" => is_conversation_snapshot(get("snapshot")),
        "conversation-invalidated" => ident(get("agentId")) && is_integer_at_least(get("revision"), 0.0),
        "conversation-page" => rec(get("page")).is_some_and(is_conversation_page),
        "conversation-delta" => strings(&["agentId", "threadId", "turnId", "messageId", "delta", "createdAt"]) && num(get("revision")).is_some(),
        "queue-invalidated" => ident(get("agentId")),
        "queue-changed" => is_queue_snapshot(get("snapshot")),
        "waits-changed" => is_waits_snapshot(get("snapshot")),
        "agent-tasks-changed" => is_tasks_snapshot(get("snapshot")),
        "agent-task-conversation" => ident(get("taskId")) && is_conversation_snapshot(get("snapshot")),
        "agent-task-conversation-delta" => {
            ident(get("taskId")) && strings(&["agentId", "threadId", "turnId", "messageId", "delta", "createdAt"]) && num(get("revision")).is_some()
        }
        "turn-progress" => {
            ident(get("agentId"))
                && ident(get("threadId"))
                && ident(get("turnId"))
                && string(get("detail")).is_some_and(|d| !d.is_empty() && utf16_len(d) <= 2_000)
                && optional(get("running"), |v| flag(Some(v)))
                && optional(get("activity"), |v| bounded(Some(v), 128))
                && optional(get("error"), |v| bounded(Some(v), 500))
        }
        "thread-turn-completed" => {
            ident(get("taskId"))
                && flag(get("routine"))
                && get("turn").is_some_and(|turn| {
                    turn.is_object() && turn.get("type").and_then(Value::as_str) == Some("turn-completed") && is_agent_event(turn)
                })
        }
        "turn-started" | "turn-completed" => {
            strings(&["agentId", "threadId", "turnId"])
                && optional(get("origin"), |v| one_of(&["user", "routine", "agent", "unknown"], Some(v)))
                && optional(get("quiet"), |v| is_true(Some(v)))
                && optional(get("continues"), |v| is_true(Some(v)))
        }
        "prompt" => {
            is_string_or_number(get("requestId"))
                && strings(&["agentId", "threadId", "turnId"])
                && all_max(get("questions"), 32, is_prompt_question)
                && optional(get("detached"), |v| is_true(Some(v)))
        }
        "agent-input-resolved" => {
            matches!(get("kind").and_then(Value::as_str), Some("prompt" | "approval")) && is_string_or_number(get("requestId")) && string(get("agentId")).is_some()
        }
        "browser-takeover-requested" => is_takeover_request(get("request")),
        "browser-takeover-resolved" => is_string_or_number(get("requestId")) && string(get("agentId")).is_some(),
        "approval" => is_approval(get("approval")),
        "runtime-snapshot" => is_runtime_snapshot(get("snapshot")),
        "browser-changed" => list(get("tabs")).is_some() && (is_null(get("activeTabId")) || string(get("activeTabId")).is_some()),
        "browser-control-changed" => rec(get("state")).is_some(),
        "browser-user-control-changed" => all(get("tabIds"), Value::is_string),
        "browser-page-state-changed" => all(get("tabs"), |tab| {
            rec(Some(tab)).is_some_and(|t| string(t.get("tabId")).is_some() && flag(t.get("canGoBack")) && flag(t.get("canGoForward")))
        }),
        "browser-permissions-changed" => all(get("requests"), |request| {
            rec(Some(request)).is_some_and(|r| {
                string(r.get("tabId")).is_some()
                    && string(r.get("id")).is_some()
                    && string(r.get("origin")).is_some()
                    && r.get("permission").and_then(Value::as_str) == Some("geolocation")
            })
        }),
        "browser-http-sign-in-changed" => all(get("tabs"), |tab| {
            rec(Some(tab)).is_some_and(|t| string(t.get("tabId")).is_some() && string(t.get("origin")).is_some() && flag(t.get("refused")))
        }),
        "error" => {
            strings(&["code", "message"])
                && optional(get("provider"), |v| is_agent_provider(Some(v)))
                && optional(get("model"), Value::is_string)
                && optional(get("link"), Value::is_string)
        }
        "subagent-failed" => {
            ident(get("agentId")) && ident(get("threadId")) && ident(get("turnId")) && ident(get("subagentId")) && bounded(get("title"), 300)
        }
        "leftover-reminder" => {
            one_of(&["reminder", "job-ask", "job-started"], get("kind"))
                && is_agent_provider(get("provider"))
                && num(get("leftPercent")).is_some_and(|n| (0.0..=100.0).contains(&n))
                && null_or(get("resetsAt"), |v| is_finite(Some(v)))
                && optional(get("job"), |v| bounded(Some(v), 200))
        }
        "usage-limit-reached" => {
            ident(get("agentId")) && is_agent_provider(get("provider")) && null_or(get("resetsAt"), |v| is_finite(Some(v))) && is_safe_count(get("agentCount"))
        }
        _ => false,
    }
}

// ---- isTeamRealtimeEvent ----------------------------------------------------------------------------------------------

fn limited(value: V, max: usize) -> bool {
    string(value).is_some_and(|s| !s.is_empty() && utf16_len(s) <= max)
}

fn is_timestamp(value: V) -> bool {
    limited(value, 64) && string(value).is_some_and(|s| jsdate::parse(s).is_some())
}

fn is_http_url(value: V, max: usize) -> bool {
    limited(value, max) && string(value).is_some_and(|s| Url::parse(s).is_ok_and(|u| matches!(u.scheme(), "http" | "https")))
}

fn is_presence_member(value: &Value) -> bool {
    rec(Some(value)).is_some_and(|m| {
        ident(m.get("id"))
            && limited(m.get("username"), 254)
            && null_or(m.get("email"), |v| limited(Some(v), 254))
            && null_or(m.get("name"), |v| limited(Some(v), 120))
            && optional(m.get("avatarUrl"), |v| v.is_null() || is_http_url(Some(v), 2_048))
            && optional(m.get("chatColor"), |v| is_avatar_color(Some(v)))
            && one_of(&["owner", "admin", "member"], m.get("role"))
            && is_timestamp(m.get("createdAt"))
            && flag(m.get("disabled"))
            && flag(m.get("online"))
            && null_or(m.get("typingAgentId"), id_value)
    })
}

fn is_presence_snapshot(value: V) -> bool {
    rec(value).is_some_and(|m| {
        list(m.get("members")).is_some()
            && null_or(m.get("serverId"), id_value)
            && is_timestamp(m.get("updatedAt"))
            && all_max(m.get("members"), 100, is_presence_member)
    })
}

fn is_direct_message(value: V) -> bool {
    rec(value).is_some_and(|m| {
        ident(m.get("id"))
            && ident(m.get("threadId"))
            && ident(m.get("senderMemberId"))
            && ident(m.get("recipientMemberId"))
            && m.get("senderMemberId") != m.get("recipientMemberId")
            && limited(m.get("text"), 20_000)
            && is_timestamp(m.get("createdAt"))
            && is_safe_count(m.get("sequence"))
    })
}

/// `isTeamRealtimeEvent`.
pub fn is_team_realtime_event(value: &Value) -> bool {
    let Some(m) = rec(Some(value)) else { return false };
    match m.get("type").and_then(Value::as_str) {
        Some("team-identity") => ident(m.get("serverId")) && limited(m.get("serverName"), 32) && null_or(m.get("logoVersion"), id_value),
        Some("team-presence") => is_presence_snapshot(m.get("snapshot")),
        Some("team-direct-message") => {
            if !is_direct_message(m.get("message")) {
                return false;
            }
            let Some(ids) = list(m.get("memberIds")) else { return false };
            let message = &m["message"];
            ids.len() == 2 && ids[0] == message["senderMemberId"] && ids[1] == message["recipientMemberId"]
        }
        Some("team-direct-typing") => {
            ident(m.get("senderMemberId")) && ident(m.get("recipientMemberId")) && m.get("senderMemberId") != m.get("recipientMemberId") && flag(m.get("typing"))
        }
        _ => false,
    }
}
