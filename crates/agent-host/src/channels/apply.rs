//! `ChannelService.command` and `apply` (`src/backend/channel-service.ts`) with `parseChannelCommand`
//! (`packages/contracts/src/ipc-chat-channels.ts`): the commands of `agent:channels:command` (`save`, `read`,
//! `archive`, `restore`, `send`, `request`, `stop`, `resume`, `reassign`, `cancel`) and the agents' `handoff`.
//!
//! `#steerEffect` and `steersWhenBusy` are in [`super::steer`]: a correction of a running task joins its running turn.
use super::builders::{TASK_EXPECTED_RESULT, descendants, new_task, recipients, require_member, same_request};
use super::commands::{committed, eligible_members, message, publish, serialize, terminal};
use super::contract::{STORED_CHANNEL_INSTRUCTIONS_LIMIT, is_bounded, is_channel_draft, is_identifier, is_sequence, normalize_channel_draft};
use super::dispatch::{dispatch_hooks, wake};
use super::interrupt::interrupt_tasks;
use super::people;
use super::service::is_reply_task;
use super::store::{active_assignment, store};
use super::writes::ChannelChange;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::mailbox::Io;
use crate::mailbox::ops::{ChannelAttachmentsInput, CommittedChannelAttachments};
use codebot_runtime::js_text::{js_regex, js_trim, utf16_len};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

/// `INPUT_LIMITS.messageText`, `.routineName`, `.agents`, `.agentDescription`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;
const ROUTINE_NAME_LIMIT: usize = 80;
const AGENTS_LIMIT: usize = 100;
const AGENT_DESCRIPTION_LIMIT: usize = 2_000;

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn revision(value: &Value) -> i64 {
    value["revision"].as_i64().unwrap_or(0)
}

fn invalid() -> AgentError {
    AgentError::invalid("Provide a valid channel command.")
}

/// `mentionIds(value)` of `ipc-chat-channels.ts`: absent, or at most 50 unique identifiers.
fn mention_ids_ok(value: Option<&Value>) -> bool {
    let Some(value) = value else { return true };
    let Some(items) = value.as_array() else { return false };
    items.len() <= people::MENTION_LIMIT && items.iter().all(|id| is_identifier(Some(id))) && items.iter().collect::<HashSet<_>>().len() == items.len()
}

/// `parseChannelCommand(value)`.
pub fn parse_command(value: &Value) -> AgentResult<Value> {
    let Some(object) = value.as_object() else { return Err(invalid()) };
    if !is_identifier(object.get("operationId")) || !is_identifier(object.get("channelId")) {
        return Err(invalid());
    }
    let mut out = Map::new();
    out.insert("operationId".into(), object["operationId"].clone());
    out.insert("channelId".into(), object["channelId"].clone());
    let kind = object.get("type").and_then(Value::as_str).unwrap_or_default();
    let nullable_identifier = |key: &str| object.get(key).is_some_and(|found| found.is_null()) || is_identifier(object.get(key));
    let text_ok = |key: &str| is_bounded(object.get(key), MESSAGE_TEXT_LIMIT);
    let mut put = |entries: &[(&str, Value)]| {
        out.insert("type".into(), json!(kind));
        for (key, value) in entries {
            out.insert((*key).to_string(), value.clone());
        }
    };
    let draft = object.get("draft").and_then(normalize_channel_draft);
    match kind {
        "save" if draft.as_ref().is_some_and(|draft| is_channel_draft(draft, STORED_CHANNEL_INSTRUCTIONS_LIMIT)) => {
            let draft = draft.unwrap_or_default();
            let mut fields = Map::new();
            for key in ["name", "title", "instructions", "members", "leadAgentId"] {
                fields.insert(key.into(), draft[key].clone());
            }
            for key in ["isolated", "browser", "icon", "people", "talk", "agentsAnswer"] {
                if let Some(found) = draft.get(key) {
                    fields.insert(key.into(), found.clone());
                }
            }
            put(&[("draft", Value::Object(fields))]);
            if object.get("update") == Some(&Value::Bool(true)) {
                out.insert("update".into(), json!(true));
            }
        }
        "archive" | "restore" => put(&[]),
        "read" if is_sequence(object.get("throughSequence")) => put(&[("throughSequence", object["throughSequence"].clone())]),
        "stop" | "resume" | "reassign" | "cancel" if is_identifier(object.get("taskId")) && nullable_identifier("recipientAgentId") => {
            put(&[("taskId", object["taskId"].clone()), ("recipientAgentId", object["recipientAgentId"].clone())]);
        }
        "send" if {
            let drafts = object.get("attachmentDraftIds").and_then(Value::as_array);
            text_ok("text")
                && nullable_identifier("recipientAgentId")
                && nullable_identifier("replyToMessageId")
                && drafts.is_some_and(|drafts| {
                    drafts.len() <= AGENTS_LIMIT
                        && drafts.iter().all(|id| is_identifier(Some(id)))
                        && drafts.iter().collect::<HashSet<_>>().len() == drafts.len()
                        && (!js_trim(s(value, "text")).is_empty() || !drafts.is_empty())
                })
                && mention_ids_ok(object.get("mentionMemberIds"))
                && object.get("askAgents").is_none_or(Value::is_boolean)
        } =>
        {
            put(&[
                ("text", object["text"].clone()),
                ("recipientAgentId", object["recipientAgentId"].clone()),
                ("replyToMessageId", object["replyToMessageId"].clone()),
                ("attachmentDraftIds", object["attachmentDraftIds"].clone()),
            ]);
            if let Some(mentions) = object.get("mentionMemberIds") {
                out.insert("mentionMemberIds".into(), mentions.clone());
            }
            if object.get("askAgents") == Some(&Value::Bool(true)) {
                out.insert("askAgents".into(), json!(true));
            }
        }
        "request" if {
            let origin = object.get("origin").and_then(Value::as_object);
            text_ok("text")
                && !js_trim(s(value, "text")).is_empty()
                && nullable_identifier("recipientAgentId")
                && is_identifier(object.get("requestMessageId"))
                && origin.is_some_and(|origin| {
                    origin.get("kind") == Some(&json!("routine"))
                        && is_identifier(origin.get("routineId"))
                        && is_bounded(origin.get("routineName"), ROUTINE_NAME_LIMIT)
                        && is_identifier(origin.get("runId"))
                })
        } =>
        {
            let origin = &object["origin"];
            put(&[
                ("text", object["text"].clone()),
                ("recipientAgentId", object["recipientAgentId"].clone()),
                ("requestMessageId", object["requestMessageId"].clone()),
                ("origin", json!({ "kind": "routine", "routineId": origin["routineId"], "routineName": origin["routineName"], "runId": origin["runId"] })),
            ]);
        }
        _ => return Err(invalid()),
    }
    Ok(Value::Object(out))
}

