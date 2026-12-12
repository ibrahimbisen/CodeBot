//! The channel memories (`projection_channel_memories`): port of the base `MemoryStore` of `memory-store.ts` on the
//! channel tables, as `ChannelMemoryStore` (`channel-memory-store.ts`) uses it: list, get, count, create and update by
//! hand, delete and clear. Writes go through the event log (`CodeBotDb::dispatch`, aggregate `channel-memory`) with
//! the same command ids, events and rows as TypeScript, so either side reads what the other wrote. Channel memories
//! have no site and no selections (those are agent memory features, `memory.rs`).

use crate::schema::{DbError, Result, iso_from_millis, now_iso, parse_iso_millis};
use crate::store::{CodeBotDb, DispatchOutcome, EventInput};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

/// `INPUT_LIMITS.channelMemories`.
pub const CHANNEL_MEMORY_LIMIT: usize = 32;
/// `INPUT_LIMITS.agentMemoryText` (channel memories share the text limit).
pub const MEMORY_TEXT_MAX: usize = 500;
const AGGREGATE: &str = "channel-memory";
const COLUMNS: &str = "memory_id, text, origin, source_turn_id, created_at, updated_at";

/// English text of `error.backend.memoryTextRequired`.
pub const MEMORY_TEXT_REQUIRED: &str = "Memory text is required.";
/// English text of `error.backend.memoryTextTooLong`.
pub const MEMORY_TEXT_TOO_LONG: &str = "Memory text is too long.";
/// English text of `error.backend.memoryGone`.
pub const MEMORY_GONE: &str = "This memory no longer exists.";

/// English text of `error.backend.channelMemoryLimit`.
pub fn channel_memory_limit_message(limit: usize) -> String {
    format!("A channel can have up to {limit} memories.")
}

/// A `ChannelMemory`: the memory entry, then `channelId` (the key order of `{ ...memory, channelId }`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelMemory {
    pub id: String,
    pub text: String,
    pub origin: String,
    pub source_turn_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub channel_id: String,
}

pub struct ChannelMemoryStore<'a> {
    db: &'a CodeBotDb,
}

struct SaveInput<'s> {
    memory_id: Option<&'s str>,
    text: &'s str,
    origin: &'s str,
    source_turn_id: Option<&'s str>,
    command_id: Option<&'s str>,
}

/// JS `String.prototype.trim` whitespace.
fn js_trim(text: &str) -> &str {
    text.trim_matches(crate::store::is_js_whitespace)
}

fn validate_memory_text(value: &str) -> Result<String> {
    let text = js_trim(value);
    if text.is_empty() {
        return Err(DbError::Message(MEMORY_TEXT_REQUIRED.into()));
    }
    if text.encode_utf16().count() > MEMORY_TEXT_MAX {
        return Err(DbError::Message(MEMORY_TEXT_TOO_LONG.into()));
    }
    Ok(text.to_string())
}

fn memory_from_row(row: &rusqlite::Row<'_>, channel_id: &str) -> rusqlite::Result<ChannelMemory> {
    let origin: String = row.get("origin")?;
    if origin != "automatic" && origin != "manual" {
        return Err(rusqlite::Error::InvalidParameterName("Invalid memory origin.".into()));
    }
    Ok(ChannelMemory {
        id: row.get("memory_id")?,
        text: row.get("text")?,
        origin,
        source_turn_id: row.get("source_turn_id")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        channel_id: channel_id.to_string(),
    })
}

impl<'a> ChannelMemoryStore<'a> {
    pub fn new(db: &'a CodeBotDb) -> Self {
        Self { db }
    }

