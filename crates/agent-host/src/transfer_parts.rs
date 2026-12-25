//! The parts of the agent service that the transfer (export and import of a server), the agent import (OpenClaw,
//! Hermes, a CodeBot export) and the leftover usage jobs call through `AgentService`: agent and channel memories,
//! the routine flow links of an agent, channel pictures and the provider lists of the transfer settings
//! (`application-services.ts` `settings`).
//!
//! Each function runs on the agent thread (the caller in [`crate::service`] uses `on_agent_thread`).
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use codebot_runtime::memory::backend::{MemoryError, SelectionChange};
use serde_json::{Value, json};
use std::sync::Arc;

fn memory_error(error: MemoryError) -> AgentError {
    AgentError::new(error.message)
}

fn to_value(value: impl serde::Serialize) -> AgentResult<Value> {
    serde_json::to_value(value).map_err(|error| AgentError::new(error.to_string()))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

// ---------- agent memories (`AgentMemories`) ----------

/// `memoryLimit()`: the number of memories an agent may keep.
pub fn memory_limit(host: &Arc<AgentHost>) -> usize {
    host.memories().with(host, |memories| memories.limit())
}

/// `createMemory({ agentId, text })`: a memory that the person wrote.
pub fn create_memory(host: &Arc<AgentHost>, input: &Value) -> AgentResult<Value> {
    let (agent_id, memory) = (text(input, "agentId"), text(input, "text"));
    let made = host.memories().with(host, |memories| memories.create(agent_id, memory)).map_err(memory_error)?;
    to_value(made)
}

/// `initializeMemorySelection(agentId)`: the first selection of a new agent's memories.
pub fn initialize_memory_selection(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    host.memories().with(host, |memories| memories.initialize_selection(agent_id)).map_err(memory_error)
}

/// `getMemorySelection(agentId)`: `AgentMemorySelectionState`.
pub fn memory_selection(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Value> {
    let state = host.memories().with(host, |memories| memories.selection_state(agent_id)).map_err(memory_error)?;
    to_value(state)
}

/// `setMemoryInclusion({ agentId, changes })`: the person's choice for each memory.
pub fn set_memory_inclusion(host: &Arc<AgentHost>, input: &Value) -> AgentResult<Value> {
    let agent_id = text(input, "agentId");
    let changes: Vec<SelectionChange> = serde_json::from_value(input.get("changes").cloned().unwrap_or(json!([])))
        .map_err(|_| AgentError::invalid("Invalid memory selection request."))?;
    let state =
        host.memories().with(host, |memories| memories.set_inclusions(agent_id, &changes)).map_err(memory_error)?;
    to_value(state)
}

// ---------- channel memories (`ChannelMemories`) ----------

/// The channel exists (`projection_channels`), else `error.backend.channelNotFound`.
fn require_channel(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<()> {
    crate::channels::store::store(host).channel(channel_id).map(drop)
}

/// `listChannelMemories(channelId)`.
pub fn list_channel_memories(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<Vec<Value>> {
    require_channel(host, channel_id)?;
    let memories = host
        .with_db(|db| codebot_db::channel_memory::ChannelMemoryStore::new(db).list(channel_id))?
        .map_err(|error| AgentError::new(error.to_string()))?;
    memories.iter().map(to_value).collect()
}

/// `createChannelMemory({ channelId, text })`, then `{ type: "channel-memories-changed", channelId }`.
pub fn create_channel_memory(host: &Arc<AgentHost>, input: &Value) -> AgentResult<Value> {
    let (channel_id, memory) = (text(input, "channelId"), text(input, "text"));
    require_channel(host, channel_id)?;
    let made = host
        .with_db(|db| codebot_db::channel_memory::ChannelMemoryStore::new(db).create_manual(channel_id, memory))?
        .map_err(|error| AgentError::new(error.to_string()))?;
    host.emit(json!({ "type": "channel-memories-changed", "channelId": channel_id }));
    to_value(made)
}

pub fn channel_messages(host: &Arc<AgentHost>, channel_id: &str, limit: Option<u64>) -> AgentResult<Vec<Value>> {
    let limit = limit.map(|limit| i64::try_from(limit).unwrap_or(i64::MAX));
    crate::channels::store::store(host).messages(channel_id, None, limit)
}

pub fn channel_context_thread(host: &Arc<AgentHost>, channel_id: &str, agent_id: &str) -> AgentResult<String> {
    Ok(crate::channels::store::store(host).context(channel_id, agent_id)?.thread_id)
}

pub fn import_channel_messages(host: &Arc<AgentHost>, channel_id: &str, staged: &[String], messages: Vec<Value>) -> AgentResult<()> {
    crate::channels::store::store(host).import_messages(host, channel_id, messages, staged)
}

// ---------- channel pictures ----------

/// `resolveChannelImage(channelId)`: `{ path, mimeType, version }` of the channel's picture file, `None` without one.
pub fn resolve_channel_image(host: &Arc<AgentHost>, channel_id: &str) -> Option<Value> {
    let root = host.store().ok()?.channel_images_root().to_path_buf();
    let channel = crate::channels::store::store(host).channel(channel_id).ok()?;
    let file = crate::channels::images::resolve(&root, &channel)?;
    file.path.is_file().then(|| {
        json!({ "path": file.path.display().to_string(), "mimeType": file.mime_type, "version": file.version })
    })
}

// ---------- routine flows (`routineFlowRuntime.canvas(agentId).links`) ----------

/// The links of the routines on the agent's canvas: its own routines and the routines of other agents whose links
/// touch it (`RoutineFlows.canvas`), in the order of `linksForRoutines`.
pub fn routine_flow_links(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<Value>> {
    const SQL: &str = "SELECT link_id, routine_id, from_agent_id, to_agent_id, instruction, created_at
        FROM routine_flow_links
        WHERE routine_id IN (
            SELECT routine_id FROM projection_agent_routines WHERE agent_id = ?1
            UNION
            SELECT link.routine_id FROM routine_flow_links AS link
              JOIN projection_agent_routines AS routine ON routine.routine_id = link.routine_id
              WHERE link.from_agent_id = ?1 OR link.to_agent_id = ?1)
        ORDER BY created_at, link_id";
    let rows = host.with_db(|db| -> rusqlite::Result<Vec<Value>> {
        let mut statement = db.connection().prepare_cached(SQL)?;
        let rows = statement.query_map([agent_id], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "routineId": row.get::<_, String>(1)?,
                "fromAgentId": row.get::<_, String>(2)?,
                "toAgentId": row.get::<_, String>(3)?,
                "instruction": row.get::<_, String>(4)?,
                "createdAt": row.get::<_, String>(5)?,
            }))
        })?;
        rows.collect()
    })?;
    rows.map_err(|error| AgentError::new(error.to_string()))
}

// ---------- the transfer settings (`settings` of `InstanceTransferService`) ----------

/// `signedInProviders()`: the providers of the status that are available and not off.
pub fn signed_in_providers(status: &Value) -> Vec<String> {
    status
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|provider| provider["state"] == "available" && provider["off"] != true)
        .filter_map(|provider| provider.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect()
}


const HISTORY_IMPORTED_EVENT: &str = "thread.history-imported";
const HISTORY_IMPORT_BATCH: usize = 200;
const ROUTINE_RUN_EVENT_PREFIX: &str = "routine-run-event:";

fn db<T>(host: &AgentHost, work: impl FnOnce(&codebot_db::store::CodeBotDb) -> codebot_db::schema::Result<T>) -> AgentResult<T> {
    host.with_db(work)?.map_err(crate::store::db_failure)
}

fn thread_messages(host: &AgentHost, thread_id: &str) -> AgentResult<Vec<Value>> {
    let rows = db(host, |db| {
        codebot_db::mailbox::call(db, "q", &json!({ "op": "threadMessages", "args": [thread_id] }))
    })?;
    Ok(rows
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("message_json").and_then(Value::as_str))
        .filter_map(|text| crate::files::js_json_parse(text).ok())
        .collect())
}