/// `ChannelService.command(command, actor)`: `stop` and `archive` do not wait for the channel's queue.
pub async fn command(host: &Arc<AgentHost>, command: Value, actor: Value) -> AgentResult<Value> {
    let channel_id = s(&command, "channelId").to_string();
    if matches!(s(&command, "type"), "stop" | "archive") {
        return apply(host, command, actor, Vec::new()).await;
    }
    serialize(host, &channel_id, move |host| async move { apply(&host, command, actor, Vec::new()).await }).await
}

/// `#finishCommitted(channelId)`: a command that ran before (its receipt exists) only finishes what it started.
pub(crate) async fn finish_committed(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<Value> {
    let channels = store(host);
    let channel = channels.channel(channel_id)?;
    let assignments: Vec<Value> = channels.assignments(channel_id)?.into_iter().filter(active_assignment).collect();
    let superseded: Vec<Value> = channels
        .tasks(channel_id)?
        .into_iter()
        .filter(|task| assignments.iter().any(|assignment| assignment["taskId"] == task["id"] && assignment["taskRevision"] != task["revision"] && assignment["pendingRevision"] != task["revision"]))
        .collect();
    interrupt_tasks(host, channel_id, &superseded, false).await?;
    wake(host, Some(channel_id))?;
    Ok(channel)
}

/// `#settleUnconfirmedStarts(channelId, tasks)`.
fn settle_unconfirmed_starts(host: &Arc<AgentHost>, channel_id: &str, tasks: &[Value]) -> AgentResult<()> {
    let hooks = dispatch_hooks(host);
    for assignment in store(host).assignments(channel_id)? {
        let delivery = s(&assignment, "deliveryId");
        if !delivery.is_empty() && s(&assignment, "turnId").is_empty() && active_assignment(&assignment) && tasks.iter().any(|task| task["id"] == assignment["taskId"]) {
            hooks.settle_unconfirmed_start(delivery);
        }
    }
    Ok(())
}

/// `#cancelTasks(channel, cancelled, operationId, messages)`.
pub(crate) async fn cancel_tasks(host: &Arc<AgentHost>, channel: &Value, cancelled: &[Value], operation_id: &str, messages: Vec<Value>) -> AgentResult<Value> {
    let tasks = cancelled
        .iter()
        .map(|task| {
            let mut task = task.clone();
            task["state"] = json!("cancelled");
            task["error"] = Value::Null;
            task["revision"] = json!(revision(&task) + 1);
            task
        })
        .collect();
    let result = store(host).update(channel, ChannelChange { tasks, messages, ..ChannelChange::default() }, Some(operation_id))?;
    let channel_id = s(channel, "id").to_string();
    publish(host, &channel_id)?;
    interrupt_tasks(host, &channel_id, cancelled, false).await?;
    wake(host, Some(&channel_id))?;
    Ok(result)
}

fn require_open_agent(channel: &Value, command: &Value, task: &Value) -> AgentResult<()> {
    let owner = Some(s(task, "ownerAgentId")).filter(|owner| !owner.is_empty()).unwrap_or(s(channel, "leadAgentId"));
    if command["closedAgentIds"].as_array().is_some_and(|closed| closed.iter().any(|id| id.as_str() == Some(owner))) {
        return Err(AgentError::text("error.chat.agentNoAccess"));
    }
    Ok(())
}

fn with(task: &Value, change: impl FnOnce(&mut Value)) -> Value {
    let mut task = task.clone();
    change(&mut task);
    task
}

fn merged(channel: &Value, draft: &Value) -> Value {
    let mut channel = channel.clone();
    if let (Some(target), Some(fields)) = (channel.as_object_mut(), draft.as_object()) {
        for (key, value) in fields {
            target.insert(key.clone(), value.clone());
        }
    }
    channel
}

/// `apply(command, actor, notes)`.
pub async fn apply(host: &Arc<AgentHost>, command: Value, actor: Value, notes: Vec<Value>) -> AgentResult<Value> {
    let channels = store(host);
    let channel_id = s(&command, "channelId").to_string();
    let kind = s(&command, "type").to_string();
    let actor_id = s(&actor, "id").to_string();
    let operation_id = format!("{actor_id}:{}", s(&command, "operationId"));
    if committed(host, &actor_id, s(&command, "operationId"))? {
        if !people::may_read(host, &channel_id, &actor_id)? {
            return Err(AgentError::text("error.backend.channelNotFound"));
        }
        return finish_committed(host, &channel_id).await;
    }
    let known = super::hooks(host).agents();
    if kind == "save" {
        return save(host, &command, &known, notes, &operation_id, &actor).await;
    }
    let channel = channels.channel(&channel_id)?;
    // A chat of people is read and changed only by its people (and by its own agents and routines).
    people::require_reader(&channel, &actor_id)?;
    if kind == "read" {
        let result = channels.mark_read(&channel_id, &actor_id, command["throughSequence"].as_i64().unwrap_or(0), s(&command, "operationId"))?;
        publish(host, &channel_id)?;
        return Ok(result);
    }
    if kind == "archive" || kind == "restore" {
        let open: Vec<Value> = channels.tasks(&channel_id)?.into_iter().filter(|task| !terminal(task)).collect();
        if kind == "archive" && open.iter().any(|task| task["state"] == "running") {
            return Err(AgentError::text("error.backend.channelArchiveRunning"));
        }
        let stopped: Vec<Value> = if kind == "archive" { open.clone() } else { Vec::new() };
        let restored: Vec<Value> = if kind == "restore" {
            open.iter()
                .filter(|task| task["state"] == "paused" && s(task, "error").is_empty())
                .map(|task| with(task, |task| task["error"] = json!(crate::texts::text("error.backend.channelTaskStopped"))))
                .collect()
        } else {
            Vec::new()
        };
        let mut tasks: Vec<Value> = stopped.iter().map(|task| with(task, |task| {
            task["state"] = json!("paused");
            task["revision"] = json!(revision(task) + 1);
        })).collect();
        tasks.extend(restored);
        let archived = with(&channel, |channel| channel["archived"] = json!(kind == "archive"));
        let result = channels.update(&archived, ChannelChange { tasks, ..ChannelChange::default() }, Some(&operation_id))?;
        publish(host, &channel_id)?;
        interrupt_tasks(host, &channel_id, &stopped, false).await?;
        if kind == "archive" {
            super::guests::chat_archived(host, &channel_id);
        }
        return Ok(result);
    }
    if channel["archived"] == true {
        return Err(AgentError::text("error.backend.channelArchived"));
    }
    match kind.as_str() {
        "send" => send(host, &channel, &command, &actor, &operation_id).await,
        "request" => request(host, &channel, &command, &operation_id),
        "handoff" => handoff(host, &channel, &command, &actor, &operation_id).await,
        _ => task_command(host, &channel, &command, &operation_id).await,
    }
}

async fn save(host: &Arc<AgentHost>, command: &Value, known: &[Value], notes: Vec<Value>, operation_id: &str, actor: &Value) -> AgentResult<Value> {
    let channels = store(host);
    let channel_id = s(command, "channelId");
    let actor_id = s(actor, "id");
    let existing = if channels.exists(channel_id)? { Some(channels.channel(channel_id)?) } else { None };
    if existing.is_none() && command["update"] == true {
        return Err(AgentError::text("error.backend.channelNotFound"));
    }
    if let Some(existing) = &existing {
        people::require_reader(existing, actor_id)?;
    }
    // The people of the save: the whole list; the host keeps the `since` of a person who is already in the chat.
    let mut draft_value = command["draft"].clone();
    let mut people_change: Option<(Vec<String>, Vec<String>)> = None;
    if draft_value.get("people").is_some() {
        let list = people::next_people(existing.as_ref(), &draft_value["people"], channels.stored_sequence(channel_id)? + 1, actor_id)?;
        people_change = Some(people::changes(existing.as_ref().map_or(&[], people::people), &list));
        if let Some(existing) = &existing {
            people::end_agent_memory(host, existing, &list).await?;
        }
        draft_value["people"] = Value::Array(list);
        if let Some(talk) = people::next_talk(existing.as_ref(), &draft_value) {
            draft_value["talk"] = talk;
        }
    }
    let draft = &draft_value;
    if utf16_len(s(draft, "instructions")) > AGENT_DESCRIPTION_LIMIT && existing.as_ref().is_none_or(|existing| existing["instructions"] != draft["instructions"]) {
        return Err(AgentError::text("error.backend.channelInstructionsTooLong"));
    }
    let current: HashSet<&str> = existing.iter().flat_map(|existing| existing["members"].as_array().into_iter().flatten()).filter_map(|member| member["agentId"].as_str()).collect();
    let draft_members = draft["members"].as_array().cloned().unwrap_or_default();
    for member in &draft_members {
        let id = s(member, "agentId");
        if !current.contains(id) && !known.iter().any(|agent| agent["id"].as_str() == Some(id)) {
            return Err(AgentError::text("error.backend.channelMemberUnavailable"));
        }
    }
    let channel = match &existing {
        Some(existing) => existing.clone(),
        None => channels.create(channel_id, draft),
    };
    let all = channels.tasks(s(&channel, "id"))?;
    let assigned: Vec<&Value> = all
        .iter()
        .filter(|task| !s(task, "ownerAgentId").is_empty() && !draft_members.iter().any(|member| member["agentId"] == task["ownerAgentId"]) && !terminal(task))
        .collect();
    let removed: HashSet<String> = assigned.iter().flat_map(|task| descendants(&all, s(task, "id"))).map(|task| s(&task, "id").to_string()).collect();
    let tasks: Vec<Value> = all.iter().filter(|task| removed.contains(s(task, "id"))).cloned().collect();
    let lead = s(draft, "leadAgentId");
    let waiting: Vec<Value> = if !lead.is_empty() && existing.as_ref().is_none_or(|existing| s(existing, "leadAgentId") != lead && existing["archived"] != true) {
        let required = crate::texts::text("error.backend.channelLeadRequired");
        all.iter().filter(|task| task["state"] == "paused" && s(task, "ownerAgentId").is_empty() && s(task, "error") == required).cloned().collect()
    } else {
        Vec::new()
    };
    let removed_text = crate::texts::text("error.backend.channelAssigneeRemoved");
    let mut changed: Vec<Value> = tasks
        .iter()
        .map(|task| with(task, |task| {
            task["state"] = json!("paused");
            task["revision"] = json!(revision(task) + 1);
            task["error"] = json!(removed_text);
        }))
        .collect();
    changed.extend(waiting.iter().map(|task| with(task, |task| {
        task["state"] = json!("queued");
        task["revision"] = json!(revision(task) + 1);
        task["error"] = Value::Null;
        task["assignmentCount"] = json!(0);
    })));
    let result = channels.update(&merged(&channel, draft), ChannelChange { messages: notes, tasks: changed, ..ChannelChange::default() }, Some(operation_id))?;
    let id = s(&channel, "id").to_string();
    publish(host, &id)?;
    if let Some((added, removed)) = people_change {
        people_changed(host, &result, &added, &removed, actor).await?;
    }
    interrupt_tasks(host, &id, &tasks, false).await?;
    wake(host, Some(&id))?;
    Ok(result)
}

/// A save changed the people: the end of access of the removed people, the event, and the audit entries.
pub(crate) async fn people_changed(host: &Arc<AgentHost>, channel: &Value, added: &[String], removed: &[String], actor: &Value) -> AgentResult<()> {
    if added.is_empty() && removed.is_empty() {
        return Ok(());
    }
    let channel_id = s(channel, "id").to_string();
    for member_id in removed {
        if let Err(error) = end_access(host, channel, member_id).await {
            tracing::warn!(member_id, error = %error.message, "The agent work of a removed person did not stop.");
        }
    }
    let mut event = json!({ "type": "channel-people-changed", "channelId": channel_id });
    if !removed.is_empty() {
        // The people who left learn it too; the Team API takes the list out before it encodes the event.
        event["alsoTo"] = json!(removed);
    }
    host.emit(event);
    super::guests::people_left(host, &channel_id, removed).await;
    super::visiting::people_left(host, &channel_id, removed);
    // The app adds the member names from the team store when it writes the audit entry.
    let name = |id: &String| json!({ "id": id });
    let changes: Vec<Value> = added
        .iter()
        .map(|id| json!({ "kind": "chat-person-added", "channel": { "id": channel_id, "name": channel["name"] }, "member": name(id) }))
        .chain(removed.iter().map(|id| json!({ "kind": "chat-person-removed", "channel": { "id": channel_id, "name": channel["name"] }, "member": name(id) })))
        .collect();
    host.services().agent_events().publish(CHAT_AUDIT_EVENT, &json!([{ "actor": actor, "changes": changes }]));
    Ok(())
}

/// The service event that carries the audit entries of the people of a chat (the app writes them in the server audit log).
pub const CHAT_AUDIT_EVENT: &str = "chat-people-audit";

/// `end of access` of a person (plan 020, rule 5): their typing stops, and the open work that they asked of the agents in
/// this chat is cancelled. Their lists, pages, events, unread count and push stop because the chat has no place for them
/// in `people` ([`people::access`]).
async fn end_access(host: &Arc<AgentHost>, channel: &Value, member_id: &str) -> AgentResult<()> {
    let channels = store(host);
    let channel_id = s(channel, "id").to_string();
    people::typing_ends(host, &channel_id, member_id);
    let mut open = Vec::new();
    for task in channels.tasks(&channel_id)? {
        if terminal(&task) {
            continue;
        }
        let request = channels.message(&channel_id, s(&task, "requestMessageId"))?;
        if request.as_ref().is_some_and(|request| people::written_by(request, member_id)) {
            open.push(task);
        }
    }
    if open.is_empty() {
        return Ok(());
    }
    let current = channels.channel(&channel_id)?;
    cancel_tasks(host, &current, &open, &format!("people-removed:{member_id}:{}", channels.uuid()), Vec::new()).await?;
    Ok(())
}

/// A message of a person in a chat of people that no agent reads: it makes no task and no routing turn.
#[allow(clippy::too_many_arguments)]
fn stored_person_message(
    host: &Arc<AgentHost>,
    current: Value,
    command: &Value,
    actor: &Value,
    operation_id: &str,
    id: &str,
    attached: Option<&CommittedChannelAttachments>,
    text: &str,
) -> AgentResult<Stored> {
    let channels = store(host);
    let current_id = s(&current, "id").to_string();
    let author = json!({ "kind": "member", "id": actor["id"], "name": actor["name"] });
    let mut sent = message(host, &current_id, None, author, text, Some(id.to_string()), None);
    sent["message"]["replyToMessageId"] = command["replyToMessageId"].clone();
    people::keep_mentions(&mut sent, command);
    if let Some(attached) = attached {
        sent["message"]["attachments"] = json!(attached.attachments);
    }
    let result = channels.update(&current, ChannelChange { messages: vec![sent], ..ChannelChange::default() }, Some(operation_id))?;
    Ok(Stored { current, continued: Vec::new(), affected: Vec::new(), resumed: Vec::new(), result, tasks: Vec::new() })
}

/// The part of `send` that stores the message and the tasks.
struct Stored {
    current: Value,
    continued: Vec<Value>,
    affected: Vec<Value>,
    resumed: Vec<Value>,
    result: Value,
    tasks: Vec<Value>,
}

fn pattern(cell: &'static OnceLock<fancy_regex::Regex>, source: &str) -> &'static fancy_regex::Regex {
    cell.get_or_init(|| js_regex(source, true, true))
}

/// `newest(tasks)`: the task whose first source message is the latest (the first of equals).
fn newest<'a>(tasks: &[&'a Value], sequence: &dyn Fn(&Value) -> i64) -> Option<&'a Value> {
    tasks.iter().fold(None, |found: Option<&Value>, task| match found {
        Some(found) if sequence(task) <= sequence(found) => Some(found),
        _ => Some(*task),
    })
}

