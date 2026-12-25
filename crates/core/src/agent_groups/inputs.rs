//! The payload checks of the Electron handlers (`src/main/ipc/agent-inputs.ts`, `validation.ts`,
//! `@codebot/contracts` guards), with the same error texts. Lengths are JavaScript lengths (UTF-16 code units) and
//! "blank" is JavaScript `trim` whitespace, so the same payload passes or fails on both sides.
use codebot_runtime::js_text::{js_trim, utf16_len};
use serde_json::{Map, Value};

/// `INPUT_LIMITS.identifier`.
pub const IDENTIFIER: usize = 128;
/// `INPUT_LIMITS.agentMemoryText`.
pub const MEMORY_TEXT: usize = 500;
/// `INPUT_LIMITS.sharedTableName`.
pub const SHARED_TABLE_NAME: usize = 256;
/// `LOCAL_SERVER_ID`.
pub const LOCAL_SERVER_ID: &str = "local";

pub type Checked<T> = Result<T, String>;

/// `isObject` / `isDynamicRecord`: a plain object (not null, not an array).
pub fn object(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// `requireString(value, field, maxLength)`.
pub fn require_string(value: Option<&Value>, field: &str, max: usize) -> Checked<String> {
    let text = match value {
        Some(Value::String(text)) if !js_trim(text).is_empty() => text,
        _ => return Err(format!("{field} is required.")),
    };
    if utf16_len(text) > max {
        return Err(format!("{field} is too long."));
    }
    Ok(text.clone())
}

/// `parseAgentRequest` + `agentRequest(decode)`: the server, then the decoded payload.
pub fn agent_request<T>(value: &Value, decode: impl FnOnce(&Value) -> Checked<T>) -> Checked<(String, T)> {
    let record = object(value).ok_or_else(|| "Invalid agent request.".to_owned())?;
    let server = require_string(record.get("serverId"), "serverId", IDENTIFIER)?;
    let payload = record.get("payload").unwrap_or(&Value::Null);
    Ok((server, decode(payload)?))
}

/// `agentScope`: only the server.
pub fn agent_scope(value: &Value) -> Checked<String> {
    agent_request(value, |_| Ok(()))
        .map(|(server, ())| server)
}

/// `parseAgentId`.
pub fn agent_id(value: &Value) -> Checked<String> {
    require_string(Some(value), "agentId", IDENTIFIER)
}

/// `parseChannelId`.
pub fn channel_id(value: &Value) -> Checked<String> {
    require_string(Some(value), "channelId", IDENTIFIER)
}

pub struct MemoryText {
    pub owner: String,
    pub memory_id: Option<String>,
    pub text: String,
}

pub struct MemoryRef {
    pub owner: String,
    pub memory_id: String,
}

/// `parseCreateAgentMemory` / `parseCreateChannelMemory` (`owner` is `agentId` or `channelId`).
pub fn create_memory(value: &Value, owner: &str) -> Checked<MemoryText> {
    let record = object(value).ok_or_else(|| "Invalid memory creation request.".to_owned())?;
    Ok(MemoryText {
        owner: require_string(record.get(owner), owner, IDENTIFIER)?,
        memory_id: None,
        text: require_string(record.get("text"), "text", MEMORY_TEXT)?,
    })
}

/// `parseUpdateAgentMemory` / `parseUpdateChannelMemory`.
pub fn update_memory(value: &Value, owner: &str) -> Checked<MemoryText> {
    let record = object(value).ok_or_else(|| "Invalid memory update request.".to_owned())?;
    Ok(MemoryText {
        owner: require_string(record.get(owner), owner, IDENTIFIER)?,
        memory_id: Some(require_string(record.get("memoryId"), "memoryId", IDENTIFIER)?),
        text: require_string(record.get("text"), "text", MEMORY_TEXT)?,
    })
}

/// `parseDeleteAgentMemory` / `parseDeleteChannelMemory`.
pub fn delete_memory(value: &Value, owner: &str) -> Checked<MemoryRef> {
    let record = object(value).ok_or_else(|| "Invalid memory deletion request.".to_owned())?;
    Ok(MemoryRef {
        owner: require_string(record.get(owner), owner, IDENTIFIER)?,
        memory_id: require_string(record.get("memoryId"), "memoryId", IDENTIFIER)?,
    })
}

pub struct InclusionChange {
    pub memory_id: String,
    pub inclusion: String,
    pub expected_revision: i64,
}

/// `Number.isSafeInteger`.
fn safe_integer(value: &Value) -> Option<i64> {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE).then_some(number as i64)
}

