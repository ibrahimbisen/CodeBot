use super::builders::same_request;
use super::commands::publish;
use super::complete::channel_result_id;
use super::packet::answers_turn;
use super::people::is_people_chat;
use super::service::is_reply_task;
use super::store::{active_assignment, store};
use super::writes::ChannelChange;
use crate::error::AgentResult;
use crate::host::AgentHost;
use crate::tools::channel_tasks::{is_member_thinking, without_own_name_label};
use codebot_db::conversation_queries::read_turn_conversation;
use codebot_runtime::js_text::js_trim;
use codebot_runtime::quiet_runs::{ROUTINE_QUIET_ANSWER_ITEM_TYPE, is_narration_item_id, is_text_answer};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

const RESULT_NOTE_SUFFIX: &str = ":result";

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn has_files(message: &Value) -> bool {
    message["attachments"].as_array().is_some_and(|files| !files.is_empty())
}

fn shows(message: &Value) -> bool {
    let item_type = s(message, "itemType");
    message["author"] == "assistant"
        || message["questionPrompt"].is_object()
        || (has_files(message) && message["author"] != "user")
        || (message["author"] == "system" && (item_type.starts_with("mcp-sign-in:") || item_type.starts_with("setting-link:")))
}

fn is_empty(message: &Value) -> bool {
    message["author"] == "assistant"
        && js_trim(s(message, "text")).is_empty()
        && !has_files(message)
        && !message["questionPrompt"].is_object()
}

struct Turn<'a> {
    host: &'a Arc<AgentHost>,
    channel: Value,
    assignment: Value,
    agent_name: String,
    provider: Option<String>,
    known: HashMap<String, Option<Value>>,
}

impl Turn<'_> {
    fn existing(&mut self, id: &str) -> AgentResult<Option<Value>> {
        if !self.known.contains_key(id) {
            let found = store(self.host).message(s(&self.channel, "id"), id)?;
            self.known.insert(id.to_string(), found);
        }
        Ok(self.known.get(id).cloned().flatten())
    }

    fn entry_id(&mut self, message: &Value) -> AgentResult<Option<String>> {
        let (id, turn_id) = (s(message, "id").to_string(), s(message, "turnId"));
        let narration = message["author"] == "assistant"
            && message["itemType"] == "commentary"
            && is_narration_item_id(Some(&id), self.provider.as_deref());
        if !narration || self.existing(&id)?.is_some() {
            return Ok(Some(id));
        }
        let note = self.host.turns().channel_note(turn_id, &id);
        let result_id = format!("{id}{RESULT_NOTE_SUFFIX}");
        if note == Some("result") || self.existing(&result_id)?.is_some() {
            return Ok(Some(result_id));
        }
        Ok((note != Some("pending")).then_some(id))
    }

    fn entry(&mut self, message: &Value, task: Option<&Value>, tasks: &[Value]) -> AgentResult<Option<Value>> {
        let Some(entry_id) = self.entry_id(message)? else { return Ok(None) };
        let original = self.existing(&entry_id)?;
        let active = active_assignment(&self.assignment);
        if original.is_none() && (!active || is_empty(message)) {
            return Ok(None);
        }
        let mut body = message.clone();
        body["id"] = json!(entry_id);
        let assistant = body["author"] == "assistant";
        if assistant {
            body["text"] = json!(without_own_name_label(s(message, "text"), &self.agent_name));
        }
        let result = self.existing(&channel_result_id(&self.assignment))?;
        if result.as_ref().is_some_and(|result| result["message"]["text"] == body["text"]) {
            return Ok(None);
        }
        let in_turn = |entry: &Value| entry["message"]["turnId"] == message["turnId"];
        let mut end = result.filter(in_turn);
        if end.is_none()
            && let Some(task) = task
        {
            for child in tasks.iter().filter(|child| task["dependencies"].as_array().is_some_and(|ids| ids.contains(&child["id"])) && is_reply_task(child)) {
                end = self.existing(s(child, "requestMessageId"))?.filter(in_turn);
                if end.is_some() {
                    break;
                }
            }
        }
        let plain = matches!(s(&body, "itemType"), "" | "agentMessage" | "final_answer") && !body["questionPrompt"].is_object() && !has_files(&body);
        let follows_end = end.is_some_and(|end| {
            original.as_ref().is_none_or(|original| original["message"]["itemType"] == "commentary" && original["sequence"].as_i64() > end["sequence"].as_i64())
        });
        let quiet = s(&body, "itemType") == ROUTINE_QUIET_ANSWER_ITEM_TYPE
            || (is_text_answer(&body) && self.host.turns().quiet_channel_turn(s(message, "turnId")));
        if assistant && ((plain && follows_end) || quiet) {
            body["itemType"] = json!("commentary");
        }
        if let Some(task) = task.filter(|task| is_reply_task(task))
            && assistant
            && body["itemType"] != "commentary"
            && s(&body, "replyToMessageId").is_empty()
        {
            body["replyToMessageId"] = task["requestMessageId"].clone();
        }
        let current = task.is_some_and(|task| task["revision"] == self.assignment["taskRevision"]);
        let was_superseded = original.as_ref().is_some_and(|original| original["superseded"] == true);
        let id = if was_superseded && current { format!("{entry_id}-revision-{}", self.assignment["taskRevision"]) } else { entry_id.clone() };
        if id != entry_id && original.as_ref().is_some_and(|original| original["message"] == body) {
            return Ok(None);
        }
        let superseded = !current || (id == entry_id && was_superseded);
        if self.existing(&id)?.is_some_and(|previous| previous["message"] == body && previous["superseded"] == superseded) {
            return Ok(None);
        }
        Ok(Some(json!({
            "id": id,
            "channelId": self.channel["id"],
            "sequence": 0,
            "author": { "kind": "agent", "id": self.assignment["agentId"], "name": self.agent_name },
            "taskId": self.assignment["taskId"],
            "superseded": superseded,
            "message": body,
        })))
    }
}