#[allow(clippy::too_many_lines)]
async fn stored_send(host: &Arc<AgentHost>, channel: &Value, command: &Value, actor: &Value, operation_id: &str, id: &str, attached: Option<&CommittedChannelAttachments>) -> AgentResult<Stored> {
    static RESUME: OnceLock<fancy_regex::Regex> = OnceLock::new();
    static CONTINUE: OnceLock<fancy_regex::Regex> = OnceLock::new();
    let channels = store(host);
    let current = if attached.is_some() { channels.channel(s(channel, "id"))? } else { channel.clone() };
    if current["archived"] == true {
        return Err(AgentError::text("error.backend.channelArchived"));
    }
    let text = attached.map_or_else(|| s(command, "text").to_string(), |attached| attached.text.clone());
    let current_id = s(&current, "id").to_string();
    // People mode (plan 020, rule 1): a message between people starts no agent. Only a leading `@Agent` or
    // `@everyone-agents`, a named recipient, or the "Ask agents" button reaches an agent; nothing is routed otherwise.
    if command["noAgents"] == true {
        return stored_person_message(host, current, command, actor, operation_id, id, attached, &text);
    }
    let decided: Vec<String> = command["decidedAgentIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    if decided.is_empty() && people::people_mode(&current) && command["askAgents"] != true && command["recipientAgentId"].as_str().is_none_or(str::is_empty) {
        let eligible = eligible_members(host, &current);
        if recipients(host, &eligible, &text, None).is_empty() {
            return stored_person_message(host, current, command, actor, operation_id, id, attached, &text);
        }
    }
    let messages = channels.messages(&current_id, None, None)?;
    let reply_to = command["replyToMessageId"].as_str().filter(|reply| !reply.is_empty());
    let referenced = reply_to.and_then(|reply| messages.iter().find(|item| item["id"] == reply)).cloned();
    if reply_to.is_some() && referenced.is_none() {
        return Err(AgentError::text("error.backend.channelReferenceUnavailable"));
    }
    let all_tasks = channels.tasks(&current_id)?;
    let open: Vec<&Value> = all_tasks.iter().filter(|task| !terminal(task)).collect();
    let eligible = eligible_members(host, &current);
    let recipient = command["recipientAgentId"].as_str();
    let named = if decided.is_empty() { recipients(host, &eligible, &text, recipient) } else { decided.into_iter().filter(|agent| eligible.contains(agent)).collect() };
    let running_request = if open.len() == 1 && open[0]["state"] == "running" { Some(open[0]["requestMessageId"].clone()) } else { None };
    let own_request = running_request.as_ref().is_some_and(|request| messages.iter().any(|item| item["id"] == *request && item["author"]["kind"] == "member" && item["author"]["id"] == actor["id"]));
    let running: Option<String> = if own_request { open[0]["ownerAgentId"].as_str().map(str::to_string) } else { None };
    let addressed = running.as_ref().is_some_and(|running| {
        if named.is_empty() { s(&current, "leadAgentId") == running || eligible.iter().all(|agent| agent == running) } else { named.iter().all(|agent| agent == running) }
    });
    let steered = match running.as_deref() {
        Some(running) if referenced.is_none() && attached.is_none() && addressed => {
            dispatch_hooks(host).steers_when_busy(running) || super::steer::steers_when_busy(host, running).await
        }
        _ => false,
    };
    let trimmed = js_trim(&text).to_string();
    let continues = steered
        || pattern(&CONTINUE, r"^(?:also|instead|actually|please change|change that|correction|continue|resume|go on|keep going|yes|no|use that|make it)\b").is_match(&trimmed).unwrap_or(false);
    let roots: Vec<&Value> = open.iter().copied().filter(|task| task["parentTaskId"].is_null()).collect();
    let paused_roots: Vec<&Value> = roots.iter().copied().filter(|task| task["state"] == "paused").collect();
    let open_roots = if paused_roots.is_empty() { roots.clone() } else { paused_roots.clone() };
    let failed_roots: Vec<&Value> = roots.iter().copied().filter(|task| task["state"] == "failed").collect();
    let held: Vec<&Value> = open
        .iter()
        .copied()
        .filter(|task| !task["parentTaskId"].is_null() && open.iter().any(|parent| parent["id"] == task["parentTaskId"] && parent["state"] == "waiting"))
        .collect();
    let paused: Vec<&Value> = paused_roots.iter().copied().chain(held.iter().copied().filter(|task| task["state"] == "paused")).collect();
    let failed: Vec<&Value> = failed_roots.iter().copied().chain(held.iter().copied().filter(|task| task["state"] == "failed")).collect();
    let stopped_tasks = if paused.is_empty() { &failed } else { &paused };
    let sequence = |task: &Value| messages.iter().find(|item| item["id"] == task["sourceMessageIds"][0]).and_then(|item| item["sequence"].as_i64()).unwrap_or(0);
    let newest_stopped = newest(stopped_tasks, &sequence);
    let stopped_request: Vec<&Value> = newest_stopped.map_or_else(Vec::new, |newest| stopped_tasks.iter().copied().filter(|task| same_request(task, newest)).collect());
    let first = named.first();
    let own = |tasks: &[&Value]| -> Option<Value> {
        let mine: Vec<&Value> = tasks.iter().copied().filter(|task| first.is_some_and(|first| task["ownerAgentId"].as_str() == Some(first.as_str()))).collect();
        newest(&mine, &sequence).cloned()
    };
    let recipient_stopped = own(&paused).or_else(|| own(&failed));
    let continued: Vec<Value> = if named.len() > 1 {
        Vec::new()
    } else if let Some(task_id) = referenced.as_ref().and_then(|referenced| referenced["taskId"].as_str()).filter(|task| !task.is_empty()) {
        all_tasks.iter().filter(|task| task["id"] == task_id).cloned().collect()
    } else if !continues {
        Vec::new()
    } else if referenced.is_none() && newest_stopped.is_some() && pattern(&RESUME, r"^(?:continue|resume|go on|keep going)\b").is_match(&trimmed).unwrap_or(false) {
        if first.is_some() { vec![recipient_stopped.or_else(|| newest_stopped.cloned()).unwrap_or_default()] } else { stopped_request.iter().map(|task| (*task).clone()).collect() }
    } else if open.len() == 1 {
        open.iter().map(|task| (*task).clone()).collect()
    } else if referenced.is_none() && roots.len() > 1 && roots.iter().all(|task| same_request(task, roots[0])) && open.iter().all(|task| roots.iter().any(|root| root["id"] == task["rootTaskId"])) {
        open_roots.iter().map(|task| (*task).clone()).collect()
    } else {
        Vec::new()
    };
    let replied_member = if continued.is_empty() && referenced.as_ref().is_some_and(|referenced| s(referenced, "taskId").is_empty() && referenced["author"]["kind"] == "agent") {
        let author = referenced.as_ref().map(|referenced| s(&referenced["author"], "id").to_string()).unwrap_or_default();
        eligible.iter().find(|agent| **agent == author).cloned()
    } else {
        None
    };
    let held_reply = |item: &Value| referenced.is_none() && is_reply_task(item) && held.iter().any(|task| task["id"] == item["id"]);
    let resumed: Vec<Value> = continued
        .iter()
        .enumerate()
        .map(|(index, item)| {
            with(item, |next| {
                next["dependencies"] = json!([]);
                next["requestMessageId"] = if held_reply(item) { item["requestMessageId"].clone() } else { json!(id) };
                if is_reply_task(item) && !held_reply(item) {
                    next["expectedResult"] = json!(TASK_EXPECTED_RESULT);
                }
                let mut sources = item["sourceMessageIds"].as_array().cloned().unwrap_or_default();
                sources = sources[sources.len().saturating_sub(30)..].to_vec();
                sources.push(json!(id));
                next["sourceMessageIds"] = Value::Array(sources);
                next["revision"] = json!(revision(item) + 1);
                next["state"] = json!("queued");
                next["error"] = Value::Null;
                if index == 0
                    && let Some(first) = first
                {
                    next["ownerAgentId"] = json!(first);
                }
            })
        })
        .collect();
    let task = match resumed.first() {
        Some(task) => task.clone(),
        None => new_task(host, &current_id, id, &text, first.map(String::as_str).or(replied_member.as_deref())),
    };
    let mut others: Vec<Value> = resumed.iter().skip(1).cloned().collect();
    others.extend(named.iter().skip(1).map(|agent| new_task(host, &current_id, id, &text, Some(agent))));
    for item in std::iter::once(&task).chain(&others) {
        require_open_agent(&current, command, item)?;
    }
    let author = json!({ "kind": "member", "id": actor["id"], "name": actor["name"] });
    let mut sent = message(host, &current_id, task["id"].as_str(), author, &text, Some(id.to_string()), None);
    sent["message"]["replyToMessageId"] = command["replyToMessageId"].clone();
    people::keep_mentions(&mut sent, command);
    if let Some(attached) = attached {
        sent["message"]["attachments"] = json!(attached.attachments);
    }
    let affected: Vec<Value> = continued.iter().flat_map(|item| descendants(&all_tasks, s(item, "id"))).collect();
    let stopped: Vec<Value> = affected
        .iter()
        .filter(|item| !continued.iter().any(|entry| entry["id"] == item["id"]))
        .map(|item| with(item, |item| {
            item["revision"] = json!(revision(item) + 1);
            item["state"] = json!("paused");
            item["error"] = json!("The parent request changed.");
        }))
        .collect();
    let mut stored_messages: Vec<Value> = messages
        .iter()
        .filter(|entry| continued.iter().any(|item| item["id"] == entry["taskId"]) && entry["author"]["kind"] == "agent")
        .map(|entry| with(entry, |entry| entry["superseded"] = json!(true)))
        .collect();
    stored_messages.push(sent);
    let mut changed = stopped;
    changed.push(task.clone());
    changed.extend(others.iter().cloned());
    let result = channels.update(&current, ChannelChange { messages: stored_messages, tasks: changed, ..ChannelChange::default() }, Some(operation_id))?;
    let mut tasks = vec![task];
    tasks.extend(others);
    Ok(Stored { current, continued, affected, resumed, result, tasks })
}

