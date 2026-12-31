//! The `channel_*` tools of an agent inside a channel task: `ChannelService.tool` (`src/backend/channel-service.ts`)
//! with `#manage`, `#cancelOwnRun`, `channelDraftChange` and `channelRoutineTool` (`channel-management.ts`),
//! `checkChannelReply` (`channel-replies.ts`), `boundedHistoryPage` and `historyMessagePart` (`channel-history.ts`).
//!
//! An answer is the TS value (`{ accepted, reason }`, a history page, ...); a channel failure is `Err` (the router words
//! it for the model).
//!
//! Differences from TypeScript:
//! - `#resultTask` is `#runningTask`: the Rust host does not keep the late provider turns (`#providerTurns`).
//! - `personAgentLevel` is `HostService.channelPersonAgentLevel`: `manage` at this app, else the team member's level.
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::routines::{Input, T, arguments, input, limit, policies, tool_schedule, tool_string};
use crate::channels::builders::{descendants, new_task, require_member};
use crate::channels::commands::{eligible_members, member_name, message, publish, serialize, terminal};
use crate::channels::complete::channel_result_id;
use crate::channels::dispatch::{settled, wake};
use crate::channels::interrupt::interrupt_tasks;
use crate::channels::service::{CHANNEL_REPLY_ID_PREFIX, is_reply_task};
use crate::channels::store::{active_assignment, store};
use crate::channels::writes::ChannelChange;
use crate::error::AgentError;
use crate::host::AgentHost;
use codebot_runtime::js_text::{js_regex, js_trim, utf16_len};
use codebot_runtime::tools::ToolError;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

/// `CHANNEL_ASSIGNMENT_LIMIT`, `CHANNEL_ASSIGNMENT_LIMIT_ERROR`.
const ASSIGNMENT_LIMIT: i64 = 8;
const ASSIGNMENT_LIMIT_ERROR: &str = "The automatic assignment limit was reached. Continue or reassign this task.";
/// `CHANNEL_CHANGE_ITEM_TYPE`.
const CHANGE_ITEM_TYPE: &str = "channel-change";
/// `CHANNEL_REPLY_LIMIT`, `CHANNEL_REPLY_CHARACTERS`.
pub(crate) const REPLY_LIMIT: usize = 2;
const REPLY_CHARACTERS: usize = 2_000;
/// `INPUT_LIMITS.messageText`, `.agentMemoryText`, `.agentDescription`, `.agents`, `.identifier`.
const MESSAGE_TEXT: usize = 100_000;
const AGENT_MEMORY_TEXT: usize = 500;
const AGENT_DESCRIPTION: usize = 2_000;
const AGENTS: usize = 100;
/// `channel-history.ts`.
const HISTORY_PAGE_CHARACTERS: usize = 24_000;
const HISTORY_MESSAGE_CHARACTERS: usize = 16_000;
const HISTORY_TASK_CHARACTERS: usize = 2_000;
const HISTORY_HEAD_SHARE: f64 = 0.75;
/// `CHANNEL_LANGUAGE_RULE`.
pub(crate) const LANGUAGE_RULE: &str = "Write each line for the people in this channel in the language of their messages, not in the language of CodeBot notes, tool results or other members. When the channel instructions or your instructions name a language, use that language.";
const PERSON_REQUEST_REQUIRED: &str = "Only a person's request in this channel can change its members, instructions or routines. This task started from a routine run or from an agent.";
const PERSON_CANCEL_REQUIRED: &str = "Only a person's request in this channel can cancel a run. This task started from a routine run or from an agent.";
const MANAGE_REQUIRED: &str = "All agents of this channel read its instructions and memories, so only a person who can manage each of them can change these. The person who asked cannot. Tell the person to ask the owner or an admin of this server.";
const READ_BY_ALL_AGENTS: [&str; 3] = ["channel_set_instructions", "channel_remember", "channel_forget_memory"];
const ROUTINE_TOOLS: [&str; 4] = ["channel_list_routines", "channel_create_routine", "channel_update_routine", "channel_delete_routine"];
const MANAGEMENT_TOOLS: [&str; 3] = ["channel_add_member", "channel_remove_member", "channel_set_instructions"];
const OWN_LABEL_WORDS: [&str; 10] = ["answer", "check", "here", "item", "note", "reply", "report", "result", "summary", "update"];

fn failed(message: impl Into<String>) -> ToolError {
    ToolError::Failed(message.into())
}