fn assignment_of(assignments: &[Value], agent_id: &str, turn_id: &str, active_turn: &str) -> Option<Value> {
    let own = || assignments.iter().filter(|item| s(item, "agentId") == agent_id);
    own()
        .find(|item| s(item, "turnId") == turn_id)
        .or_else(|| own().find(|item| turn_id == active_turn && s(item, "turnId").is_empty() && active_assignment(item)))
        .cloned()
}

pub fn capture(host: &Arc<AgentHost>, channel_id: &str, agent_id: &str, active_turn: &str, messages: &[Value]) -> AgentResult<()> {
    let channels = store(host);
    if host.channels().commands.is_deleted(channel_id) || !channels.exists(channel_id)? {
        return Ok(());
    }
    let channel = channels.channel(channel_id)?;
    let people_chat = is_people_chat(&channel);
    let assignments = channels.agent_assignments(channel_id, agent_id)?;
    let tasks = channels.tasks(channel_id)?;
    let agent = super::hooks(host).agents().into_iter().find(|agent| s(agent, "id") == agent_id).unwrap_or(Value::Null);
    let agent_name = agent["name"].as_str().unwrap_or("Former member").to_string();
    let mut turns: HashMap<String, Option<Turn<'_>>> = HashMap::new();
    let mut changed = Vec::new();
    for message in messages {
        let turn_id = s(message, "turnId");
        if turn_id.is_empty() || message["status"] == "streaming" || !shows(message) {
            continue;
        }
        if people_chat && is_member_thinking(&json!({ "message": message })) {
            continue;
        }
        let turn = turns.entry(turn_id.to_string()).or_insert_with(|| {
            assignment_of(&assignments, agent_id, turn_id, active_turn).map(|assignment| Turn {
                host,
                channel: channel.clone(),
                assignment,
                agent_name: agent_name.clone(),
                provider: agent["provider"].as_str().map(str::to_string),
                known: HashMap::new(),
            })
        });
        let Some(turn) = turn else { continue };
        let task = tasks.iter().find(|task| task["id"] == turn.assignment["taskId"]).cloned();
        if let Some(entry) = turn.entry(message, task.as_ref(), &tasks)? {
            changed.push(entry);
        }
    }
    if changed.is_empty() {
        return Ok(());
    }
    let written = if changed.len() == 1 {
        channels.capture_message(&channel, changed.remove(0))?
    } else {
        channels.update(&channel, ChannelChange { messages: changed, ..ChannelChange::default() }, None)?
    };
    super::hooks(host).changed(channel_id, written["revision"].as_i64().unwrap_or(0), true);
    Ok(())
}