async fn send(host: &Arc<AgentHost>, channel: &Value, command: &Value, actor: &Value, operation_id: &str) -> AgentResult<Value> {
    let channels = store(host);
    let asks_visiting = people::is_people_chat(channel) && !people::is_internal_actor(s(actor, "id"));
    let visiting = if asks_visiting { super::visiting::named(host, channel, s(command, "text"), command["recipientAgentId"].as_str()) } else { Vec::new() };
    let mut command = command.clone();
    if let Some(fields) = command.as_object_mut() {
        fields.shift_remove("decidedAgentIds");
    }
    if command["recipientAgentId"].as_str().is_some_and(super::visiting::is_visiting) {
        command["recipientAgentId"] = Value::Null;
    }
    if !visiting.is_empty()
        && command["askAgents"] != true
        && recipients(host, &eligible_members(host, channel), s(&command, "text"), command["recipientAgentId"].as_str()).is_empty()
    {
        command["noAgents"] = json!(true);
    }
    if let Some(recipient) = command["recipientAgentId"].as_str() {
        require_member(host, channel, recipient)?;
    }
    let people_chat = people::is_people_chat(channel);
    let mentions = if people_chat { people::mentioned(channel, &command)? } else { Vec::new() };
    if let Some(fields) = command.as_object_mut() {
        fields.remove("mentionMemberIds");
        if !mentions.is_empty() {
            fields.insert("mentionMemberIds".into(), json!(mentions));
        }
    }
    if people_chat && let Some(reply) = command["replyToMessageId"].as_str().filter(|reply| !reply.is_empty()) {
        let since = people::require_reader(channel, s(actor, "id"))?;
        let found = channels.message(s(channel, "id"), reply)?;
        if !found.is_some_and(|found| found["sequence"].as_i64().unwrap_or(0) >= since) {
            return Err(AgentError::text("error.backend.channelReferenceUnavailable"));
        }
    }
    // Agents decide themselves (`decide.rs`): the free rules name the agents now, or the message waits for the check.
    let checked = super::decide::first_rules(host, channel, &mut command, actor, !mentions.is_empty())?;
    let command = &command;
    let id = channels.uuid();
    let drafts: Vec<String> = command["attachmentDraftIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let attached = if drafts.is_empty() {
        None
    } else {
        let guard = Arc::clone(host);
        let channel_id = s(channel, "id").to_string();
        let input = ChannelAttachmentsInput {
            channel_id: channel_id.clone(),
            message_id: id.clone(),
            text: s(command, "text").to_string(),
            draft_ids: drafts,
            source_paths: None,
            sender: None,
            assert_open: Some(Box::new(move || {
                if store(&guard).channel(&channel_id)?["archived"] == true { Err(AgentError::text("error.backend.channelArchived")) } else { Ok(()) }
            })),
        };
        Some(host.mailbox().commit_channel_attachments(input, Io::Spawn).await?)
    };
    let outcome = stored_send(host, channel, command, actor, operation_id, &id, attached.as_ref()).await;
    settle_attachments(host, attached.as_ref(), outcome.is_ok()).await;
    let stored = outcome?;
    let Stored { current, continued, affected, resumed, result, tasks } = stored;
    let current_id = s(&current, "id").to_string();
    let dispatch = dispatch_hooks(host);
    for item in &tasks {
        host.channels().dispatch.try_task(s(item, "id"));
    }
    if !s(&current, "leadAgentId").is_empty() && tasks.iter().any(|item| s(item, "ownerAgentId").is_empty()) {
        dispatch.retry(s(&current, "leadAgentId"));
    }
    publish(host, &current_id)?;
    let sender = actor["id"].as_str().unwrap_or_default();
    // A chat of people starts no workflow: its text is for its people.
    if !sender.starts_with("routine:") && !sender.starts_with("agent:") && !people_chat {
        host.message_received(&[], Some(&current_id), &id, s(command, "text"), None);
    }
    if people_chat && !people::is_internal_actor(sender) {
        people::typing_ends(host, &current_id, sender);
        people::publish_message_push(host, &current, actor, &id, s(command, "text"), &mentions);
        super::visiting::asked(host, &current_id, visiting, &id, s(actor, "name"));
    }
    if checked && tasks.is_empty() {
        super::decide::queue(host, &current_id, &id, actor, command);
    }
    let queued_for: HashSet<String> = tasks
        .iter()
        .filter(|item| !s(item, "ownerAgentId").is_empty() && !continued.iter().any(|entry| entry["id"] == item["id"]))
        .map(|item| s(item, "ownerAgentId").to_string())
        .collect();
    if !queued_for.is_empty() {
        let released = release_questions(host, &current_id, &queued_for, actor);
        if let Err(error) = released {
            super::hooks(host).error(&error.message);
        }
    }
    let rest: Vec<Value> = affected.iter().filter(|item| !continued.iter().any(|entry| entry["id"] == item["id"])).cloned().collect();
    interrupt_tasks(host, &current_id, &rest, false).await?;
    for (index, item) in resumed.iter().enumerate() {
        let Some(before) = continued.get(index) else { continue };
        let stopped = before["state"] == "paused" || before["state"] == "failed";
        let steered = if stopped {
            false
        } else {
            super::steer::steer_correction(host, &current_id, item).await.unwrap_or_else(|error| {
                super::hooks(host).error(&error.message);
                false
            })
        };
        if !steered {
            interrupt_tasks(host, &current_id, std::slice::from_ref(item), true).await?;
        }
    }
    wake(host, Some(&current_id))?;
    Ok(result)
}