/// `parseSetAgentMemoryInclusion`: 1 to 25 changes, each memory once.
pub fn set_memory_inclusion(value: &Value) -> Checked<(String, Vec<InclusionChange>)> {
    let invalid = || "Invalid memory inclusion request.".to_owned();
    let record = object(value).ok_or_else(invalid)?;
    let changes = record.get("changes").and_then(Value::as_array).ok_or_else(invalid)?;
    if changes.is_empty() || changes.len() > 25 {
        return Err(invalid());
    }
    let mut parsed = Vec::with_capacity(changes.len());
    for change in changes {
        let bad = || "Invalid memory inclusion change.".to_owned();
        let entry = object(change).ok_or_else(bad)?;
        let inclusion = match entry.get("inclusion").and_then(Value::as_str) {
            Some(kind @ ("essential" | "searchable" | "automatic")) => kind.to_owned(),
            _ => return Err(bad()),
        };
        let revision = entry.get("expectedRevision").filter(|v| v.is_number()).and_then(safe_integer).ok_or_else(bad)?;
        if revision < 0 {
            return Err(bad());
        }
        parsed.push(InclusionChange {
            memory_id: require_string(entry.get("memoryId"), "memoryId", IDENTIFIER)?,
            inclusion,
            expected_revision: revision,
        });
    }
    let mut seen = std::collections::HashSet::new();
    if !parsed.iter().all(|change| seen.insert(change.memory_id.clone())) {
        return Err("Duplicate memory inclusion change.".into());
    }
    let agent = require_string(record.get("agentId"), "agentId", IDENTIFIER)?;
    Ok((agent, parsed))
}

/// `guardedDecoder(isDeleteSharedTableInput, "table deletion request")`: the table name.
pub fn delete_shared_table(value: &Value) -> Checked<String> {
    let invalid = || "Invalid table deletion request.".to_owned();
    let name = object(value).and_then(|record| record.get("name")).and_then(Value::as_str).ok_or_else(invalid)?;
    if name.is_empty() || utf16_len(name) > SHARED_TABLE_NAME {
        return Err(invalid());
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strings_follow_the_javascript_rules() {
        assert_eq!(require_string(None, "agentId", 4), Err("agentId is required.".into()));
        assert_eq!(require_string(Some(&json!(" \u{feff} ")), "agentId", 4), Err("agentId is required.".into()));
        assert_eq!(require_string(Some(&json!(5)), "agentId", 4), Err("agentId is required.".into()));
        // Two UTF-16 units per emoji: 3 emoji are 6 units.
        assert_eq!(require_string(Some(&json!("😀😀😀")), "agentId", 5), Err("agentId is too long.".into()));
        assert_eq!(require_string(Some(&json!(" a ")), "agentId", 5), Ok(" a ".into()));
    }

    #[test]
    fn the_scoped_request_is_checked_first() {
        assert_eq!(agent_request(&json!([]), agent_id).err(), Some("Invalid agent request.".into()));
        assert_eq!(agent_request(&json!({}), agent_id).err(), Some("serverId is required.".into()));
        assert_eq!(agent_request(&json!({"serverId": "local"}), agent_id).err(), Some("agentId is required.".into()));
        assert_eq!(agent_request(&json!({"serverId": "local", "payload": "a1"}), agent_id).ok(), Some(("local".into(), "a1".into())));
        assert_eq!(agent_scope(&json!({"serverId": "s"})).ok(), Some("s".into()));
    }

    #[test]
    fn inclusion_changes_are_checked_like_typescript() {
        let ok = json!({"agentId": "a", "changes": [{"memoryId": "m", "inclusion": "essential", "expectedRevision": 0}]});
        assert!(set_memory_inclusion(&ok).is_ok());
        for (payload, message) in [
            (json!({"agentId": "a", "changes": []}), "Invalid memory inclusion request."),
            (json!({"agentId": "a"}), "Invalid memory inclusion request."),
            (json!({"agentId": "a", "changes": [{"memoryId": "m", "inclusion": "x", "expectedRevision": 0}]}), "Invalid memory inclusion change."),
            (json!({"agentId": "a", "changes": [{"memoryId": "m", "inclusion": "essential", "expectedRevision": 1.5}]}), "Invalid memory inclusion change."),
            (json!({"agentId": "a", "changes": [{"memoryId": "m", "inclusion": "essential", "expectedRevision": -1}]}), "Invalid memory inclusion change."),
            (json!({"agentId": "a", "changes": [{"memoryId": "m", "inclusion": "essential", "expectedRevision": "1"}]}), "Invalid memory inclusion change."),
            (json!({"agentId": "a", "changes": [{"inclusion": "essential", "expectedRevision": 1}]}), "memoryId is required."),
            (
                json!({"agentId": "a", "changes": [{"memoryId": "m", "inclusion": "essential", "expectedRevision": 1}, {"memoryId": "m", "inclusion": "searchable", "expectedRevision": 1}]}),
                "Duplicate memory inclusion change.",
            ),
            (json!({"changes": [{"memoryId": "m", "inclusion": "essential", "expectedRevision": 1}]}), "agentId is required."),
        ] {
            assert_eq!(set_memory_inclusion(&payload).err().as_deref(), Some(message), "{payload}");
        }
        let many: Vec<Value> = (0..26).map(|i| json!({"memoryId": format!("m{i}"), "inclusion": "essential", "expectedRevision": 0})).collect();
        assert_eq!(set_memory_inclusion(&json!({"agentId": "a", "changes": many})).err().as_deref(), Some("Invalid memory inclusion request."));
    }

    #[test]
    fn table_names_are_bounded() {
        assert_eq!(delete_shared_table(&json!({"name": "t"})), Ok("t".into()));
        assert!(delete_shared_table(&json!({"name": ""})).is_err());
        assert!(delete_shared_table(&json!({"name": "x".repeat(257)})).is_err());
        assert_eq!(delete_shared_table(&json!("t")), Err("Invalid table deletion request.".into()));
    }
}
