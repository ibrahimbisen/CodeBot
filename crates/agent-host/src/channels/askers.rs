use super::store::store;
use crate::error::AgentResult;
use crate::host::AgentHost;
use serde_json::Value;
use std::collections::HashSet;

const ROUTINE_AUTHOR: &str = "routine:";

fn texts(value: &Value) -> impl Iterator<Item = &str> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str)
}

pub fn askers(host: &AgentHost, delivery_id: &str) -> AgentResult<Vec<String>> {
    let channels = store(host);
    let Some(assignment) = channels.assignment_for_delivery(delivery_id)? else { return Ok(Vec::new()) };
    let channel_id = assignment["channelId"].as_str().unwrap_or_default();
    let mut people: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut tasks: Vec<String> = assignment["taskId"].as_str().map(str::to_string).into_iter().collect();
    let mut messages: Vec<String> = assignment["requestMessageId"].as_str().map(str::to_string).into_iter().collect();
    while !tasks.is_empty() || !messages.is_empty() {
        for message_id in std::mem::take(&mut messages) {
            if !seen.insert(format!("message:{message_id}")) {
                continue;
            }
            let Some(message) = channels.message(channel_id, &message_id)? else { continue };
            let author = message["author"]["id"].as_str().unwrap_or_default();
            let found: Vec<String> = match (super::dispatch::request_person(Some(&message)), author.strip_prefix(ROUTINE_AUTHOR)) {
                (Some(person), _) => person["id"].as_str().map(str::to_string).into_iter().collect(),
                (None, Some(routine_id)) => crate::channel_routines::askers(host, routine_id)?,
                (None, None) => Vec::new(),
            };
            for id in &found {
                if !people.contains(id) {
                    people.push(id.clone());
                }
            }
            if found.is_empty() {
                tasks.extend(message["taskId"].as_str().map(str::to_string));
            }
        }
        for task_id in std::mem::take(&mut tasks) {
            if !seen.insert(format!("task:{task_id}")) {
                continue;
            }
            let Some(task) = channels.task(channel_id, &task_id)? else { continue };
            messages.extend(task["requestMessageId"].as_str().map(str::to_string));
            messages.extend(texts(&task["sourceMessageIds"]).map(str::to_string));
            tasks.extend(["parentTaskId", "rootTaskId"].iter().filter_map(|key| task[*key].as_str().map(str::to_string)));
        }
    }
    Ok(people)
}

pub fn limited_askers(host: &AgentHost, agent_id: &str, delivery_id: &str) -> AgentResult<Vec<String>> {
    let service = host.services().host();
    Ok(askers(host, delivery_id)?.into_iter().filter(|person| service.sharing_limited_person(person, agent_id)).collect())
}
