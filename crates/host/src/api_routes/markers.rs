//! The marker messages that a peer does not show (`markerSupported`, `conversationForCapabilities`,
//! `conversationSnapshotForCapabilities` and `markerExclusionsForCapabilities` of `request-helpers.ts`).
use std::collections::HashSet;

use serde_json::{Value, json};

use super::RouteRequest;

const ROUTINE_QUIET_ANSWER_ITEM_TYPE: &str = "routine_quiet_answer";
const AGENT_WELCOME_ITEM_TYPE: &str = "agent_welcome";
const CHANNEL_RESUME_ITEM_TYPE: &str = "channel_resume";
const ROUTINE_EVENT_PREFIX: &str = "routine-event:";
const MARKETPLACE_SUGGESTION_PREFIX: &str = "marketplace-suggestion:";
const ROUTINE_RUN_EVENT_PREFIX: &str = "routine-run-event:";
const HOSTED_SITE_EVENT_PREFIX: &str = "hosted-site-event:";
const SETTING_LINK_PREFIX: &str = "setting-link:";
const ROUTINE_QUIET_ANSWERS: &str = "routine-quiet-answers-v1";
const ROUTINE_EVENTS: &str = "routine-event-markers";
const ROUTINE_RUN_EVENTS: &str = "routine-run-event-markers";
const HOSTED_SITE_EVENTS: &str = "hosted-site-event-markers";
const SETTING_LINKS: &str = "setting-link-markers-v1";
const SUBAGENTS: &str = "subagents-v1";

/// `markerSupported(itemType, capabilities)`.
pub fn marker_supported(item_type: Option<&str>, capabilities: &HashSet<String>) -> bool {
    let Some(kind) = item_type else { return true };
    if kind == ROUTINE_QUIET_ANSWER_ITEM_TYPE {
        return capabilities.contains(ROUTINE_QUIET_ANSWERS);
    }
    if kind == AGENT_WELCOME_ITEM_TYPE || kind == CHANNEL_RESUME_ITEM_TYPE {
        return false;
    }
    if kind.starts_with(ROUTINE_EVENT_PREFIX) || kind.starts_with(MARKETPLACE_SUGGESTION_PREFIX) {
        return capabilities.contains(ROUTINE_EVENTS);
    }
    if kind.starts_with(ROUTINE_RUN_EVENT_PREFIX) {
        return capabilities.contains(ROUTINE_RUN_EVENTS);
    }
    if kind.starts_with(HOSTED_SITE_EVENT_PREFIX) {
        return capabilities.contains(HOSTED_SITE_EVENTS);
    }
    if kind.starts_with(SETTING_LINK_PREFIX) {
        return capabilities.contains(SETTING_LINKS);
    }
    true
}

fn supported(message: &Value, capabilities: &HashSet<String>) -> bool {
    marker_supported(message.get("itemType").and_then(Value::as_str), capabilities)
}

/// `conversationSnapshotForCapabilities(snapshot, capabilities)`.
pub fn snapshot_for(mut snapshot: Value, capabilities: &HashSet<String>) -> Value {
    if let Some(messages) = snapshot.get_mut("messages").and_then(Value::as_array_mut) {
        messages.retain(|message| supported(message, capabilities));
        if !capabilities.contains(SUBAGENTS) {
            for message in messages.iter_mut().filter_map(Value::as_object_mut) {
                message.shift_remove("subagents");
            }
        }
    }
    snapshot
}

/// `conversationForCapabilities(conversation, capabilities)`: the read cursor moves back to a message the peer shows.
pub fn conversation_for(mut conversation: Value, request: &RouteRequest<'_>) -> Value {
    let all = conversation.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let through = conversation.pointer("/readState/throughMessageId").and_then(Value::as_str).map(str::to_string);
    if let Some(through) = through {
        let cursor = all
            .iter()
            .position(|message| message.get("id").and_then(Value::as_str) == Some(through.as_str()))
            .and_then(|boundary| {
                all[..=boundary].iter().rev().find(|message| supported(message, request.capabilities())).and_then(|message| message.get("id").cloned())
            })
            .unwrap_or(Value::Null);
        if let Some(state) = conversation.get_mut("readState").and_then(Value::as_object_mut) {
            state.insert("throughMessageId".into(), cursor);
        }
    }
    snapshot_for(conversation, request.capabilities())
}

/// `markerExclusionsForCapabilities(capabilities)`.
pub fn exclusions(request: &RouteRequest<'_>) -> Value {
    json!({
        "excludeRoutineEvents": !request.has(ROUTINE_EVENTS),
        "excludeRoutineRunEvents": !request.has(ROUTINE_RUN_EVENTS),
        "excludeHostedSiteEvents": !request.has(HOSTED_SITE_EVENTS),
        "excludeRoutineQuietAnswers": !request.has(ROUTINE_QUIET_ANSWERS),
        "excludeSettingLinks": !request.has(SETTING_LINKS),
    })
}
