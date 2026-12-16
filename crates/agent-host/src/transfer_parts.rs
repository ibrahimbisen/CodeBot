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

