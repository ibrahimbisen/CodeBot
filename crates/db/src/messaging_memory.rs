//! The facts that agents keep for a connected chat workspace (`projection_messaging_memories`): the parts of
//! `MessagingMemoryStore` (`messaging-memory-store.ts` over the base `MemoryStore` of `memory-store.ts`) that the
//! `messaging_remember` and `messaging_forget_memory` tools and the prompt use: list, count, get, `saveFromTool` and delete. Writes go
//! through the event log (`CodeBotDb::dispatch`, aggregate `messaging-memory`) with the same command ids, events and
//! rows as TypeScript.

use crate::channel_memory::{MEMORY_GONE, MEMORY_TEXT_MAX, MEMORY_TEXT_REQUIRED, MEMORY_TEXT_TOO_LONG};
use crate::schema::{DbError, Result, iso_from_millis, now_iso, parse_iso_millis};
use crate::store::{CodeBotDb, DispatchOutcome, EventInput};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

/// `INPUT_LIMITS.messagingMemories`.
pub const MESSAGING_MEMORY_LIMIT: usize = 32;
const AGGREGATE: &str = "messaging-memory";
const COLUMNS: &str = "memory_id, text, origin, source_turn_id, created_at, updated_at";

/// English text of `error.messaging.memoryLimit`.
pub fn messaging_memory_limit_message(limit: usize) -> String {
    format!("A connected workspace can have up to {limit} memories. Delete one first.")
}

