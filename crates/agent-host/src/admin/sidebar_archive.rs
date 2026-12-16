//! The archived agents and channels, per person (`codebot-sidebar-archive-v1.json`:
//! `{"version":1,"members":{...}}`): the owner (`owner`) and each team member archive for themselves, as they pin for
//! themselves. The desktop sidebar and the phone read the same list. A change names one agent or channel; it adds or
//! removes that id only, so two devices do not undo each other. No write when nothing changed.
use crate::error::{AgentError, AgentResult};
use crate::files;
use codebot_db::schema::now_iso;
use codebot_runtime::js_text::utf16_len;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The key of the owner of this computer.
pub const OWNER_KEY: &str = "owner";
pub const FILE_NAME: &str = "codebot-sidebar-archive-v1.json";
/// The most agents (and the most channels) that one person keeps archived.
pub const ARCHIVE_LIMIT: usize = 5000;
/// The most changes in one request.
pub const CHANGE_LIMIT: usize = 500;
const ID_LIMIT: usize = 128;

fn refused() -> AgentError {
    AgentError::invalid("Invalid sidebar archive request.")
}

fn is_id(value: &str) -> bool {
    !value.is_empty() && utf16_len(value) <= ID_LIMIT
}

/// One archive or unarchive of an agent or a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub channel: bool,
    pub id: String,
    pub archived: bool,
}

/// `{ changes: [{ kind: "agent" | "channel", id, archived }] }`, at most [`CHANGE_LIMIT`] changes.
pub fn parse_set_sidebar_archive_input(value: &Value) -> AgentResult<Vec<Change>> {
    let object = value.as_object().ok_or_else(refused)?;
    if object.keys().any(|key| key != "changes") {
        return Err(refused());
    }
    let changes = object.get("changes").and_then(Value::as_array).ok_or_else(refused)?;
    if changes.len() > CHANGE_LIMIT {
        return Err(refused());
    }
    changes
        .iter()
        .map(|change| {
            let change = change.as_object().filter(|change| change.len() == 3).ok_or_else(refused)?;
            let channel = match change.get("kind").and_then(Value::as_str) {
                Some("agent") => false,
                Some("channel") => true,
                _ => return Err(refused()),
            };
            let id = change.get("id").and_then(Value::as_str).filter(|id| is_id(id)).ok_or_else(refused)?;
            let archived = change.get("archived").and_then(Value::as_bool).ok_or_else(refused)?;
            Ok(Change { channel, id: id.to_string(), archived })
        })
        .collect()
}

fn is_ids(value: Option<&Value>) -> Option<BTreeSet<String>> {
    let list = value?.as_array()?;
    if list.len() > ARCHIVE_LIMIT {
        return None;
    }
    list.iter().map(|id| id.as_str().filter(|id| is_id(id)).map(str::to_string)).collect()
}

/// True when `value` is a snapshot `{ agents, channels, updatedAt }`.
pub fn is_snapshot(value: &Value) -> bool {
    value.as_object().is_some_and(|snapshot| {
        snapshot.len() == 3
            && is_ids(snapshot.get("agents")).is_some()
            && is_ids(snapshot.get("channels")).is_some()
            && match snapshot.get("updatedAt") {
                Some(Value::Null) => true,
                Some(Value::String(at)) => !at.is_empty() && utf16_len(at) <= 64,
                _ => false,
            }
    })
}

#[derive(Debug, Clone, PartialEq, Default)]
struct MemberArchive {
    agents: BTreeSet<String>,
    channels: BTreeSet<String>,
    updated_at: String,
}

fn decode_file(parsed: &Value) -> Option<Vec<(String, MemberArchive)>> {
    let file = parsed.as_object()?;
    if file.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let mut decoded = Vec::new();
    for (key, value) in file.get("members")?.as_object()? {
        let Some(member) = value.as_object() else { continue };
        let (Some(agents), Some(channels), Some(Value::String(updated_at))) =
            (is_ids(member.get("agents")), is_ids(member.get("channels")), member.get("updatedAt"))
        else {
            continue;
        };
        decoded.push((key.clone(), MemberArchive { agents, channels, updated_at: updated_at.clone() }));
    }
    Some(decoded)
}

/// The archived agents and channels of this computer's server.
pub struct SidebarArchiveStore {
    path: PathBuf,
    members: Vec<(String, MemberArchive)>,
}