/// The agents that the check of [`super::decide`] picked start on a stored message of a person: one task for each
/// agent, with the message as its request. Nothing starts when the chat, the person, the message or the agents
/// changed in the meantime.
pub(super) fn start_decided(host: &Arc<AgentHost>, channel_id: &str, message_id: &str, agents: &[String], actor: &Value, closed: &[String]) -> AgentResult<()> {
    let channels = store(host);
    let current = channels.channel(channel_id)?;
    if current["archived"] == true || !super::decide::auto(&current) || !people::is_person(&current, s(actor, "id")) {
        return Ok(());
    }
    let Some(request) = channels.message(channel_id, message_id)? else { return Ok(()) };
    if !request["taskId"].is_null() || !people::written_by(&request, s(actor, "id")) || super::contract::is_deleted_message(&request) {
        return Ok(());
    }
    let eligible = eligible_members(host, &current);
    let tasks: Vec<Value> = agents
        .iter()
        .filter(|agent| eligible.contains(agent) && !closed.contains(agent) && !super::visiting::is_visiting(agent))
        .map(|agent| new_task(host, channel_id, message_id, s(&request["message"], "text"), Some(agent)))
        .collect();
    let Some(first) = tasks.first() else { return Ok(()) };
    let asked = with(&request, |request| request["taskId"] = first["id"].clone());
    channels.update(&current, ChannelChange { messages: vec![asked], tasks: tasks.clone(), ..ChannelChange::default() }, None)?;
    for task in &tasks {
        host.channels().dispatch.try_task(s(task, "id"));
    }
    publish(host, channel_id)?;
    wake(host, Some(channel_id))
}