pub fn read_transfer_history(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<Value>> {
    let Some(agent) = host.store()?.get(agent_id) else { return Ok(Vec::new()) };
    let mut threads = Vec::new();
    if let Some(main) = agent.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty()) {
        let messages = thread_messages(host, main)?;
        if !messages.is_empty() {
            let mut thread = json!({
                "main": true, "title": "", "titleSource": "auto", "origin": "user", "archived": false,
                "routineId": null, "messages": messages,
            });
            if let Some(preview) = agent.get("preview").and_then(Value::as_str).filter(|preview| !preview.is_empty()) {
                thread["preview"] = json!(preview);
            }
            threads.push(thread);
        }
    }
    for record in crate::threads::tasks::store(host).list(agent_id)? {
        let messages = thread_messages(host, &record.thread_id)?;
        if messages.is_empty() {
            continue;
        }
        threads.push(json!({
            "main": false, "title": record.title, "titleSource": record.title_source, "origin": record.origin,
            "archived": record.closed_at.is_some(), "routineId": record.routine_id, "messages": messages,
        }));
    }
    Ok(threads)
}

pub async fn resolve_transfer_file(host: &Arc<AgentHost>, attachment_id: &str) -> AgentResult<Option<Value>> {
    crate::threads::deps::resolve_attachment(host, attachment_id).await
}