fn agent_failed(error: AgentError) -> ToolError {
    ToolError::Failed(error.message)
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn int(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn ids(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

fn refusal(reason: impl Into<String>) -> Value {
    json!({ "accepted": false, "reason": reason.into() })
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// `text.slice(from, to)` in UTF-16 units.
fn slice(all: &[u16], from: usize, to: usize) -> String {
    let to = to.min(all.len());
    String::from_utf16_lossy(&all[from.min(to)..to])
}

/// A safe non-negative integer argument.
fn whole(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_f64).filter(|number| number.fract() == 0.0 && *number >= 0.0 && *number <= 9_007_199_254_740_991.0).map(|number| number as i64)
}

/// The running assignment of the turn (`#runningTask`).
struct Running {
    channel: Value,
    assignment: Value,
    tasks: Vec<Value>,
    task: Value,
}

fn running_task(host: &AgentHost, channel_id: &str, agent_id: &str, turn_id: &str) -> Res<Running> {
    let channels = store(host);
    let channel = channels.channel(channel_id).map_err(agent_failed)?;
    require_member(host, &channel, agent_id).map_err(agent_failed)?;
    let assignment = channels
        .assignments(channel_id)
        .map_err(agent_failed)?
        .into_iter()
        .find(|item| s(item, "agentId") == agent_id && s(item, "turnId") == turn_id && active_assignment(item));
    let Some(assignment) = assignment.filter(|_| channel["archived"] != true) else {
        return Err(failed("The channel assignment is no longer active."));
    };
    let tasks = channels.tasks(channel_id).map_err(agent_failed)?;
    let Some(task) = tasks
        .iter()
        .find(|item| item["id"] == assignment["taskId"] && item["revision"] == assignment["taskRevision"] && item["state"] == "running")
        .cloned()
    else {
        return Err(failed("The channel task has changed."));
    };
    Ok(Running { channel, assignment, tasks, task })
}

/// `isMemberThinking(message)`.
pub(crate) fn is_member_thinking(entry: &Value) -> bool {
    static REASONING: OnceLock<fancy_regex::Regex> = OnceLock::new();
    let reasoning = REASONING.get_or_init(|| js_regex(r":(?:reasoning|thought(?::\d+)?)$", true, false));
    let body = &entry["message"];
    body["author"] == "assistant" && body["itemType"] == "commentary" && reasoning.is_match(s(body, "id")).unwrap_or(false)
}

/// `withoutOwnNameLabel(text, name)`: a leading "Name:" label of the agent's own name goes.
pub(crate) fn without_own_name_label(text: &str, name: &str) -> String {
    static LABEL: OnceLock<fancy_regex::Regex> = OnceLock::new();
    let own = name.trim().to_lowercase();
    let label = LABEL.get_or_init(|| js_regex(r"^\s*(?:\*\*|__)?([^\n:*_]{1,80}?)\s*(?:\*\*|__)?\s*:\s*(?:\*\*|__)?\s*", true, false));
    let Ok(Some(found)) = label.captures(text) else { return text.to_string() };
    let (Some(whole), Some(first)) = (found.get(0), found.get(1)) else { return text.to_string() };
    if own.is_empty() || first.as_str().is_empty() {
        return text.to_string();
    }
    let label = first.as_str().trim().to_lowercase();
    let word = label.strip_prefix(&format!("{own} ")).map(str::trim);
    if label != own && !word.is_some_and(|word| OWN_LABEL_WORDS.contains(&word)) {
        return text.to_string();
    }
    let rest = &text[whole.end()..];
    if rest.trim().is_empty() { text.to_string() } else { rest.to_string() }
}

/// `historyMessage(message)`: the fields the history shows.
fn history_message(entry: &Value) -> Value {
    let body = &entry["message"];
    let mut out = Map::new();
    for key in ["id", "channelId", "sequence", "author", "taskId", "superseded"] {
        if let Some(value) = entry.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    if let Some(answered) = body.pointer("/uiBlock/state/respondedBy").filter(|value| !value.is_null()) {
        out.insert("answeredBy".into(), answered.clone());
    }
    let mut shown = Map::new();
    for key in ["id", "author", "text", "createdAt", "status", "itemType", "source", "replyToMessageId", "attachments", "questionPrompt"] {
        if let Some(value) = body.get(key) {
            shown.insert(key.into(), value.clone());
        }
    }
    out.insert("message".into(), Value::Object(shown));
    Value::Object(out)
}

fn cut_text(text: &str) -> String {
    let all = units(text);
    if all.len() > HISTORY_TASK_CHARACTERS { format!("{}…", slice(&all, 0, HISTORY_TASK_CHARACTERS)) } else { text.to_string() }
}

/// `boundedHistoryPage(page)`.
fn bounded_history_page(channel: &Value, messages: &[Value], tasks: &[Value], older_cursor: &Value, through: &Value) -> Value {
    let mut cut_messages: Vec<Value> = Vec::new();
    let head = (HISTORY_MESSAGE_CHARACTERS as f64 * HISTORY_HEAD_SHARE).floor() as usize;
    let tail = HISTORY_MESSAGE_CHARACTERS - head;
    let mut kept: Vec<Value> = Vec::new();
    let mut size = 0;
    for entry in messages.iter().rev() {
        let mut shown = history_message(entry);
        let text = s(&entry["message"], "text");
        let all = units(text);
        let was_cut = all.len() > HISTORY_MESSAGE_CHARACTERS;
        if was_cut {
            let id = s(entry, "id");
            cut_messages.push(json!({ "messageId": id, "totalCharacters": all.len() }));
            shown["message"]["text"] = json!(format!(
                "{}\n[{} characters left out. Call channel_history with messageId \"{id}\" and offset {head} to read them.]\n{}",
                slice(&all, 0, head),
                all.len() - head - tail,
                slice(&all, all.len() - tail, all.len())
            ));
        }
        let length = utf16_len(&serde_json::to_string(&shown).unwrap_or_default());
        if !kept.is_empty() && size + length > HISTORY_PAGE_CHARACTERS {
            if was_cut {
                cut_messages.pop();
            }
            break;
        }
        kept.insert(0, shown);
        size += length;
    }
    let task_ids: HashSet<&str> = kept.iter().filter_map(|entry| entry["taskId"].as_str()).collect();
    let tasks: Vec<Value> = tasks
        .iter()
        .filter(|task| task["id"].as_str().is_some_and(|id| task_ids.contains(id)))
        .map(|task| {
            let mut task = task.clone();
            task["instruction"] = json!(cut_text(s(&task, "instruction")));
            task["expectedResult"] = json!(cut_text(s(&task, "expectedResult")));
            task
        })
        .collect();
    let older = if kept.len() < messages.len() { kept.first().map_or(older_cursor.clone(), |entry| entry["sequence"].clone()) } else { older_cursor.clone() };
    json!({
        "channel": channel,
        "messages": kept,
        "tasks": tasks,
        "olderCursor": older,
        "throughSequence": through,
        "cutMessages": cut_messages,
    })
}

/// `historyMessagePart(message, offset)`.
fn history_message_part(entry: &Value, offset: usize) -> Value {
    let all = units(s(&entry["message"], "text"));
    let end = all.len().min(offset + HISTORY_MESSAGE_CHARACTERS);
    json!({
        "messageId": entry["id"],
        "sequence": entry["sequence"],
        "author": entry["author"],
        "offset": offset,
        "nextOffset": if end < all.len() { json!(end) } else { Value::Null },
        "totalCharacters": all.len(),
        "text": slice(&all, offset, end),
    })
}

/// `channel_history`.
async fn history(host: &Arc<AgentHost>, channel_id: &str, args: &Value) -> Res<Value> {
    let channels = store(host);
    let reset = channels.context_reset_sequence(channel_id).map_err(agent_failed)?;
    if let Some(attachment_id) = args.get("attachmentId").and_then(Value::as_str) {
        let found = channels.messages(channel_id, None, None).map_err(agent_failed)?.iter().any(|entry| {
            int(entry, "sequence") > reset
                && entry.pointer("/message/attachments").and_then(Value::as_array).is_some_and(|list| list.iter().any(|item| s(item, "id") == attachment_id))
        });
        if !found {
            return Err(failed("Attachment not found in this channel."));
        }
        return match crate::mailbox::service::resolve_attachment(host, attachment_id).await.map_err(agent_failed)? {
            Some(attachment) => Ok(attachment),
            None => Err(failed("The attachment is unavailable.")),
        };
    }
    if let Some(message_id) = args.get("messageId").and_then(Value::as_str) {
        let entry = channels.message(channel_id, message_id).map_err(agent_failed)?;
        let Some(entry) = entry.filter(|entry| int(entry, "sequence") > reset && !is_member_thinking(entry)) else {
            return Err(failed("Message not found in this channel."));
        };
        let offset = whole(args.get("offset")).unwrap_or(0) as usize;
        return Ok(history_message_part(&crate::channels::visiting::marked(&entry), offset));
    }
    let page = channels.page(channel_id, whole(args.get("beforeSequence")), 100).map_err(agent_failed)?;
    let all: Vec<Value> = page["messages"].as_array().cloned().unwrap_or_default();
    let shown: Vec<Value> = all.iter().filter(|entry| int(entry, "sequence") > reset).cloned().collect();
    let older = if shown.len() < all.len() { Value::Null } else { page["olderCursor"].clone() };
    let visible: Vec<Value> = shown.iter().filter(|entry| !is_member_thinking(entry)).map(crate::channels::visiting::marked).collect();
    let floor = crate::channels::people::agent_floor(&page["channel"]);
    let tasks = if floor > 0 {
        channels.tasks_since(channel_id, floor + 1).map_err(agent_failed)?
    } else {
        page["tasks"].as_array().cloned().unwrap_or_default()
    };
    Ok(bounded_history_page(&page["channel"], &visible, &tasks, &older, &page["throughSequence"]))
}

/// `canonicalWorkspace(path)`: the real path, or the real path of the nearest existing parent with the rest.
fn canonical_workspace(path: &std::path::Path) -> Res<String> {
    match codebot_bridge::paths::real_path(path) {
        Ok(real) => Ok(real.to_string_lossy().into_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                return Ok(path.to_string_lossy().into_owned());
            };
            let parent = canonical_workspace(parent)?;
            Ok(std::path::Path::new(&parent).join(name).to_string_lossy().into_owned())
        }
        Err(error) => Err(failed(error.to_string())),
    }
}

/// `dependsOn(tasks, id, target)`.
fn depends_on(tasks: &[Value], id: &str, target: &str, seen: &mut HashSet<String>) -> bool {
    if id == target {
        return true;
    }
    if !seen.insert(id.to_string()) {
        return false;
    }
    let Some(task) = tasks.iter().find(|item| s(item, "id") == id) else { return false };
    ids(&task["dependencies"]).iter().any(|dependency| depends_on(tasks, dependency, target, seen))
}

/// `requestReplyCount(tasks, root)`.
fn request_reply_count(tasks: &[Value], root: &Value) -> usize {
    let roots: HashSet<&str> = tasks
        .iter()
        .filter(|item| item["parentTaskId"].is_null() && item["requestMessageId"] == root["requestMessageId"])
        .filter_map(|item| item["id"].as_str())
        .collect();
    tasks
        .iter()
        .filter(|item| {
            !item["parentTaskId"].is_null()
                && roots.contains(s(item, "rootTaskId"))
                && item["sourceMessageIds"].get(0).and_then(Value::as_str).is_some_and(|id| id.starts_with(CHANNEL_REPLY_ID_PREFIX))
        })
        .count()
}

/// `foldMemoryText(text)`.
fn fold_memory_text(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let normalized: String = text.nfkc().collect();
    let replaced: String = normalized
        .chars()
        .map(|c| match c {
            '\u{2018}'..='\u{201f}' | '"' | '`' => '\'',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            other => other,
        })
        .collect();
    replaced.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// `memoriesChanged(channelId)`.
fn memories_changed(host: &Arc<AgentHost>, channel_id: &str) {
    host.emit(json!({ "type": "channel-memories-changed", "channelId": channel_id }));
}

fn memory_db<T>(host: &AgentHost, work: impl FnOnce(&codebot_db::channel_memory::ChannelMemoryStore<'_>) -> codebot_db::schema::Result<T>) -> Res<T> {
    host.with_db(|db| work(&codebot_db::channel_memory::ChannelMemoryStore::new(db)))
        .map_err(agent_failed)?
        .map_err(|error| failed(error.to_string()))
}

/// `channel_forget_memory`.
fn forget_memory(host: &Arc<AgentHost>, channel_id: &str, args: &Value) -> Res<Value> {
    static ID: OnceLock<fancy_regex::Regex> = OnceLock::new();
    static PREFIX: OnceLock<fancy_regex::Regex> = OnceLock::new();
    let given = args.get("memoryId").and_then(Value::as_str).map(js_trim).unwrap_or_default().to_string();
    let id_pattern = ID.get_or_init(|| js_regex(r"^\[([^\]\s]+)\]", true, false));
    let memory_id = id_pattern.captures(&given).ok().flatten().and_then(|found| found.get(1).map(|id| id.as_str().to_string())).unwrap_or_else(|| given.clone());
    let text = match args.get("text").and_then(Value::as_str) {
        Some(text) => text.to_string(),
        None => PREFIX.get_or_init(|| js_regex(r"^\[[^\]\s]+\]\s*", true, false)).replace(&given, "").into_owned(),
    };
    if memory_id.is_empty() && js_trim(&text).is_empty() {
        return Err(failed("Provide the memoryId of the memory."));
    }
    let mut deleted = !memory_id.is_empty() && memory_db(host, |memories| memories.delete(channel_id, &memory_id))?;
    if !deleted && !js_trim(&text).is_empty() {
        let target = js_trim(&text).to_string();
        let entries = memory_db(host, |memories| memories.list(channel_id))?;
        let folded = fold_memory_text(&target);
        let similar: Vec<_> = entries.iter().filter(|entry| fold_memory_text(&entry.text) == folded).collect();
        let found = entries
            .iter()
            .find(|entry| entry.text == target)
            .or_else(|| entries.iter().find(|entry| entry.text.to_lowercase() == target.to_lowercase()))
            .or_else(|| if similar.len() == 1 { similar.first().copied() } else { None });
        if let Some(found) = found {
            deleted = memory_db(host, |memories| memories.delete(channel_id, &found.id))?;
        }
    }
    if !deleted {
        return Ok(refusal(format!(
            "No channel memory matches that {}. Give the memoryId in brackets at the start of its line in the channel memories.",
            if memory_id.is_empty() { "text" } else { "memoryId" }
        )));
    }
    memories_changed(host, channel_id);
    Ok(json!({ "accepted": true }))
}

/// `channel_remember`.
fn remember(host: &Arc<AgentHost>, channel_id: &str, turn_id: &str, operation_id: &str, args: &Value) -> Res<Value> {
    let Some(text) = args.get("text").and_then(Value::as_str).filter(|text| !js_trim(text).is_empty()) else {
        return Err(failed("Provide the memory text."));
    };
    let length = utf16_len(text);
    if length > AGENT_MEMORY_TEXT {
        return Ok(refusal(format!(
            "A channel memory has at most {AGENT_MEMORY_TEXT} characters, and this text has {length}. Save each fact as its own shorter memory."
        )));
    }
    let command = format!("channel-memory:{operation_id}");
    memory_db(host, |memories| memories.save_from_tool(channel_id, text, turn_id, &command))?;
    memories_changed(host, channel_id);
    Ok(json!({ "accepted": true }))
}

/// `#personAgentLevel(personId, agentId)`.
fn person_agent_level(env: &HostEnv, person_id: &str, agent_id: &str) -> Res<String> {
    env.person_agent_level(person_id, agent_id)
}

fn manages_each_agent(channel: &Value, people: &[String], level: &dyn Fn(&str, &str) -> Res<String>) -> Res<bool> {
    for person in people {
        for member in channel["members"].as_array().into_iter().flatten() {
            if access_rank(&level(person, s(member, "agentId"))?) < access_rank("manage") {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn access_rank(level: &str) -> usize {
    ["none", "view", "chat", "manage"].iter().position(|item| *item == level).unwrap_or(0)
}

/// `channelWorkOwners(task, tasks)`.
fn work_owners(task: &Value, tasks: &[Value]) -> HashSet<String> {
    let mut owners = HashSet::new();
    let mut seen = HashSet::new();
    let mut item = Some(task.clone());
    while let Some(current) = item {
        if !seen.insert(s(&current, "id").to_string()) {
            break;
        }
        if let Some(owner) = current["ownerAgentId"].as_str() {
            owners.insert(owner.to_string());
        }
        item = current["parentTaskId"].as_str().and_then(|parent| tasks.iter().find(|candidate| s(candidate, "id") == parent).cloned());
    }
    owners
}

/// A change note of an agent (`note(text)` of `#manage`).
fn change_note(host: &AgentHost, channel_id: &str, task_id: &str, agent: &Value, text: &str) -> Value {
    let mut note = message(host, channel_id, Some(task_id), json!({ "kind": "agent", "id": agent["id"], "name": agent["name"] }), text, None, Some(CHANGE_ITEM_TYPE));
    note["message"]["source"] = json!("system");
    note
}

fn status_text(key: &str, values: &[(&str, &str)]) -> String {
    let params: Vec<(&str, crate::texts::Param<'_>)> = values.iter().map(|(name, value)| (*name, crate::texts::Param::Text(value))).collect();
    crate::texts::text_with(key, &params)
}

/// `open()` of `#manage`: the channel, which must not be archived.
fn open_channel(host: &AgentHost, channel_id: &str) -> Result<Value, AgentError> {
    let current = store(host).channel(channel_id)?;
    if current["archived"] == true {
        return Err(AgentError::new("The channel was archived."));
    }
    Ok(current)
}

/// `channelDraftChange(channel, tool, args, ...)`: the draft and the note text.
fn draft_change(env: &HostEnv, channel: &Value, tool: &str, args: &Value, caller: &str, person: &Value, owners: &HashSet<String>, agent_name: &str) -> Res<(Value, String)> {
    let person_name = s(person, "name");
    let mut draft = json!({
        "name": channel["name"],
        "title": channel["title"],
        "instructions": channel["instructions"],
        "members": channel["members"],
        "leadAgentId": channel["leadAgentId"],
    });
    if tool == "channel_set_instructions" {
        let Some(instructions) = args.get("instructions").and_then(Value::as_str).filter(|text| utf16_len(text) <= AGENT_DESCRIPTION) else {
            return Err(failed(format!("Provide instructions of at most {AGENT_DESCRIPTION} characters.")));
        };
        draft["instructions"] = json!(instructions);
        return Ok((draft, status_text("status.agent.channelInstructionsChanged", &[("agent", agent_name), ("person", person_name)])));
    }
    let Some(agent_id) = args.get("agentId").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
        return Err(failed("Provide the agentId of the member."));
    };
    let members: Vec<Value> = channel["members"].as_array().cloned().unwrap_or_default();
    let member = members.iter().any(|item| s(item, "agentId") == agent_id);
    let agents = crate::channels::hooks(env.host()).agents();
    let known = agents.iter().any(|agent| s(agent, "id") == agent_id);
    let name = member_name(env.host(), agent_id);
    let level = person_agent_level(env, s(person, "id"), agent_id)?;
    if tool == "channel_add_member" {
        if member {
            return Err(failed(format!("{name} is already a member of this channel.")));
        }
        if !known {
            return Err(failed("No agent has that id. Get the id from codebot.list_agents."));
        }
        if access_rank(&level) < access_rank("chat") {
            return Err(failed(format!("The person who asked cannot chat with {name}, so it stays out.")));
        }
        if members.len() >= AGENTS {
            return Err(failed(format!("A channel has at most {AGENTS} members.")));
        }
        let mut next = members.clone();
        next.push(json!({ "agentId": agent_id }));
        draft["members"] = Value::Array(next);
        return Ok((draft, status_text("status.agent.channelMemberAdded", &[("agent", agent_name), ("member", &name), ("person", person_name)])));
    }
    if tool != "channel_remove_member" {
        return Err(failed("Unknown channel tool."));
    }
    if !member || level == "none" {
        return Err(failed(format!("{name} is not a member of this channel.")));
    }
    if agent_id == caller {
        return Err(failed("You cannot remove yourself. Ask a person to do it."));
    }
    if owners.contains(agent_id) {
        return Err(failed(format!("{name} owns the work that this task is part of. Ask a person to remove {name} after it ends.")));
    }
    draft["members"] = Value::Array(members.into_iter().filter(|item| s(item, "agentId") != agent_id).collect());
    if s(channel, "leadAgentId") == agent_id {
        draft["leadAgentId"] = Value::Null;
    }
    Ok((draft, status_text("status.agent.channelMemberRemoved", &[("agent", agent_name), ("member", &name), ("person", person_name)])))
}

fn require_free_name(routines: &[Value], name: &str) -> T<()> {
    let key = js_trim(name).to_lowercase();
    match routines.iter().find(|routine| js_trim(s(routine, "name")).to_lowercase() == key) {
        Some(existing) => input(format!(
            "Routine \"{}\" already exists with routineId {}. Call channel_update_routine to change it instead of creating another.",
            s(existing, "name"),
            s(existing, "id")
        )),
        None => Ok(()),
    }
}

/// `channelRoutineTool(routines, channelId, tool, args, remotePerson)`: the result and the note text of a change.
fn routine_tool(host: &Arc<AgentHost>, channel_id: &str, tool: &str, value: &Value, remote: bool, agent: &str, asker: &Value) -> T<(Value, Option<String>)> {
    let person = s(asker, "name");
    let options = crate::routine_crud::options_for(host, Value::Null, vec![s(asker, "id").to_string()]);
    let all = crate::channel_routines::list(host, channel_id)?;
    let released = |routine: &Value| codebot_catalog::agents::is_released_routine_schedule(routine.pointer("/trigger/schedule").unwrap_or(&Value::Null));
    let visible: Vec<Value> = if remote { all.iter().filter(|routine| released(routine)).cloned().collect() } else { all.clone() };
    let schedule = |input_value: Option<&Value>| -> T<Value> {
        let parsed = tool_schedule(input_value)?;
        if remote && !codebot_catalog::agents::is_released_routine_schedule(&parsed) {
            return input("The person who asked uses CodeBot on another computer, which cannot show a one-time channel routine. Use a repeating schedule.");
        }
        Ok(parsed)
    };
    let routine_name = limit("routineName");
    let instruction_limit = limit("routineInstruction");
    if tool == "channel_list_routines" {
        arguments(value, &[])?;
        return Ok((json!({ "routines": visible }), None));
    }
    if tool == "channel_create_routine" {
        let args = arguments(value, &["name", "instruction", "schedule", "active", "timezone", "limitPolicy", "missedPolicy"])?;
        let active = args.get("active").cloned().unwrap_or(json!(true));
        if !active.is_boolean() {
            return input("active must be a boolean.");
        }
        let name = tool_string(args.get("name"), "name", routine_name, "A routine name is required.")?;
        require_free_name(&all, &name)?;
        let mut create = json!({
            "channelId": channel_id,
            "name": name,
            "instruction": tool_string(args.get("instruction"), "instruction", instruction_limit, "A routine instruction is required.")?,
            "active": active,
            "timezone": match args.get("timezone") {
                None => host.tools().timezone(),
                some => tool_string(some, "timezone", 128, "A routine timezone is required.")?,
            },
            "schedule": schedule(args.get("schedule"))?,
        });
        for (key, value) in policies(args)? {
            create[key] = value;
        }
        let routine = crate::channel_routines::create(host, &create, &options)?;
        let note = status_text("status.agent.channelRoutineCreated", &[("agent", agent), ("routine", s(&routine, "name")), ("person", person)]);
        return Ok((routine, Some(note)));
    }
    let allowed: &[&str] = if tool == "channel_update_routine" {
        &["routineId", "name", "instruction", "schedule", "active", "limitPolicy", "missedPolicy"]
    } else {
        &["routineId"]
    };
    let args = arguments(value, allowed)?;
    let routine_id = tool_string(args.get("routineId"), "routineId", limit("identifier"), "routineId is required.")?;
    let Some(current) = visible.iter().find(|routine| s(routine, "id") == routine_id) else {
        return input(format!("This channel has no scheduled routine with routineId {routine_id}. Call channel_list_routines."));
    };
    if tool == "channel_delete_routine" {
        crate::channel_routines::delete(host, &json!({ "channelId": channel_id, "routineId": routine_id }), false)?;
        let note = status_text("status.agent.channelRoutineDeleted", &[("agent", agent), ("routine", s(current, "name")), ("person", person)]);
        return Ok((json!({ "deleted": true, "routineId": routine_id }), Some(note)));
    }
    if tool != "channel_update_routine" {
        return input("Unknown channel tool.");
    }
    let mut update = Map::new();
    update.insert("channelId".into(), json!(channel_id));
    update.insert("routineId".into(), json!(routine_id));
    for (key, value) in policies(args)? {
        update.insert(key, value);
    }
    if args.get("name").is_some() {
        let name = tool_string(args.get("name"), "name", routine_name, "A routine name is required.")?;
        if js_trim(&name).to_lowercase() != js_trim(s(current, "name")).to_lowercase() {
            require_free_name(&all, &name)?;
        }
        update.insert("name".into(), json!(name));
    }
    if args.get("instruction").is_some() {
        update.insert("instruction".into(), json!(tool_string(args.get("instruction"), "instruction", instruction_limit, "A routine instruction is required.")?));
    }
    if let Some(active) = args.get("active") {
        if !active.is_boolean() {
            return input("active must be a boolean.");
        }
        update.insert("active".into(), active.clone());
    }
    if args.get("schedule").is_some() {
        update.insert("schedule".into(), schedule(args.get("schedule"))?);
    }
    if update.len() == 2 {
        return input("At least one routine update is required.");
    }
    let routine = crate::channel_routines::update(host, &Value::Object(update), &options)?;
    let note = status_text("status.agent.channelRoutineUpdated", &[("agent", agent), ("routine", s(&routine, "name")), ("person", person)]);
    Ok((routine, Some(note)))
}

/// `#manage(channelId, taskId, agentId, operationId, person, tool, args)`.
async fn manage(env: &HostEnv, channel_id: &str, task_id: &str, agent_id: &str, operation_id: &str, person: &Value, tool: &str, args: &Value) -> Res<Value> {
    let host = env.host();
    let agent = json!({ "id": agent_id, "name": member_name(host, agent_id) });
    let receipt = format!("{agent_id}:{operation_id}");
    if crate::channels::commands::committed(host, agent_id, operation_id).map_err(agent_failed)? {
        return Ok(json!({ "accepted": true }));
    }
    if ROUTINE_TOOLS.contains(&tool) {
        let remote = env.remote_person(s(person, "id"))?;
        let (channel, task, tool_name, value, agent_value, asker) =
            (channel_id.to_string(), task_id.to_string(), tool.to_string(), args.clone(), agent.clone(), person.clone());
        let outcome = serialize(host, channel_id, move |host| async move {
            open_channel(&host, &channel)?;
            let (result, note) = match routine_tool(&host, &channel, &tool_name, &value, remote, s(&agent_value, "name"), &asker) {
                Ok(done) => done,
                Err(Input(message)) => return Ok(Err(message)),
            };
            if let Some(note) = note {
                let note = change_note(&host, &channel, &task, &agent_value, &note);
                store(&host).update(&open_channel(&host, &channel)?, ChannelChange { messages: vec![note], ..ChannelChange::default() }, Some(&receipt))?;
                publish(&host, &channel)?;
            }
            Ok(Ok(result))
        })
        .await
        .map_err(agent_failed)?;
        return outcome.map_err(failed);
    }
    let (draft, note_text) = {
        let current = open_channel(host, channel_id).map_err(agent_failed)?;
        let tasks = store(host).tasks(channel_id).map_err(agent_failed)?;
        let owners = match tasks.iter().find(|item| s(item, "id") == task_id) {
            Some(task) => work_owners(task, &tasks),
            None => HashSet::from([agent_id.to_string()]),
        };
        draft_change(env, &current, tool, args, agent_id, person, &owners, s(&agent, "name"))?
    };
    let note = change_note(host, channel_id, task_id, &agent, &note_text);
    let command = json!({ "type": "save", "operationId": operation_id, "channelId": channel_id, "draft": draft, "update": true });
    let actor = agent.clone();
    let channel_key = channel_id.to_string();
    let channel = serialize(host, channel_id, move |host| async move {
        open_channel(&host, &channel_key)?;
        crate::channels::apply::apply(&host, command, actor, vec![note]).await
    })
    .await
    .map_err(agent_failed)?;
    let members: Vec<Value> = channel["members"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|member| json!({ "agentId": member["agentId"], "name": member_name(host, s(member, "agentId")) }))
        .collect();
    Ok(json!({ "accepted": true, "members": members, "leadAgentId": channel["leadAgentId"], "instructions": channel["instructions"] }))
}

fn cancel_refusal(channel_id: &str, agent_id: &str, reason: &str, log_reason: &str) -> Value {
    tracing::warn!(channel_id, agent_id, reason = log_reason, "A channel cancel was refused.");
    refusal(reason)
}

/// `#cancelOwnRun(channelId, callerTask, agentId, operationId, person, args)`.
async fn cancel_own_run(host: &Arc<AgentHost>, channel_id: &str, caller_task: &Value, agent_id: &str, operation_id: &str, person: &Value, args: &Value) -> Res<Value> {
    let Some(task_id) = args.get("taskId").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_string) else {
        return Ok(cancel_refusal(channel_id, agent_id, "Provide the taskId of the run to cancel.", "no task id"));
    };
    let receipt = format!("{agent_id}:{operation_id}");
    let (channel_key, caller, agent, person_name, operation) =
        (channel_id.to_string(), caller_task.clone(), agent_id.to_string(), s(person, "name").to_string(), operation_id.to_string());
    serialize(host, channel_id, move |host| async move {
        let channels = store(&host);
        let channel_id = channel_key.as_str();
        let refuse = |reason: &str, log_reason: &str| cancel_refusal(channel_id, &agent, reason, log_reason);
        if crate::channels::commands::committed(&host, &agent, &operation)? {
            crate::channels::apply::finish_committed(&host, channel_id).await?;
            return Ok(json!({ "accepted": true }));
        }
        let channel = channels.channel(channel_id)?;
        if channel["archived"] == true {
            return Err(AgentError::text("error.backend.channelArchived"));
        }
        let tasks = channels.tasks(channel_id)?;
        let Some(selected) = tasks.iter().find(|item| s(item, "id") == task_id) else {
            return Ok(refuse("No task in this channel has that id. Use the taskId of the request message of the run.", "unknown task"));
        };
        let root = tasks.iter().find(|item| item["id"] == selected["rootTaskId"]);
        let cancelled = root.map(|root| descendants(&tasks, s(root, "id"))).unwrap_or_default();
        let Some(root) = root.filter(|_| !cancelled.is_empty()) else {
            return Ok(refuse("That run has already ended.", "run ended"));
        };
        if s(root, "ownerAgentId") != agent {
            return Ok(refuse("You can cancel only a run that you own. A person can stop other work with the channel controls.", "not the owner"));
        }
        if root["id"] == caller["rootTaskId"] {
            return Ok(refuse("This is the run of your current task. Do not cancel it: finish the task or end your turn.", "own run"));
        }
        let cancelled_ids: HashSet<String> = cancelled.iter().map(|item| s(item, "id").to_string()).collect();
        if tasks.iter().any(|item| {
            !cancelled_ids.contains(s(item, "id")) && !terminal(item) && ids(&item["dependencies"]).iter().any(|dependency| cancelled_ids.contains(dependency))
        }) {
            return Ok(refuse("A task of another run depends on this run. Ask a person to stop and cancel it with the channel controls.", "dependent run"));
        }
        let agent_name = member_name(&host, &agent);
        let first_line = js_trim(s(root, "instruction")).split('\n').next().unwrap_or_default().trim().to_string();
        let characters: Vec<char> = first_line.chars().collect();
        let request = if characters.len() > 80 { format!("{}…", characters[..79].iter().collect::<String>()) } else { first_line };
        let text = status_text("status.agent.channelTaskCancelled", &[("agent", &agent_name), ("person", &person_name), ("task", &request)]);
        let note = change_note(&host, channel_id, s(&caller, "id"), &json!({ "id": agent, "name": agent_name }), &text);
        crate::channels::apply::cancel_tasks(&host, &channel, &cancelled, &receipt, vec![note]).await?;
        Ok(json!({
            "accepted": true,
            "cancelledTaskIds": cancelled.iter().map(|item| item["id"].clone()).collect::<Vec<_>>(),
            "instruction": "The run is cancelled. Its running turns are stopped, and its queued subtasks will not start. Go on with your current task.",
        }))
    })
    .await
    .map_err(agent_failed)
}

/// `ChannelService.tool(channelId, agentId, turnId, callId, tool, args)`.
pub async fn tool(env: &HostEnv, channel_id: &str, agent_id: &str, turn_id: &str, call_id: &str, tool: &str, args: &Value) -> Res<Value> {
    let host = env.host();
    let Running { channel, assignment, tasks, task } = running_task(host, channel_id, agent_id, turn_id)?;
    if !args.is_object() {
        return Err(failed("Provide channel tool arguments."));
    }
    let operation_id = format!("tool:{turn_id}:{call_id}");
    let requester = || crate::channels::builders::requester(host, channel_id, &task, &tasks).map_err(agent_failed);
    if tool == "channel_cancel" {
        let Some(person) = requester()? else { return Err(failed(PERSON_CANCEL_REQUIRED)) };
        return cancel_own_run(host, channel_id, &task, agent_id, &operation_id, &person, args).await;
    }
    if READ_BY_ALL_AGENTS.contains(&tool) {
        let mut people = crate::channels::askers::askers(host, s(&assignment, "deliveryId")).map_err(agent_failed)?;
        people.extend(requester()?.map(|person| s(&person, "id").to_string()));
        people.retain(|person| host.has_smaller_rights(person));
        if !manages_each_agent(&channel, &people, &|person, agent| person_agent_level(env, person, agent))? {
            return Ok(refusal(MANAGE_REQUIRED));
        }
    }
    if MANAGEMENT_TOOLS.contains(&tool) || ROUTINE_TOOLS.contains(&tool) {
        let Some(person) = requester()? else { return Err(failed(PERSON_REQUEST_REQUIRED)) };
        return manage(env, channel_id, s(&task, "id"), agent_id, &operation_id, &person, tool, args).await;
    }
    if tool == "channel_history" {
        return history(host, channel_id, args).await;
    }
    let channels = store(host);
    if channels.db(|db| db.command_result(&format!("channels:{operation_id}"))).map_err(agent_failed)?.is_some() {
        return Ok(json!({ "accepted": true }));
    }
    if is_reply_task(&task) && matches!(tool, "channel_reply" | "channel_assign" | "channel_transfer" | "channel_remember" | "channel_forget_memory") {
        tracing::warn!(channel_id, agent_id, tool, "A channel tool was refused in a reply turn.");
        return Ok(refusal(
            "This turn only answers a member reply. Write your answer as your message; it goes back to that member. Do not mention this refusal.",
        ));
    }
    let result_id = channel_result_id(&assignment);
    if tool == "channel_result" {
        if channels.message(channel_id, &result_id).map_err(agent_failed)?.is_some() {
            return Ok(json!({ "accepted": true }));
        }
        let Some(text) = args.get("text").and_then(Value::as_str).filter(|text| !js_trim(text).is_empty() && utf16_len(text) <= MESSAGE_TEXT) else {
            return Err(failed("Provide a task result."));
        };
        let dependencies = ids(&task["dependencies"]);
        let awaited = ids(&assignment["awaitedTaskIds"]);
        let unanswered = tasks.iter().find(|item| {
            dependencies.iter().any(|id| id == s(item, "id"))
                && item["state"] != "cancelled"
                && (!settled(item, s(item, "state")) || !awaited.iter().any(|id| id == s(item, "id")))
        });
        if let Some(unanswered) = unanswered {
            let name = member_name(host, s(unanswered, "ownerAgentId"));
            let reply = is_reply_task(unanswered);
            let answer = if reply { "answer" } else { "result" };
            let first = if settled(unanswered, s(unanswered, "state")) {
                format!("You continue this task in a new turn with the {answer} of {name}.")
            } else if reply {
                format!("{name} has not answered your reply.")
            } else {
                format!("{name} has not returned the result of your task.")
            };
            return Ok(refusal(format!("{first} End your turn now with no text: you continue this task with its {answer}. Do not mention this refusal.")));
        }
        let name = member_name(host, agent_id);
        let mut result = message(host, channel_id, Some(s(&task, "id")), json!({ "kind": "agent", "id": agent_id, "name": name }), &without_own_name_label(text, &name), Some(result_id.clone()), None);
        result["message"]["author"] = json!("assistant");
        result["message"]["turnId"] = json!(turn_id);
        if is_reply_task(&task) {
            result["message"]["replyToMessageId"] = task["requestMessageId"].clone();
        }
        channels.update(&channel, ChannelChange { messages: vec![result], ..ChannelChange::default() }, Some(&operation_id)).map_err(agent_failed)?;
        publish(host, channel_id).map_err(agent_failed)?;
        return Ok(json!({ "accepted": true, "instruction": "The result is in the shared chat. End your turn now with no more text." }));
    }
    if tool == "channel_reply" {
        let Some(root) = tasks.iter().find(|item| item["id"] == task["rootTaskId"]).cloned() else {
            return Err(failed("The root task is unavailable."));
        };
        let eligible: HashSet<String> = eligible_members(host, &channel).into_iter().collect();
        let refuse_reply = |reason: &str| {
            tracing::warn!(channel_id, agent_id, "A channel reply was refused.");
            Ok(refusal(format!("{reason} Do not mention this refusal.")))
        };
        let text = args.get("text").and_then(Value::as_str).map(js_trim).unwrap_or_default().to_string();
        let Some(target_id) = args.get("messageId").and_then(Value::as_str).filter(|_| !text.is_empty() && utf16_len(&text) <= REPLY_CHARACTERS) else {
            return refuse_reply(&format!(
                "A reply needs messageId, the id of another member's message in this channel, and text of at most {REPLY_CHARACTERS} characters."
            ));
        };
        if channels.message(channel_id, &result_id).map_err(agent_failed)?.is_some() {
            return refuse_reply("You published your result. Do not reply after it.");
        }
        if root["state"] == "completed" || root["state"] == "cancelled" {
            return refuse_reply("This request has ended. Do not reply.");
        }
        let target = channels.message(channel_id, target_id).map_err(agent_failed)?;
        let Some(target) = target.filter(|target| target["message"]["status"] != "streaming") else {
            return refuse_reply("The message is not in this channel, or it is still streaming.");
        };
        if target["author"]["kind"] != "agent" || s(&target["author"], "id") == agent_id {
            return refuse_reply("Reply only to a message of another channel member. Answer a person in your own reply.");
        }
        if crate::channels::visiting::written_by_visiting(&target) {
            return refuse_reply("This is the agent of another person, and a reply does not reach it. To ask it, begin a line of your answer with @ and its name; its answer shows in the chat and does not come back to you.");
        }
        if !eligible.contains(s(&target["author"], "id")) {
            return refuse_reply(&format!("{} takes no work now. Do your task without it.", s(&target["author"], "name")));
        }
        if request_reply_count(&tasks, &root) >= REPLY_LIMIT {
            return refuse_reply(&format!(
                "This request has its {REPLY_LIMIT} member replies. Do not reply again: decide with what you have and finish your task."
            ));
        }
        let sender_name = member_name(host, agent_id);
        let sender = json!({ "kind": "agent", "id": agent_id, "name": sender_name });
        let reply_id = format!("{CHANNEL_REPLY_ID_PREFIX}{}", uuid::Uuid::new_v4());
        let mut reply = message(host, channel_id, Some(s(&task, "id")), sender, &without_own_name_label(&text, &sender_name), Some(reply_id.clone()), None);
        reply["message"]["author"] = json!("assistant");
        reply["message"]["turnId"] = json!(turn_id);
        reply["message"]["replyToMessageId"] = target["id"].clone();
        let mut answer = new_task(host, channel_id, &reply_id, &text, Some(s(&target["author"], "id")));
        answer["parentTaskId"] = task["id"].clone();
        answer["rootTaskId"] = task["rootTaskId"].clone();
        answer["expectedResult"] = json!(format!(
            "This is a reply from channel member {sender_name} ({agent_id}) to your message, not a message from the user and not an assignment. {sender_name} waits for your answer. Answer it in one short message: answer its question, say if you agree, or say what you disagree with and why. Your message goes back to {sender_name}. Do not thank. Do not use channel_reply, channel_assign or channel_transfer, and do not change the channel."
        ));
        let mut parent = task.clone();
        let mut dependencies = task["dependencies"].as_array().cloned().unwrap_or_default();
        dependencies.push(answer["id"].clone());
        parent["dependencies"] = Value::Array(dependencies);
        channels
            .update(&channel, ChannelChange { tasks: vec![parent, answer], messages: vec![reply], ..ChannelChange::default() }, Some(&operation_id))
            .map_err(agent_failed)?;
        publish(host, channel_id).map_err(agent_failed)?;
        wake(host, Some(channel_id)).map_err(agent_failed)?;
        return Ok(json!({
            "accepted": true,
            "messageId": reply_id,
            "instruction": format!(
                "The reply is in the shared chat. End your turn now with no text and do not promise to report back: you continue this task when {} has answered.",
                s(&target["author"], "name")
            ),
        }));
    }
    if tool == "channel_forget_memory" {
        return forget_memory(host, channel_id, args);
    }
    if tool == "channel_remember" {
        return remember(host, channel_id, turn_id, &operation_id, args);
    }
    if tool != "channel_assign" && tool != "channel_transfer" {
        return Err(failed("Unknown channel tool."));
    }
    handoff(host, channel_id, agent_id, tool, &operation_id, &channel, &tasks, &task, args).await
}

/// `channel_assign` and `channel_transfer`.
#[allow(clippy::too_many_arguments)]
async fn handoff(host: &Arc<AgentHost>, channel_id: &str, agent_id: &str, tool: &str, operation_id: &str, channel: &Value, tasks: &[Value], task: &Value, args: &Value) -> Res<Value> {
    let refuse = |reason: &str, log_reason: &str| {
        tracing::warn!(channel_id, agent_id, tool, reason = log_reason, "A channel handoff was refused.");
        Ok(refusal(reason))
    };
    let bounded = |key: &str| args.get(key).and_then(Value::as_str).filter(|text| !js_trim(text).is_empty() && utf16_len(text) <= MESSAGE_TEXT);
    let sources = args.get("sourceMessageIds").and_then(Value::as_array).filter(|list| !list.is_empty() && list.iter().all(Value::is_string));
    let (Some(recipient), Some(work), Some(expected), Some(sources)) = (args.get("recipientAgentId").and_then(Value::as_str), bounded("task"), bounded("expectedResult"), sources) else {
        let reason = "A handoff needs recipientAgentId, task, expectedResult, and sourceMessageIds: the ids of one or more shared channel messages that the task comes from.";
        return refuse(reason, reason);
    };
    let source_ids: Vec<String> = sources.iter().filter_map(Value::as_str).map(str::to_string).collect();
    let channels = store(host);
    let agents = crate::channels::hooks(host).agents();
    if crate::channels::visiting::is_visiting(recipient) {
        let reason = "This is the agent of another person, and it takes no work. To ask it, begin a line of your answer with @ and its name.";
        return refuse(reason, reason);
    }
    if require_member(host, channel, recipient).is_err() {
        if !agents.iter().any(|agent| s(agent, "id") == recipient) {
            let reason = "Set recipientAgentId to the agent id of an available channel member.";
            return refuse(reason, reason);
        }
        let name = member_name(host, recipient);
        let others: Vec<String> = eligible_members(host, channel).into_iter().filter(|id| id != agent_id).collect();
        let mut available: Vec<String> = others.iter().take(20).map(|id| format!("{} ({id})", member_name(host, id))).collect();
        if others.len() > available.len() {
            available.push(format!("{} more", others.len() - available.len()));
        }
        let list = if available.is_empty() { "none".to_string() } else { available.join(", ") };
        return refuse(
            &format!("{name} ({recipient}) is not a member of this channel. Available members: {list}. If the task needs {name}, ask a person in this channel to add it, then end your turn."),
            "The recipient is not a member of this channel.",
        );
    }
    if recipient == agent_id {
        return refuse("Choose another channel member.", "Choose another channel member.");
    }
    for id in &source_ids {
        if channels.message(channel_id, id).map_err(agent_failed)?.is_none() {
            let reason = "A source message is unavailable. Use the ids of shared channel messages.";
            return refuse(reason, reason);
        }
    }
    let Some(root) = tasks.iter().find(|item| item["id"] == task["rootTaskId"]).cloned() else {
        return Err(failed("The root task is unavailable."));
    };
    if tasks.iter().any(|item| {
        item["id"] != root["id"]
            && item["parentTaskId"].is_null()
            && s(item, "ownerAgentId") == recipient
            && item["requestMessageId"] == root["requestMessageId"]
            && !matches!(s(item, "state"), "cancelled" | "failed" | "paused")
    }) {
        let name = member_name(host, recipient);
        return refuse(
            &format!("{name} already answers this request in its own task, and its answer shows in this chat. Do not give this request to it again, and do not write its part yourself: answer only your own part, or say in one short line that {name} answers it. Its answer does not come back to you."),
            "The recipient already answers this request.",
        );
    }
    if int(&root, "assignmentCount") >= ASSIGNMENT_LIMIT {
        let paused: Vec<Value> = descendants(tasks, s(&root, "id"))
            .into_iter()
            .map(|mut item| {
                item["state"] = json!("paused");
                item["revision"] = json!(int(&item, "revision") + 1);
                item["error"] = json!(ASSIGNMENT_LIMIT_ERROR);
                item
            })
            .collect();
        channels.update(channel, ChannelChange { tasks: paused, ..ChannelChange::default() }, Some(operation_id)).map_err(agent_failed)?;
        publish(host, channel_id).map_err(agent_failed)?;
        interrupt_tasks(host, channel_id, &descendants(tasks, s(&root, "id")), false).await.map_err(agent_failed)?;
        return Ok(refusal("The user must continue or reassign the task."));
    }
    let given = args.get("resources").and_then(Value::as_array).filter(|list| list.iter().all(Value::is_string));
    let mut resources: Vec<String> = given.map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    if resources.len() > 64 {
        return refuse("Give at most 64 task resources.", "Give at most 64 task resources.");
    }
    for resource in resources.iter_mut() {
        if let Some(path) = resource.strip_prefix("workspace:").filter(|path| std::path::Path::new(path).is_absolute()) {
            *resource = format!("workspace:{}", canonical_workspace(std::path::Path::new(path))?);
        } else if !matches!(resource.as_str(), "host" | "browser" | "none") {
            let reason = "Use browser, none, or workspace:<absolute path> for task resources.";
            return refuse(reason, reason);
        }
    }
    if resources.iter().any(|resource| utf16_len(resource) > 4096) {
        let reason = "A task resource path is longer than 4096 characters.";
        return refuse(reason, reason);
    }
    let dependencies: Vec<String> = args
        .get("dependencies")
        .and_then(Value::as_array)
        .filter(|list| list.iter().all(Value::is_string))
        .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if dependencies.iter().any(|id| depends_on(tasks, id, s(task, "id"), &mut HashSet::new()) || !tasks.iter().any(|item| s(item, "id") == id)) {
        let reason = "Each dependency must be the id of another task in this channel that does not depend on this task.";
        return refuse(reason, reason);
    }
    let transfer = tool == "channel_transfer";
    let next = if transfer {
        let mut next = task.clone();
        let mut merged = ids(&task["dependencies"]);
        for id in &dependencies {
            if !merged.contains(id) {
                merged.push(id.clone());
            }
        }
        next["ownerAgentId"] = json!(recipient);
        next["instruction"] = json!(work);
        next["expectedResult"] = json!(expected);
        next["sourceMessageIds"] = json!(source_ids);
        next["resources"] = json!(resources);
        next["dependencies"] = json!(merged);
        next["state"] = json!("queued");
        next["revision"] = json!(int(task, "revision") + 1);
        next
    } else {
        let mut next = new_task(host, channel_id, s(task, "requestMessageId"), work, Some(recipient));
        next["parentTaskId"] = task["id"].clone();
        next["rootTaskId"] = task["rootTaskId"].clone();
        next["expectedResult"] = json!(expected);
        next["sourceMessageIds"] = json!(source_ids);
        next["resources"] = json!(resources);
        next["dependencies"] = json!(dependencies);
        next
    };
    let mut parent_update = task.clone();
    if !transfer {
        let mut list = task["dependencies"].as_array().cloned().unwrap_or_default();
        list.push(next["id"].clone());
        parent_update["dependencies"] = Value::Array(list);
    }
    let mut root_update = if root["id"] == task["id"] { parent_update.clone() } else { root.clone() };
    root_update["assignmentCount"] = json!(int(&root, "assignmentCount") + 1);
    let changes = if next["id"] == root["id"] {
        let mut only = next.clone();
        only["assignmentCount"] = root_update["assignmentCount"].clone();
        vec![only]
    } else if root["id"] == task["id"] || transfer {
        vec![root_update, next.clone()]
    } else {
        vec![root_update, parent_update, next.clone()]
    };
    let agent_name = member_name(host, agent_id);
    let recipient_name = member_name(host, recipient);
    let mut note = message(host, channel_id, Some(s(task, "id")), json!({ "kind": "agent", "id": agent_id, "name": agent_name }), &format!("{recipient_name}: {work}"), None, None);
    if let Some(first) = source_ids.first() {
        let root_task_ids: HashSet<&str> = tasks.iter().filter(|item| item["rootTaskId"] == root["id"]).filter_map(|item| item["id"].as_str()).collect();
        let replied = channels.messages(channel_id, None, None).map_err(agent_failed)?.iter().any(|entry| {
            entry.pointer("/message/replyToMessageId").and_then(Value::as_str) == Some(first.as_str())
                && entry["taskId"].as_str().is_some_and(|id| root_task_ids.contains(id))
        });
        if !replied {
            note["message"]["replyToMessageId"] = json!(first);
        }
    }
    channels.update(channel, ChannelChange { tasks: changes, messages: vec![note], ..ChannelChange::default() }, Some(operation_id)).map_err(agent_failed)?;
    publish(host, channel_id).map_err(agent_failed)?;
    wake(host, Some(channel_id)).map_err(agent_failed)?;
    let first = if transfer {
        "Ownership has transferred. End this turn."
    } else {
        "The assigned member will return a result in this chat. End your turn while waiting for required results."
    };
    Ok(json!({ "accepted": true, "taskId": next["id"], "instruction": format!("{first} {LANGUAGE_RULE}") }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_all_agents_read_needs_the_right_to_change_each_of_them() {
        let channel = json!({ "members": [{ "agentId": "own" }, { "agentId": "shared" }] });
        let level = |person: &str, agent: &str| Ok(if person == "manager" || agent == "own" { "manage" } else { "chat" }.to_string());
        let may = |people: &[&str]| {
            let people: Vec<String> = people.iter().map(|person| (*person).to_string()).collect();
            manages_each_agent(&channel, &people, &level).unwrap()
        };
        assert!(may(&[]));
        assert!(may(&["manager"]));
        assert!(!may(&["member"]));
        assert!(!may(&["manager", "member"]));
    }
}