impl SidebarArchiveStore {
    pub fn load(user_data: &Path) -> AgentResult<Self> {
        let path = user_data.join(FILE_NAME);
        let members = files::read_preference(&path, decode_file)?.unwrap_or_default();
        Ok(Self { path, members })
    }

    /// `{ agents, channels, updatedAt }` of one person (`updatedAt` is null before the first change).
    pub fn snapshot(&self, key: &str) -> Value {
        let member = self.members.iter().find(|(member, _)| member == key).map(|(_, archive)| archive);
        json!({
            "agents": member.map(|member| member.agents.iter().collect::<Vec<_>>()).unwrap_or_default(),
            "channels": member.map(|member| member.channels.iter().collect::<Vec<_>>()).unwrap_or_default(),
            "updatedAt": member.map(|member| member.updated_at.clone()),
        })
    }

    /// Applies the changes for one person: true when the lists changed.
    pub fn apply(&mut self, key: &str, changes: &[Change]) -> AgentResult<bool> {
        let before = self.members.iter().find(|(member, _)| member == key).map(|(_, archive)| archive.clone());
        let mut next = before.clone().unwrap_or_default();
        for change in changes {
            let list = if change.channel { &mut next.channels } else { &mut next.agents };
            if change.archived {
                list.insert(change.id.clone());
            } else {
                list.remove(&change.id);
            }
        }
        if next.agents.len() > ARCHIVE_LIMIT || next.channels.len() > ARCHIVE_LIMIT {
            return Err(refused());
        }
        let same = before.as_ref().is_some_and(|before| before.agents == next.agents && before.channels == next.channels);
        if same || (before.is_none() && next.agents.is_empty() && next.channels.is_empty()) {
            return Ok(false);
        }
        next.updated_at = now_iso();
        let mut members = self.members.clone();
        match members.iter_mut().find(|(member, _)| member == key) {
            Some(entry) => entry.1 = next,
            None => members.push((key.to_string(), next)),
        }
        let mut stored = Map::new();
        for (member, archive) in &members {
            stored.insert(
                member.clone(),
                json!({ "agents": archive.agents, "channels": archive.channels, "updatedAt": archive.updated_at }),
            );
        }
        files::write_json_atomically(&self.path, &json!({ "version": 1, "members": stored }), false).map_err(files::io_failure)?;
        self.members = members;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_person_keeps_own_archive() {
        let folder = tempfile::tempdir().unwrap();
        let mut store = SidebarArchiveStore::load(folder.path()).unwrap();
        assert_eq!(store.snapshot(OWNER_KEY), json!({ "agents": [], "channels": [], "updatedAt": null }));
        let add = parse_set_sidebar_archive_input(&json!({ "changes": [
            { "kind": "agent", "id": "a1", "archived": true },
            { "kind": "channel", "id": "c1", "archived": true },
        ] }))
        .unwrap();
        assert!(store.apply(OWNER_KEY, &add).unwrap());
        assert!(!store.apply(OWNER_KEY, &add).unwrap(), "no change");
        assert_eq!(store.snapshot("7")["agents"], json!([]));
        let again = SidebarArchiveStore::load(folder.path()).unwrap();
        assert_eq!(again.snapshot(OWNER_KEY)["agents"], json!(["a1"]));
        assert_eq!(again.snapshot(OWNER_KEY)["channels"], json!(["c1"]));
        let remove = parse_set_sidebar_archive_input(&json!({ "changes": [{ "kind": "agent", "id": "a1", "archived": false }] })).unwrap();
        let mut again = again;
        assert!(again.apply(OWNER_KEY, &remove).unwrap());
        assert_eq!(again.snapshot(OWNER_KEY)["agents"], json!([]));
        assert!(is_snapshot(&again.snapshot(OWNER_KEY)));
    }

    #[test]
    fn refuses_bad_requests() {
        assert!(parse_set_sidebar_archive_input(&json!({ "changes": [], "x": 1 })).is_err());
        assert!(parse_set_sidebar_archive_input(&json!({ "changes": [{ "kind": "team", "id": "a", "archived": true }] })).is_err());
        assert!(parse_set_sidebar_archive_input(&json!({ "changes": [{ "kind": "agent", "id": "", "archived": true }] })).is_err());
        assert!(parse_set_sidebar_archive_input(&json!({ "changes": [{ "kind": "agent", "id": "a" }] })).is_err());
        assert!(parse_set_sidebar_archive_input(&json!({ "changes": [{ "kind": "agent", "id": "a", "archived": true }] })).is_ok());
    }
}