    pub fn list(&self, channel_id: &str) -> Result<Vec<ChannelMemory>> {
        let mut statement = self.db.connection().prepare_cached(&format!(
            "SELECT {COLUMNS} FROM projection_channel_memories WHERE channel_id = ? ORDER BY updated_at DESC, memory_id"
        ))?;
        let rows = statement.query_map([channel_id], |row| memory_from_row(row, channel_id))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn get(&self, channel_id: &str, memory_id: &str) -> Result<Option<ChannelMemory>> {
        Ok(self
            .db
            .connection()
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM projection_channel_memories WHERE channel_id = ? AND memory_id = ?"
            ))?
            .query_row([channel_id, memory_id], |row| memory_from_row(row, channel_id))
            .optional()?)
    }

    pub fn count(&self, channel_id: &str) -> Result<usize> {
        let count: i64 = self.db.connection().query_row(
            "SELECT COUNT(*) AS count FROM projection_channel_memories WHERE channel_id = ?",
            [channel_id],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    fn find_by_normalized_text(&self, channel_id: &str, normalized: &str) -> Result<Option<ChannelMemory>> {
        Ok(self
            .db
            .connection()
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM projection_channel_memories WHERE channel_id = ? AND normalized_text = ?"
            ))?
            .query_row([channel_id, normalized], |row| memory_from_row(row, channel_id))
            .optional()?)
    }

    /// `createManual`.
    pub fn create_manual(&self, channel_id: &str, text: &str) -> Result<ChannelMemory> {
        self.save(channel_id, &SaveInput { memory_id: None, text, origin: "manual", source_turn_id: None, command_id: None })
    }

    /// `updateManual`.
    pub fn update_manual(&self, channel_id: &str, memory_id: &str, text: &str) -> Result<ChannelMemory> {
        self.save(channel_id, &SaveInput { memory_id: Some(memory_id), text, origin: "manual", source_turn_id: None, command_id: None })
    }

    /// `delete`: false when the memory is not there (nothing written).
    /// `saveFromTool(channelId, text, sourceTurnId, commandId)`: an automatic memory of a channel tool; the same
    /// command id saves once.
    pub fn save_from_tool(&self, channel_id: &str, text: &str, source_turn_id: &str, command_id: &str) -> Result<ChannelMemory> {
        self.save(
            channel_id,
            &SaveInput { memory_id: None, text, origin: "automatic", source_turn_id: Some(source_turn_id), command_id: Some(command_id) },
        )
    }

    pub fn delete(&self, channel_id: &str, memory_id: &str) -> Result<bool> {
        if self.get(channel_id, memory_id)?.is_none() {
            return Ok(false);
        }
        let payload = serde_json::json!({ "channelId": channel_id, "memoryId": memory_id }).to_string();
        self.db.dispatch(
            &format!("{AGGREGATE}:delete:{}", uuid::Uuid::new_v4()),
            &[EventInput {
                aggregate_type: AGGREGATE.into(),
                aggregate_id: memory_id.into(),
                event_type: format!("{AGGREGATE}.deleted"),
                payload_json: payload,
                occurred_at: None,
            }],
            |db, sequences| {
                forget_events_before(db, memory_id, sequences.first().copied().unwrap_or(0))?;
                db.connection().execute(
                    "DELETE FROM projection_channel_memories WHERE channel_id = ? AND memory_id = ?",
                    [channel_id, memory_id],
                )?;
                Ok(true)
            },
        )?;
        Ok(true)
    }

    /// `clear`: how many memories were removed.
    pub fn clear(&self, channel_id: &str) -> Result<usize> {
        let memories = self.list(channel_id)?;
        if memories.is_empty() {
            return Ok(0);
        }
        let events: Vec<EventInput> = memories
            .iter()
            .map(|memory| EventInput {
                aggregate_type: AGGREGATE.into(),
                aggregate_id: memory.id.clone(),
                event_type: format!("{AGGREGATE}.deleted"),
                payload_json: serde_json::json!({ "channelId": channel_id, "memoryId": memory.id }).to_string(),
                occurred_at: None,
            })
            .collect();
        let outcome = self.db.dispatch(&format!("{AGGREGATE}:clear:{}", uuid::Uuid::new_v4()), &events, |db, sequences| {
            for (index, memory) in memories.iter().enumerate() {
                forget_events_before(db, &memory.id, sequences.get(index).copied().unwrap_or(0))?;
            }
            db.connection().execute("DELETE FROM projection_channel_memories WHERE channel_id = ?", [channel_id])?;
            Ok(memories.len())
        })?;
        Ok(match outcome {
            DispatchOutcome::Done(count) => count,
            DispatchOutcome::Replayed(value) => value.as_u64().unwrap_or(0) as usize,
        })
    }

    /// The base `MemoryStore.save`: the same text twice is one memory; a new one counts against the limit.
    fn save(&self, channel_id: &str, input: &SaveInput<'_>) -> Result<ChannelMemory> {
        let text = validate_memory_text(input.text)?;
        let normalized = text.clone();
        if let Some(duplicate) = self.find_by_normalized_text(channel_id, &normalized)?
            && Some(duplicate.id.as_str()) != input.memory_id
        {
            if let Some(id) = input.memory_id {
                self.delete(channel_id, id)?;
            }
            return Ok(duplicate);
        }
        let previous = match input.memory_id {
            Some(id) => Some(self.get(channel_id, id)?.ok_or_else(|| DbError::Message(MEMORY_GONE.into()))?),
            None => None,
        };
        if previous.is_none() && self.count(channel_id)? >= CHANNEL_MEMORY_LIMIT {
            return Err(DbError::Message(channel_memory_limit_message(CHANNEL_MEMORY_LIMIT)));
        }
        let now = now_iso();
        let updated_at = match &previous {
            Some(p) if now <= p.updated_at => {
                let parsed = parse_iso_millis(&p.updated_at).ok_or_else(|| DbError::Message("Invalid time value".into()))?;
                iso_from_millis(parsed + 1)
            }
            _ => now.clone(),
        };
        let memory = ChannelMemory {
            id: previous.as_ref().map_or_else(|| uuid::Uuid::new_v4().to_string(), |p| p.id.clone()),
            text,
            origin: input.origin.to_string(),
            source_turn_id: input.source_turn_id.map(str::to_string),
            created_at: previous.as_ref().map_or(now, |p| p.created_at.clone()),
            updated_at,
            channel_id: channel_id.to_string(),
        };
        let event_type = format!("{AGGREGATE}.{}", if previous.is_some() { "updated" } else { "created" });
        let payload = format!(
            "{{\"memory\":{}}}",
            serde_json::to_string(&memory).map_err(|e| DbError::Message(e.to_string()))?
        );
        let command = input.command_id.map_or_else(|| format!("{AGGREGATE}:{event_type}:{}", uuid::Uuid::new_v4()), str::to_string);
        self.db.dispatch(
            &command,
            &[EventInput {
                aggregate_type: AGGREGATE.into(),
                aggregate_id: memory.id.clone(),
                event_type: event_type.clone(),
                payload_json: payload,
                occurred_at: None,
            }],
            |db, sequences| {
                db.connection().execute(
                    "INSERT INTO projection_channel_memories (
             memory_id, channel_id, text, normalized_text, origin, source_turn_id,
             created_at, updated_at, last_event_sequence
           ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
           ON CONFLICT(memory_id) DO UPDATE SET
             text = excluded.text,
             normalized_text = excluded.normalized_text,
             origin = excluded.origin,
             source_turn_id = excluded.source_turn_id,
             updated_at = excluded.updated_at,
             last_event_sequence = excluded.last_event_sequence",
                    params![
                        memory.id,
                        channel_id,
                        memory.text,
                        normalized,
                        memory.origin,
                        memory.source_turn_id,
                        memory.created_at,
                        memory.updated_at,
                        sequences.first().copied().unwrap_or(0),
                    ],
                )?;
                // The receipt keeps what the TS dispatch callback returns: the entry without `channelId`.
                let mut receipt = serde_json::to_value(&memory).map_err(|e| DbError::Message(e.to_string()))?;
                if let Some(entry) = receipt.as_object_mut() {
                    entry.shift_remove("channelId");
                }
                Ok(receipt)
            },
        )?;
        Ok(memory)
    }
}

/// `forgetEventsBefore` for the `channel-memory` aggregate.
fn forget_events_before(db: &CodeBotDb, memory_id: &str, deletion_sequence: i64) -> Result<()> {
    db.connection().execute(
        "DELETE FROM orchestration_command_receipts WHERE command_id IN (
       SELECT DISTINCT command_id
       FROM orchestration_events
       WHERE aggregate_type = ? AND aggregate_id = ? AND sequence < ?
     )",
        params![AGGREGATE, memory_id, deletion_sequence],
    )?;
    db.connection().execute(
        "DELETE FROM orchestration_events
     WHERE aggregate_type = ? AND aggregate_id = ? AND sequence < ?",
        params![AGGREGATE, memory_id, deletion_sequence],
    )?;
    Ok(())
}