/// The `accept` or `revert` of the committed attachments (`Effect.onExit`).
async fn settle_attachments(host: &Arc<AgentHost>, attached: Option<&CommittedChannelAttachments>, succeeded: bool) {
    let Some(attached) = attached else { return };
    if succeeded {
        host.mailbox().accept_channel_attachments(attached, Io::Spawn).await;
    } else if let Err(error) = host.mailbox().revert_channel_attachments(attached, Io::Spawn).await {
        super::hooks(host).error(&error.message);
    }
}

/// The `releaseQuestions` block of `send`: the running turns of the agents that a message of the person was queued for.
fn release_questions(host: &Arc<AgentHost>, channel_id: &str, queued_for: &HashSet<String>, actor: &Value) -> AgentResult<()> {
    let channels = store(host);
    let dispatch = dispatch_hooks(host);
    for assignment in channels.assignments(channel_id)? {
        if assignment["state"] != "running" || !queued_for.contains(s(&assignment, "agentId")) {
            continue;
        }
        let (turn_id, request_id) = (s(&assignment, "turnId"), s(&assignment, "requestMessageId"));
        if turn_id.is_empty() || request_id.is_empty() {
            continue;
        }
        let Some(request) = channels.message(channel_id, request_id)? else { continue };
        if request["author"]["kind"] != "member" || request["author"]["id"] != actor["id"] {
            continue;
        }
        let thread_id = channels.context(channel_id, s(&assignment, "agentId"))?.thread_id;
        dispatch.release_questions(s(&assignment, "agentId"), &thread_id, turn_id);
    }
    Ok(())
}

