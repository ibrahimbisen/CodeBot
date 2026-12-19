use super::people::{Access, access, is_people_chat};
use super::service::is_reply_task;
use super::store::store;
use crate::engine_routes::user_errors::is_fixed_source_text;
use crate::error::AgentResult;
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Default)]
pub struct AskingThreads(Mutex<HashSet<String>>);

impl AskingThreads {
    fn add(&self, thread_id: &str) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).insert(thread_id.to_string());
    }

    fn remove(&self, thread_id: &str) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).remove(thread_id)
    }

    pub fn has(&self, thread_id: &str) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).contains(thread_id)
    }
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub fn agent_states(host: &Arc<AgentHost>, page: &Value) -> AgentResult<Vec<Value>> {
    let channel = &page["channel"];
    if !is_people_chat(channel) {
        return Ok(Vec::new());
    }
    let tasks: Vec<&Value> = page["tasks"].as_array().into_iter().flatten().filter(|task| !is_reply_task(task) && task["state"] != "cancelled").collect();
    if tasks.iter().all(|task| task["state"] == "completed") {
        return Ok(Vec::new());
    }
    let channels = store(host);
    let asking = crate::attention::attention_thread_ids(host)?;
    let threads = channels.contexts(s(channel, "id"))?;
    let asks = |agent_id: &str| threads.iter().any(|(agent, thread)| agent == agent_id && asking.contains(thread));
    let mut working: HashSet<&str> = HashSet::new();
    let mut states = Vec::new();
    for (index, task) in tasks.iter().enumerate() {
        let agent_id = task["ownerAgentId"].as_str().unwrap_or_else(|| s(channel, "leadAgentId"));
        let name = super::commands::member_name(host, agent_id);
        match s(task, "state") {
            "queued" | "running" | "waiting" => {
                if agent_id.is_empty() || !working.insert(agent_id) {
                    continue;
                }
                let state = if asks(agent_id) { "approval" } else { "working" };
                states.push(json!({ "taskId": task["id"], "agentId": agent_id, "name": name, "state": state }));
            }
            "paused" | "failed" => {
                if tasks[index + 1..].iter().any(|later| later["ownerAgentId"] == task["ownerAgentId"]) {
                    continue;
                }
                let request = channels.message(s(channel, "id"), s(task, "requestMessageId"))?;
                let author = request.as_ref().map_or(&Value::Null, |request| &request["author"]);
                let reason = task["error"].as_str().filter(|error| is_fixed_source_text(error));
                states.push(json!({
                    "taskId": task["id"],
                    "agentId": agent_id,
                    "name": name,
                    "state": "failed",
                    "reason": reason,
                    "requestedBy": if author["kind"] == "member" { author["id"].clone() } else { Value::Null },
                }));
            }
            _ => {}
        }
    }
    Ok(states)
}

pub fn earlier_states(host: &Arc<AgentHost>, channel: &Value, viewer: &str) -> AgentResult<Vec<Value>> {
    let Access::Since(since) = access(channel, viewer) else { return Ok(Vec::new()) };
    if since == 0 {
        return Ok(Vec::new());
    }
    let channels = store(host);
    let earlier = channels.earlier(s(channel, "id"), since)?;
    let mut shown: HashSet<String> = HashSet::new();
    let mut states = Vec::new();
    for task in channels.tasks(s(channel, "id"))? {
        let agent_id = task["ownerAgentId"].as_str().unwrap_or_else(|| s(channel, "leadAgentId"));
        if !matches!(s(&task, "state"), "queued" | "running" | "waiting") || !earlier.has(s(&task, "id")) || agent_id.is_empty() || !shown.insert(agent_id.to_string()) {
            continue;
        }
        states.push(json!({ "taskId": task["id"], "agentId": agent_id, "name": super::commands::member_name(host, agent_id), "state": "working", "earlier": true }));
    }
    Ok(states)
}

pub fn asked(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<()> {
    let channels = store(host);
    let Some(channel_id) = channels.channel_for_thread(thread_id)? else { return Ok(()) };
    host.channels().asking.add(thread_id);
    publish_state(host, &channel_id)
}

pub fn answered(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<()> {
    if crate::attention::attention_thread_ids(host)?.iter().any(|id| id == thread_id) || !host.channels().asking.remove(thread_id) {
        return Ok(());
    }
    match store(host).channel_for_thread(thread_id)? {
        Some(channel_id) => publish_state(host, &channel_id),
        None => Ok(()),
    }
}

fn publish_state(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<()> {
    let channel = store(host).channel(channel_id)?;
    if is_people_chat(&channel) {
        super::hooks(host).changed(channel_id, channel["revision"].as_i64().unwrap_or(0), true);
    }
    Ok(())
}
