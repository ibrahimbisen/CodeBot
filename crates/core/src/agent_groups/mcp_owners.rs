//! Who added each MCP server of this computer: `McpServerOwnersStore` (src/main/mcp-server-owners-store.ts).
//!
//! The file is `<data>/codebot-mcp-server-owners-v1.json`: `{ version: 1, owners: { <mcpServerId>: <memberId> } }`,
//! written as `writePreferenceFile` writes it. A file that does not read gives no owners.
use crate::prefs::fail::Failure as FileFailure;
use crate::prefs::files::{self, Text};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

/// `MCP_SERVER_OWNERS_FILE`.
pub const MCP_SERVER_OWNERS_FILE: &str = "codebot-mcp-server-owners-v1.json";

/// `McpServerOwnersStore`.
#[derive(Debug)]
pub struct McpServerOwnersStore {
    path: PathBuf,
    owners: Mutex<Map<String, Value>>,
    unread: AtomicBool,
    writes: Mutex<()>,
}

fn decode(parsed: &Value) -> Option<Map<String, Value>> {
    if parsed.get("version") != Some(&json!(1)) {
        return None;
    }
    let owners = parsed.get("owners")?.as_object()?;
    owners.values().all(Value::is_string).then(|| owners.clone())
}

impl McpServerOwnersStore {
    /// The store of `<user_data>/codebot-mcp-server-owners-v1.json`, read now.
    pub fn new(user_data: &Path) -> Self {
        let path = user_data.join(MCP_SERVER_OWNERS_FILE);
        let read = match files::read_text(&path) {
            Text::Missing => Some(Map::new()),
            Text::Read(text) => files::parse_json(&text).as_ref().and_then(decode),
            Text::Failed(_) => None,
        };
        let unread = AtomicBool::new(read.is_none());
        Self { path, owners: Mutex::new(read.unwrap_or_default()), unread, writes: Mutex::new(()) }
    }

    /// `addedBy(mcpServerId, memberId)`.
    pub fn added_by(&self, mcp_server_id: &str, member_id: &str) -> bool {
        let owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        owners.get(mcp_server_id).and_then(Value::as_str) == Some(member_id)
    }

    pub fn owner(&self, mcp_server_id: &str) -> Option<String> {
        let owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        owners.get(mcp_server_id).and_then(Value::as_str).map(str::to_owned)
    }

    pub fn owned_by(&self, member_id: &str) -> Vec<String> {
        let owners = self.owners.lock().unwrap_or_else(PoisonError::into_inner);
        owners.iter().filter(|(_, owner)| owner.as_str() == Some(member_id)).map(|(id, _)| id.clone()).collect()
    }

    /// `add(mcpServerId, memberId)`.
    pub fn add(&self, mcp_server_id: &str, member_id: &str) -> Result<(), FileFailure> {
        self.change(|owners| {
            owners.insert(mcp_server_id.to_string(), Value::String(member_id.to_string()));
        })
    }

    /// `remove(mcpServerId)`.
    pub fn remove(&self, mcp_server_id: &str) -> Result<(), FileFailure> {
        self.change(|owners| {
            owners.remove(mcp_server_id);
        })
    }

    fn read_again_before_the_first_write(&self) -> Result<(), FileFailure> {
        if !self.unread.load(Ordering::SeqCst) {
            return Ok(());
        }
        match files::read_text(&self.path) {
            Text::Missing => {}
            Text::Failed(failure) => return Err(failure),
            Text::Read(text) => match files::parse_json(&text).as_ref().and_then(decode) {
                Some(owners) => *self.owners.lock().unwrap_or_else(PoisonError::into_inner) = owners,
                None => files::keep_damaged_file(&self.path)?,
            },
        }
        self.unread.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn change(&self, edit: impl FnOnce(&mut Map<String, Value>)) -> Result<(), FileFailure> {
        let _write = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        self.read_again_before_the_first_write()?;
        let mut next = self.owners.lock().unwrap_or_else(PoisonError::into_inner).clone();
        edit(&mut next);
        files::write_json_atomically(&self.path, &json!({ "version": 1, "owners": next.clone() }))?;
        *self.owners.lock().unwrap_or_else(PoisonError::into_inner) = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_that_did_not_read_at_the_start_are_not_lost_at_the_next_change() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(MCP_SERVER_OWNERS_FILE);
        std::fs::create_dir(&path).unwrap();
        let store = McpServerOwnersStore::new(folder.path());
        assert!(store.add("m2", "u2").is_err());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, r#"{"version":1,"owners":{"m1":"u1"}}"#).unwrap();
        store.add("m2", "u2").unwrap();
        let again = McpServerOwnersStore::new(folder.path());
        assert!(again.added_by("m1", "u1") && again.added_by("m2", "u2"));
    }

    #[test]
    fn a_damaged_list_of_owners_is_kept_beside_the_new_one() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(MCP_SERVER_OWNERS_FILE), "{half").unwrap();
        McpServerOwnersStore::new(folder.path()).add("m1", "u1").unwrap();
        let kept = std::fs::read_dir(folder.path()).unwrap().map(|entry| entry.unwrap().path());
        let kept: Vec<_> = kept.filter(|path| path.to_string_lossy().contains(".corrupt-")).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "{half");
        assert!(McpServerOwnersStore::new(folder.path()).added_by("m1", "u1"));
    }

    #[test]
    fn owners_are_saved_and_read_again() {
        let folder = tempfile::tempdir().unwrap();
        let store = McpServerOwnersStore::new(folder.path());
        assert!(!store.added_by("m1", "u1"));
        store.add("m1", "u1").unwrap();
        assert!(store.added_by("m1", "u1"));
        let again = McpServerOwnersStore::new(folder.path());
        assert!(again.added_by("m1", "u1"));
        again.remove("m1").unwrap();
        assert!(!McpServerOwnersStore::new(folder.path()).added_by("m1", "u1"));
    }
}