/// A `MemoryEntry` of a connection.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingMemory {
    pub id: String,
    pub text: String,
    pub origin: String,
    pub source_turn_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn memory_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessagingMemory> {
    let origin: String = row.get("origin")?;
    if origin != "automatic" && origin != "manual" {
        return Err(rusqlite::Error::InvalidParameterName("Invalid memory origin.".into()));
    }
    Ok(MessagingMemory {
        id: row.get("memory_id")?,
        text: row.get("text")?,
        origin,
        source_turn_id: row.get("source_turn_id")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

/// `validateMemoryText`.
fn validate_memory_text(value: &str) -> Result<String> {
    let text = value.trim_matches(crate::store::is_js_whitespace);
    if text.is_empty() {
        return Err(DbError::Message(MEMORY_TEXT_REQUIRED.into()));
    }
    if text.encode_utf16().count() > MEMORY_TEXT_MAX {
        return Err(DbError::Message(MEMORY_TEXT_TOO_LONG.into()));
    }
    Ok(text.to_string())
}

pub struct MessagingMemoryStore<'a> {
    db: &'a CodeBotDb,
}

impl<'a> MessagingMemoryStore<'a> {
    pub fn new(db: &'a CodeBotDb) -> Self {
        Self { db }
    }

    pub fn get(&self, connection_id: &str, memory_id: &str) -> Result<Option<MessagingMemory>> {
        Ok(self
            .db
            .connection()
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM projection_messaging_memories WHERE connection_id = ? AND memory_id = ?"
            ))?
            .query_row([connection_id, memory_id], memory_from_row)
            .optional()?)
    }

    pub fn list(&self, connection_id: &str) -> Result<Vec<MessagingMemory>> {
        let mut statement = self.db.connection().prepare_cached(&format!(
            "SELECT {COLUMNS} FROM projection_messaging_memories WHERE connection_id = ? ORDER BY updated_at DESC, memory_id"
        ))?;
        let memories = statement.query_map([connection_id], memory_from_row)?.collect::<rusqlite::Result<_>>()?;
        Ok(memories)
    }

    pub fn count(&self, connection_id: &str) -> Result<usize> {
        let count: i64 = self.db.connection().query_row(
            "SELECT COUNT(*) AS count FROM projection_messaging_memories WHERE connection_id = ?",
            [connection_id],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    fn find_by_normalized_text(&self, connection_id: &str, normalized: &str) -> Result<Option<MessagingMemory>> {
        Ok(self
            .db
            .connection()
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM projection_messaging_memories WHERE connection_id = ? AND normalized_text = ?"
            ))?
            .query_row([connection_id, normalized], memory_from_row)
            .optional()?)
    }

    /// `delete`: false when the memory is not there (nothing written).
    pub fn delete(&self, connection_id: &str, memory_id: &str) -> Result<bool> {
        if self.get(connection_id, memory_id)?.is_none() {
            return Ok(false);
        }
        let payload = serde_json::json!({ "connectionId": connection_id, "memoryId": memory_id }).to_string();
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
                    "DELETE FROM projection_messaging_memories WHERE connection_id = ? AND memory_id = ?",
                    [connection_id, memory_id],
                )?;
                Ok(true)
            },
        )?;
        Ok(true)
    }

    /// `saveFromTool(connectionId, { text, memoryId?, sourceTurnId, commandId })`: an automatic memory (the same text
    /// twice is one memory; a new one counts against the limit). The id of the saved memory. The same command id
    /// again answers with the memory it saved before.
    pub fn save_from_tool(
        &self,
        connection_id: &str,
        text: &str,
        memory_id: Option<&str>,
        source_turn_id: &str,
        command_id: &str,
    ) -> Result<String> {
        let text = validate_memory_text(text)?;
        let normalized = text.clone();
        if let Some(duplicate) = self.find_by_normalized_text(connection_id, &normalized)?
            && Some(duplicate.id.as_str()) != memory_id
        {
            if let Some(id) = memory_id {
                self.delete(connection_id, id)?;
            }
            return Ok(duplicate.id);
        }
        let previous = match memory_id {
            Some(id) => Some(self.get(connection_id, id)?.ok_or_else(|| DbError::Message(MEMORY_GONE.into()))?),
            None => None,
        };
        if previous.is_none() && self.count(connection_id)? >= MESSAGING_MEMORY_LIMIT {
            return Err(DbError::Message(messaging_memory_limit_message(MESSAGING_MEMORY_LIMIT)));
        }
        let now = now_iso();
        let updated_at = match &previous {
            Some(p) if now <= p.updated_at => {
                let parsed = parse_iso_millis(&p.updated_at).ok_or_else(|| DbError::Message("Invalid time value".into()))?;
                iso_from_millis(parsed + 1)
            }
            _ => now.clone(),
        };
        let memory = MessagingMemory {
            id: previous.as_ref().map_or_else(|| uuid::Uuid::new_v4().to_string(), |p| p.id.clone()),
            text,
            origin: "automatic".into(),
            source_turn_id: Some(source_turn_id.to_string()),
            created_at: previous.as_ref().map_or(now, |p| p.created_at.clone()),
            updated_at,
        };
        let event_type = format!("{AGGREGATE}.{}", if previous.is_some() { "updated" } else { "created" });
        let mut entry = serde_json::to_value(&memory).map_err(|e| DbError::Message(e.to_string()))?;
        entry["connectionId"] = serde_json::json!(connection_id);
        let payload = serde_json::json!({ "memory": entry }).to_string();
        let outcome = self.db.dispatch(
            command_id,
            &[EventInput {
                aggregate_type: AGGREGATE.into(),
                aggregate_id: memory.id.clone(),
                event_type,
                payload_json: payload,
                occurred_at: None,
            }],
            |db, sequences| {
                db.connection().execute(
                    "INSERT INTO projection_messaging_memories (
             memory_id, connection_id, text, normalized_text, origin, source_turn_id,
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
                        connection_id,
                        memory.text,
                        normalized,
                        memory.origin,
                        memory.source_turn_id,
                        memory.created_at,
                        memory.updated_at,
                        sequences.first().copied().unwrap_or(0),
                    ],
                )?;
                Ok(memory.clone())
            },
        )?;
        Ok(match outcome {
            DispatchOutcome::Done(saved) => saved.id,
            DispatchOutcome::Replayed(saved) => {
                saved.get("id").and_then(serde_json::Value::as_str).map_or(memory.id, str::to_string)
            }
        })
    }
}

/// `forgetEventsBefore` for the `messaging-memory` aggregate.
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