fn mapped<'a>(map: &'a Value, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

fn with_routine_copies(mut message: Value, routine_ids: &Value, run_ids: &Value) -> Value {
    let Some(object) = message.as_object_mut() else { return message };
    if let Some(mut routine) = object.shift_remove("routine").filter(|routine| !routine.is_null())
        && let Some(copy) = routine["routineId"].as_str().and_then(|id| mapped(routine_ids, id)).map(str::to_owned)
    {
        if let Some(run) = routine["runId"].as_str().and_then(|id| mapped(run_ids, id)).map(str::to_owned) {
            routine["runId"] = json!(run);
        }
        routine["routineId"] = json!(copy);
        object.insert("routine".into(), routine);
    }
    let event = object
        .get("itemType")
        .and_then(Value::as_str)
        .and_then(|item| item.strip_prefix(ROUTINE_RUN_EVENT_PREFIX))
        .map(|rest| rest.split(':').map(str::to_owned).collect::<Vec<_>>());
    if let Some([status, routine, run]) = event.as_deref()
        && let Some(copy) = mapped(routine_ids, routine)
    {
        let run = mapped(run_ids, run).unwrap_or(run);
        object.insert("itemType".into(), json!(format!("{ROUTINE_RUN_EVENT_PREFIX}{status}:{copy}:{run}")));
    }
    message
}

fn imported_messages(host: &AgentHost, input: &Value) -> Vec<Value> {
    let messages: Vec<Value> = input["thread"]["messages"].as_array().cloned().unwrap_or_default();
    crate::threads::tasks::copy_branch_messages(&host.threads().clock, &messages, &[])
        .into_iter()
        .map(|message| {
            let mut copy = with_routine_copies(message, &input["routineIds"], &input["runIds"]);
            let Some(object) = copy.as_object_mut() else { return copy };
            object.shift_remove("exchange");
            let sender = object.shift_remove("senderAgentId");
            if object.get("status").and_then(Value::as_str) == Some("streaming") {
                object.insert("status".into(), json!("interrupted"));
            }
            if let Some(sender) = sender.as_ref().and_then(Value::as_str).and_then(|id| mapped(&input["agentIds"], id)) {
                object.insert("senderAgentId".into(), json!(sender));
            }
            copy
        })
        .collect()
}

fn message_files(message: &Value) -> Vec<&Value> {
    let mut files: Vec<&Value> = message["attachments"].as_array().map(|list| list.iter().collect()).unwrap_or_default();
    if let Some(voice) = message.get("voiceRecording").filter(|voice| voice.is_object()) {
        files.push(voice);
    }
    files
}

fn with_files(message: &Value, copies: &[(String, Value)]) -> Value {
    if copies.is_empty() {
        return message.clone();
    }
    let swap = |file: &Value| {
        let id = file["id"].as_str().unwrap_or_default();
        copies.iter().find(|(known, _)| known == id).map_or_else(|| file.clone(), |(_, copy)| copy.clone())
    };
    let mut copy = message.clone();
    if let Some(list) = copy.get_mut("attachments").and_then(Value::as_array_mut) {
        *list = list.iter().map(swap).collect();
    }
    if let Some(voice) = message.get("voiceRecording").filter(|voice| voice.is_object()) {
        copy["voiceRecording"] = swap(voice);
    }
    copy
}

fn import_thread_record(host: &Arc<AgentHost>, agent_id: &str, input: &Value) -> AgentResult<String> {
    let thread = &input["thread"];
    if thread["main"] == Value::Bool(true) {
        return host.store()?.ensure_thread_id(agent_id);
    }
    let routine_id = thread["routineId"].as_str().and_then(|id| mapped(&input["routineIds"], id));
    let title_source = text(thread, "titleSource");
    let title = text(thread, "title");
    let store = crate::threads::tasks::store(host);
    let record = store.create(&crate::threads::store::NewThread {
        agent_id,
        origin: text(thread, "origin"),
        title,
        title_source: if title_source == "user" { "agent" } else { title_source },
        routine_id,
    })?;
    if title_source == "user" {
        store.rename(&record.thread_id, title)?;
    }
    if thread["archived"] == Value::Bool(true) {
        store.close(&record.task_id)?;
    }
    crate::threads::tasks::register_task_thread(host, agent_id, &record.thread_id)?;
    Ok(record.thread_id)
}

