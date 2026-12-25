//! `ChannelService.event(event)` (`src/backend/channel-service.ts`), the first stage of `#emit` that may take an event:
//! the end of a turn of a channel thread completes its assignment (`complete`), a turn that is not a channel's wakes the
//! pumps, and a changed queue wakes the channels that wait for an agent.
//!
//! Difference from TypeScript: a message that still streams is not copied into the channel (only its finished text).
use super::agent_states::{answered, asked};
use super::capture::{capture, capture_event, capture_late};
use super::complete::complete;
use super::dispatch::wake;
use super::store::store;
use crate::host::AgentHost;
use serde_json::Value;
use std::sync::Arc;

/// Puts the stage in place (`host.intercept_events`); it runs before the stages of the messaging and of the tasks.
pub fn install(host: &Arc<AgentHost>) {
    host.intercept_events(event);
}

/// `event(event)`: whether the channels took the event as their own.
pub fn event(host: &Arc<AgentHost>, event: &Value) -> bool {
    match event.get("type").and_then(Value::as_str) {
        Some("approval" | "prompt" | "browser-takeover-requested") => {
            let thread = ["/threadId", "/approval/threadId", "/request/threadId"].iter().find_map(|path| event.pointer(path)?.as_str());
            if let Some(thread) = thread.map(str::to_string) {
                spawn(host, move |host| asked(&host, &thread));
            }
            false
        }
        Some("conversation") => {
            let thread = event["snapshot"]["threadId"].as_str().unwrap_or_default().to_string();
            if host.channels().asking.has(&thread) {
                spawn(host, move |host| answered(&host, &thread));
            }
            match capture_event(host, &event["snapshot"]) {
                Ok(Some((channel_id, agent_id, turn_id, messages))) => {
                    spawn(host, move |host| capture(&host, &channel_id, &agent_id, &turn_id, &messages));
                }
                Ok(None) => {}
                Err(error) => report(host, &error.message),
            }
            false
        }
        Some("turn-completed") => {
            let thread_id = event.get("threadId").and_then(Value::as_str).unwrap_or_default();
            let channel_id = match store(host).channel_for_thread(thread_id) {
                Ok(found) => found,
                Err(error) => {
                    report(host, &error.message);
                    return false;
                }
            };
            let Some(channel_id) = channel_id else {
                spawn(host, move |host| wake(&host, None));
                return false;
            };
            let thread_id = thread_id.to_string();
            let turn_id = event.get("turnId").and_then(Value::as_str).unwrap_or_default().to_string();
            let status = event.get("status").and_then(Value::as_str).unwrap_or_default().to_string();
            let agent_id = event.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
            let late = event.get("origin").and_then(Value::as_str) == Some("unknown") && status == "completed";
            spawn(host, move |host| {
                let known = store(&host).assignments(&channel_id)?.iter().any(|item| item["turnId"] == turn_id.as_str());
                if late && !known {
                    capture_late(&host, &channel_id, &agent_id, &turn_id)?;
                }
                complete(&host, &channel_id, &turn_id, &status)?;
                super::summaries::after_turn(&host, &channel_id);
                answered(&host, &thread_id)
            });
            true
        }
        Some("queue-changed") => {
            let waiting = host.channels().dispatch.waiting_for_agents();
            for channel_id in &waiting {
                host.channels().dispatch.clear_waiting_for_agents(channel_id);
            }
            if !waiting.is_empty() {
                spawn(host, move |host| waiting.iter().try_for_each(|channel_id| wake(&host, Some(channel_id))));
            }
            false
        }
        _ => false,
    }
}

/// `#dispatchEvent(effect)`: the work runs apart from the emit; a failure goes to `hooks.error`.
fn spawn(host: &Arc<AgentHost>, work: impl FnOnce(Arc<AgentHost>) -> crate::error::AgentResult<()> + Send + 'static) {
    host.spawn(move |host| async move {
        if let Err(error) = work(Arc::clone(&host)) {
            report(&host, &error.message);
        }
    });
}

fn report(host: &AgentHost, message: &str) {
    super::hooks(host).error(message);
}