pub fn capture_event(host: &Arc<AgentHost>, snapshot: &Value) -> AgentResult<Option<(String, String, String, Vec<Value>)>> {
    let thread_id = s(snapshot, "threadId");
    let active_turn = s(snapshot, "activeTurnId");
    if thread_id.is_empty() || active_turn.is_empty() {
        return Ok(None);
    }
    let messages: Vec<Value> = snapshot["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| s(message, "turnId") == active_turn && message["status"] != "streaming" && shows(message))
        .cloned()
        .collect();
    if messages.is_empty() {
        return Ok(None);
    }
    let Some(channel_id) = store(host).channel_for_thread(thread_id)? else { return Ok(None) };
    Ok(Some((channel_id, s(snapshot, "agentId").to_string(), active_turn.to_string(), messages)))
}

pub fn capture_turn(host: &Arc<AgentHost>, channel_id: &str, agent_id: &str, turn_id: &str) -> AgentResult<Vec<Value>> {
    let thread_id = store(host).context(channel_id, agent_id)?.thread_id;
    let stored = host
        .store()?
        .database()
        .with(|db| read_turn_conversation(db.connection(), agent_id, &thread_id, turn_id))?;
    let messages = stored["messages"].as_array().cloned().unwrap_or_default();
    capture(host, channel_id, agent_id, turn_id, &messages)?;
    Ok(messages)
}

pub fn gave_answer(host: &Arc<AgentHost>, assignment: &Value, turn_id: &str, messages: &[Value]) -> AgentResult<bool> {
    if messages.iter().any(|message| s(message, "itemType") == ROUTINE_QUIET_ANSWER_ITEM_TYPE) || host.turns().quiet_channel_turn(turn_id) {
        return Ok(true);
    }
    let channels = store(host);
    let channel_id = s(assignment, "channelId");
    if channels.message(channel_id, &channel_result_id(assignment))?.is_some() {
        return Ok(true);
    }
    Ok(channels.messages(channel_id, None, None)?.iter().any(|entry| {
        entry["author"]["kind"] == "agent"
            && entry["author"]["id"] == assignment["agentId"]
            && s(&entry["message"], "turnId") == turn_id
            && (answers_turn(entry) || has_files(&entry["message"]) || entry["message"]["questionPrompt"].is_object() || entry["message"]["uiBlock"].is_object())
    }))
}

pub fn capture_late(host: &Arc<AgentHost>, channel_id: &str, agent_id: &str, turn_id: &str) -> AgentResult<()> {
    let channels = store(host);
    let channel = channels.channel(channel_id)?;
    if channel["archived"] == true {
        return Ok(());
    }
    let assignments = channels.agent_assignments(channel_id, agent_id)?;
    let Some(mut last) = assignments.into_iter().rfind(|item| !s(item, "turnId").is_empty()) else { return Ok(()) };
    let tasks = channels.tasks(channel_id)?;
    let finished = tasks.iter().any(|task| task["id"] == last["taskId"] && task["state"] == "completed" && task["revision"] == last["taskRevision"]);
    if last["state"] != "completed" || !finished {
        return Ok(());
    }
    let newer = tasks.iter().any(|task| task["id"] != last["taskId"] && same_request(task, &json!({ "sourceMessageIds": [last["requestMessageId"]] })) && task["ownerAgentId"] == agent_id && task["state"] == "running");
    if newer {
        return Ok(());
    }
    let thread_id = channels.context(channel_id, agent_id)?.thread_id;
    let stored = host.store()?.database().with(|db| read_turn_conversation(db.connection(), agent_id, &thread_id, turn_id))?;
    last["state"] = json!("running");
    last["turnId"] = json!(turn_id);
    let agent = super::hooks(host).agents().into_iter().find(|agent| s(agent, "id") == agent_id).unwrap_or(Value::Null);
    let people_chat = is_people_chat(&channel);
    let mut turn = Turn {
        host,
        channel: channel.clone(),
        assignment: last.clone(),
        agent_name: agent["name"].as_str().unwrap_or("Former member").to_string(),
        provider: agent["provider"].as_str().map(str::to_string),
        known: HashMap::new(),
    };
    let task = tasks.iter().find(|task| task["id"] == last["taskId"]);
    let mut messages = Vec::new();
    for message in stored["messages"].as_array().into_iter().flatten() {
        let thinking = people_chat && is_member_thinking(&json!({ "message": message }));
        if message["status"] == "streaming" || !shows(message) || thinking {
            continue;
        }
        messages.extend(turn.entry(message, task, &tasks)?);
    }
    if messages.is_empty() {
        return Ok(());
    }
    channels.update(&channel, ChannelChange { messages, ..ChannelChange::default() }, None)?;
    publish(host, channel_id)?;
    super::visiting::asked_by_agent_turn(host, channel_id, agent_id, turn_id)
}