async fn import_history_batch(
    host: &Arc<AgentHost>,
    agent_id: &str,
    thread_id: &str,
    batch: &[Value],
    files: &Value,
    staged: &mut Vec<String>,
) -> AgentResult<()> {
    let mut copies: Vec<(String, Value)> = Vec::new();
    for attachment in batch.iter().flat_map(message_files) {
        let id = attachment["id"].as_str().unwrap_or_default();
        let Some(file) = files.get(id).filter(|file| file.is_object()) else { continue };
        if copies.iter().any(|(known, _)| known == id) {
            continue;
        }
        let copy = crate::threads::deps::stage_generated_copy(
            host,
            json!({
                "sourcePath": file["path"], "name": file["name"], "mimeType": file["mimeType"],
                "ownerAgentId": agent_id, "ownerThreadId": thread_id,
            }),
        )
        .await?;
        if let Some(copy_id) = copy["id"].as_str() {
            staged.push(copy_id.to_owned());
        }
        copies.push((id.to_owned(), copy));
    }
    let changed: Vec<Value> = batch.iter().map(|message| with_files(message, &copies)).collect();
    let mut change = serde_json::Map::new();
    change.insert("agentId".into(), json!(agent_id));
    change.insert("threadId".into(), json!(thread_id));
    change.insert("activeTurnId".into(), Value::Null);
    change.insert("changedMessages".into(), Value::Array(changed));
    change.insert("eventType".into(), json!(HISTORY_IMPORTED_EVENT));
    crate::threads::deps::persist_generated_attachments_with(host, staged, "attachment.history-imported", |db| {
        crate::ports::database::persist_conversation_changes(db, &change)
    })?;
    Ok(())
}

pub async fn import_transfer_history(host: &Arc<AgentHost>, input: &Value, reader_id: &str) -> AgentResult<()> {
    let agent_id = text(input, "agentId").to_owned();
    let thread_id = import_thread_record(host, &agent_id, input)?;
    let messages = imported_messages(host, input);
    for batch in messages.chunks(HISTORY_IMPORT_BATCH) {
        let mut staged: Vec<String> = Vec::new();
        if let Err(error) = import_history_batch(host, &agent_id, &thread_id, batch, &input["files"], &mut staged).await {
            let _ = crate::threads::deps::discard_staged_generated_attachments(host, &staged).await;
            return Err(error);
        }
    }
    if let Some(last) = messages.last().and_then(|message| message["id"].as_str()) {
        crate::reads::mark_thread_read(host, reader_id, &thread_id, last, &Value::Null)?;
    }
    let thread = &input["thread"];
    if thread["main"] == Value::Bool(true) {
        read_open_chat_again(host, &agent_id, &thread_id)?;
        if let Some(preview) = thread["preview"].as_str().filter(|preview| !preview.is_empty()) {
            host.store()?.update_preview(&agent_id, preview)?;
            crate::lifecycle::emit_agents_changed(host)?;
        }
    } else {
        crate::threads::tasks::changed(host, &agent_id)?;
    }
    let revision = db(host, |db| {
        codebot_db::conversation_queries::read_conversation_revision(db.connection(), &agent_id, Some(&thread_id))
    })?;
    host.emit(json!({ "type": "conversation-invalidated", "agentId": agent_id, "revision": revision }));
    Ok(())
}

/// The imported messages are only in the database: a chat that is open already must learn of them.
fn read_open_chat_again(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<()> {
    host.deltas().save_agent(host, agent_id);
    host.conversation()
        .with(host, |runtime| match runtime.loaded_snapshot(agent_id) {
            Some(_) => runtime.reload_main_chat(agent_id, thread_id),
            None => Ok(()),
        })
        .and_then(|done| done)
        .map_err(AgentError::new)
}

pub fn import_routine_runs(host: &Arc<AgentHost>, kind: &str, owner_id: &str, routine_id: &str, runs: Vec<Value>) -> AgentResult<Vec<String>> {
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let run_ids: Vec<String> = runs.iter().map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let input = json!({
        "kind": kind, "ownerId": owner_id, "routineId": routine_id, "runs": runs, "runIds": run_ids,
        "commandSuffix": uuid::Uuid::new_v4().to_string(), "now": host.threads().clock.now_iso(),
    });
    let ids = db(host, |db| codebot_db::routines::call(db, "importRuns", &input))?;
    Ok(ids.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect())
}