fn request(host: &Arc<AgentHost>, channel: &Value, command: &Value, operation_id: &str) -> AgentResult<Value> {
    let channel_id = s(channel, "id");
    let recipient = command["recipientAgentId"].as_str();
    if let Some(recipient) = recipient {
        require_member(host, channel, recipient)?;
    }
    let text = s(command, "text");
    let named = recipients(host, &eligible_members(host, channel), text, recipient);
    let request_id = s(command, "requestMessageId");
    let task = new_task(host, channel_id, request_id, text, named.first().map(String::as_str));
    let others: Vec<Value> = named.iter().skip(1).map(|agent| new_task(host, channel_id, request_id, text, Some(agent))).collect();
    let origin = &command["origin"];
    let author = json!({ "kind": "member", "id": format!("routine:{}", s(origin, "routineId")), "name": origin["routineName"] });
    let sent = message(host, channel_id, task["id"].as_str(), author, text, Some(request_id.to_string()), None);
    let mut tasks = vec![task];
    tasks.extend(others);
    let result = store(host).update(channel, ChannelChange { messages: vec![sent], tasks, ..ChannelChange::default() }, Some(operation_id))?;
    publish(host, channel_id)?;
    wake(host, Some(channel_id))?;
    Ok(result)
}

async fn handoff(host: &Arc<AgentHost>, channel: &Value, command: &Value, actor: &Value, operation_id: &str) -> AgentResult<Value> {
    let channels = store(host);
    let channel_id = s(channel, "id").to_string();
    let listed: Vec<String> = command["recipientAgentIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    for agent_id in &listed {
        require_member(host, channel, agent_id)?;
    }
    let text = s(command, "text");
    if listed.is_empty() && s(channel, "leadAgentId").is_empty() && recipients(host, &eligible_members(host, channel), text, None).is_empty() {
        return Err(AgentError::text("error.backend.channelLeadRequired"));
    }
    let id = channels.uuid();
    let paths: Vec<String> = command["sourcePaths"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let attached = if paths.is_empty() {
        None
    } else {
        let guard = Arc::clone(host);
        let watched = channel_id.clone();
        let input = ChannelAttachmentsInput {
            channel_id: channel_id.clone(),
            message_id: id.clone(),
            text: text.to_string(),
            draft_ids: Vec::new(),
            source_paths: Some(paths),
            sender: Some(json!({ "kind": "agent", "agentId": command["senderAgentId"] })),
            assert_open: Some(Box::new(move || {
                if store(&guard).channel(&watched)?["archived"] == true { Err(AgentError::text("error.backend.channelArchived")) } else { Ok(()) }
            })),
        };
        Some(host.mailbox().commit_channel_attachments(input, Io::Spawn).await?)
    };
    let outcome = async {
        let current = if attached.is_some() { channels.channel(&channel_id)? } else { channel.clone() };
        if current["archived"] == true {
            return Err(AgentError::text("error.backend.channelArchived"));
        }
        let text = attached.as_ref().map_or_else(|| text.to_string(), |attached| attached.text.clone());
        let mut named = listed.clone();
        for agent in recipients(host, &eligible_members(host, &current), &text, None) {
            if !named.contains(&agent) {
                named.push(agent);
            }
        }
        let task = new_task(host, &channel_id, &id, &text, named.first().map(String::as_str));
        let others: Vec<Value> = named.iter().skip(1).map(|agent| new_task(host, &channel_id, &id, &text, Some(agent))).collect();
        let author = json!({ "kind": "member", "id": actor["id"], "name": actor["name"] });
        let mut sent = message(host, &channel_id, task["id"].as_str(), author, &text, Some(id.clone()), None);
        if let Some(attached) = &attached {
            sent["message"]["attachments"] = json!(attached.attachments);
        }
        if let Some(sender_task) = command["senderTaskId"].as_str().filter(|task| !task.is_empty()) {
            sent["senderTaskId"] = json!(sender_task);
        }
        let mut tasks = vec![task];
        tasks.extend(others);
        channels.update(&current, ChannelChange { messages: vec![sent], tasks, ..ChannelChange::default() }, Some(operation_id))
    }
    .await;
    settle_attachments(host, attached.as_ref(), outcome.is_ok()).await;
    let result = outcome?;
    publish(host, &channel_id)?;
    wake(host, Some(&channel_id))?;
    Ok(result)
}

/// `stop`, `resume`, `reassign` and `cancel`.
async fn task_command(host: &Arc<AgentHost>, channel: &Value, command: &Value, operation_id: &str) -> AgentResult<Value> {
    let channels = store(host);
    let channel_id = s(channel, "id").to_string();
    let kind = s(command, "type");
    let tasks = channels.tasks(&channel_id)?;
    let Some(selected) = tasks.iter().find(|task| task["id"] == command["taskId"]).cloned() else { return Err(AgentError::text("error.backend.channelTaskNotFound")) };
    if terminal(&selected) {
        return Err(AgentError::text("error.backend.channelTaskComplete"));
    }
    if kind == "cancel" {
        if !matches!(selected["state"].as_str(), Some("paused" | "failed")) {
            return Err(AgentError::text("error.backend.channelTaskNotStopped"));
        }
        let cancelled = descendants(&tasks, s(&selected, "rootTaskId"));
        let result = cancel_tasks(host, channel, &cancelled, operation_id, Vec::new()).await?;
        settle_unconfirmed_starts(host, &channel_id, &cancelled)?;
        return Ok(result);
    }
    if kind == "reassign" {
        let Some(recipient) = command["recipientAgentId"].as_str().filter(|recipient| !recipient.is_empty()) else { return Err(AgentError::text("error.backend.channelSelectAgent")) };
        require_member(host, channel, recipient)?;
    }
    let branch = descendants(&tasks, s(&selected, "id"));
    let affected: Vec<Value> = if kind == "reassign" {
        branch.into_iter().filter(|task| task["id"] == selected["id"] || matches!(task["state"].as_str(), Some("paused" | "failed"))).collect()
    } else {
        branch
    };
    let updated: Vec<Value> = affected
        .iter()
        .map(|task| with(task, |next| {
            next["state"] = json!(if kind == "stop" { "paused" } else { "queued" });
            next["error"] = if kind == "stop" { json!(crate::texts::text("error.backend.channelTaskStopped")) } else { Value::Null };
            next["revision"] = json!(revision(task) + 1);
            if kind != "stop" {
                next["assignmentCount"] = json!(0);
            }
            if kind == "reassign" && task["id"] == selected["id"] {
                next["ownerAgentId"] = command["recipientAgentId"].clone();
            }
        }))
        .collect();
    if kind != "stop" {
        for item in &updated {
            require_open_agent(channel, command, item)?;
        }
    }
    let result = channels.update(channel, ChannelChange { tasks: updated, ..ChannelChange::default() }, Some(operation_id))?;
    publish(host, &channel_id)?;
    interrupt_tasks(host, &channel_id, &affected, false).await?;
    if kind != "stop" {
        settle_unconfirmed_starts(host, &channel_id, &affected)?;
    }
    wake(host, Some(&channel_id))?;
    Ok(result)
}
