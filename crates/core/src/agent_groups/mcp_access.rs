//! Who may use the MCP servers of this computer: `McpAccessStore` (src/main/mcp-access-store.ts), the access checks of
//! `@codebot/contracts` (`ipc-mcp-access.ts`) and the local snapshot of `mcpAccessSnapshot`.
//!
//! The file is `<data>/codebot-mcp-access-v1.json`: `{ version: 1, revision, servers: { <mcpServerId>: access } }`,
//! written as `writePreferenceFile` writes it (`JSON.stringify` and a line end, atomically, mode 0600). A file that is
//! there but does not read (unreadable, not JSON, a wrong shape) closes the store, as in Electron: no agent and no
//! member gets an MCP server until an admin saves an access, which writes a new file.
use crate::prefs::fail::Failure as FileFailure;
use crate::prefs::files::{self, Text};
use codebot_runtime::js_text::utf16_len;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// `MCP_ACCESS_FILE`.
pub const MCP_ACCESS_FILE: &str = "codebot-mcp-access-v1.json";
/// The text of a refused change (`parseSetMcpAccessInput`, and the handler's check of the server).
pub const INVALID_CHANGE: &str = "Invalid MCP access change.";

/// `MCP_ACCESS_LEVELS`, in rank order (`mcpAccessRank`).
const LEVELS: [&str; 3] = ["none", "use", "manage"];
const SERVER_LIMIT: usize = 1000;
const AGENT_LIMIT: usize = 1000;
const ROLE_LIMIT: usize = 100;
/// `INPUT_LIMITS.identifier`.
const IDENTIFIER: usize = super::inputs::IDENTIFIER;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `McpServerAccess`: `agents` is `None` for every agent; `roles` keeps the order of the JavaScript object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub agents: Option<Vec<String>>,
    pub everyone: String,
    pub roles: Vec<(String, String)>,
}

impl Access {
    /// `DEFAULT_MCP_SERVER_ACCESS`.
    pub fn default_access() -> Self {
        Self { agents: None, everyone: "use".to_owned(), roles: Vec::new() }
    }

    /// `CLOSED`: what every server has while the file does not read.
    pub fn closed() -> Self {
        Self { agents: Some(Vec::new()), everyone: "none".to_owned(), roles: Vec::new() }
    }

    /// `copyMcpServerAccess`: the agents without repeats (first place kept).
    pub fn copied(&self) -> Self {
        let agents = self.agents.as_ref().map(|agents| {
            let mut unique: Vec<String> = Vec::with_capacity(agents.len());
            for agent in agents {
                if !unique.contains(agent) {
                    unique.push(agent.clone());
                }
            }
            unique
        });
        Self { agents, everyone: self.everyone.clone(), roles: self.roles.clone() }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "agents": self.agents,
            "everyone": self.everyone,
            "roles": js_object(self.roles.iter().map(|(id, level)| (id.clone(), json!(level)))),
        })
    }
}

/// `SetMcpAccessInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetAccess {
    pub revision: f64,
    pub mcp_server_id: String,
    pub access: Access,
}

/// Why `set` did not save.
#[derive(Debug, Clone, PartialEq)]
pub enum SetFailure {
    /// `McpAccessStale`: the revision is not the store's.
    Stale,
    /// The file write failed (`PreferenceFileFailure`, its cause).
    File(FileFailure),
}

/// A JavaScript object built from entries (`Object.fromEntries`, or assignments): the keys that are array indexes come
/// first, in ascending order, then the others in the order they came; a repeated key keeps its first place.
pub fn js_object(entries: impl IntoIterator<Item = (String, Value)>) -> Map<String, Value> {
    let mut indexes: Vec<(u32, String, Value)> = Vec::new();
    let mut names: Vec<(String, Value)> = Vec::new();
    for (key, value) in entries {
        if let Some(index) = array_index(&key) {
            match indexes.iter_mut().find(|(_, existing, _)| *existing == key) {
                Some(slot) => slot.2 = value,
                None => indexes.push((index, key, value)),
            }
        } else {
            match names.iter_mut().find(|(existing, _)| *existing == key) {
                Some(slot) => slot.1 = value,
                None => names.push((key, value)),
            }
        }
    }
    indexes.sort_by_key(|(index, _, _)| *index);
    indexes.into_iter().map(|(_, key, value)| (key, value)).chain(names).collect()
}

/// The JavaScript property order of an object read from JSON (`Object.entries`).
fn js_entries(record: &Map<String, Value>) -> Vec<(String, Value)> {
    js_object(record.iter().map(|(key, value)| (key.clone(), value.clone()))).into_iter().collect()
}

/// A canonical array index: `0` to `2^32 - 2`, written without leading zeros.
fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    key.parse::<u64>().ok().filter(|index| *index < u64::from(u32::MAX)).map(|index| index as u32)
}

/// `isIdentifier`.
fn identifier(value: &str) -> bool {
    !value.is_empty() && utf16_len(value) <= IDENTIFIER
}

fn level(value: &Value) -> Option<&str> {
    value.as_str().filter(|level| LEVELS.contains(level))
}

/// `mcpAccessRank(level)`.
pub fn rank(level: &str) -> usize {
    LEVELS.iter().position(|known| *known == level).unwrap_or(0)
}

/// `isLevels(value, maximum)`.
fn levels(value: Option<&Value>, maximum: usize) -> Option<Vec<(String, String)>> {
    let record = value?.as_object()?;
    if record.len() > maximum {
        return None;
    }
    js_entries(record)
        .into_iter()
        .map(|(id, granted)| {
            let granted = level(&granted).filter(|_| identifier(&id))?.to_owned();
            Some((id, granted))
        })
        .collect()
}

/// `isAgents(value)`: `Some(None)` is `null`.
fn agents(value: Option<&Value>) -> Option<Option<Vec<String>>> {
    match value? {
        Value::Null => Some(None),
        Value::Array(items) if items.len() <= AGENT_LIMIT => items
            .iter()
            .map(|item| item.as_str().filter(|id| identifier(id)).map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .map(Some),
        _ => None,
    }
}

/// `isAccess(value)`.
fn access(value: Option<&Value>) -> Option<Access> {
    let record = value?.as_object()?;
    if record.keys().any(|key| key != "agents" && key != "everyone" && key != "roles") {
        return None;
    }
    Some(Access {
        agents: agents(record.get("agents"))?,
        everyone: level(record.get("everyone")?)?.to_owned(),
        roles: levels(record.get("roles"), ROLE_LIMIT)?,
    })
}

/// `isRevision(value)`: a safe integer, not negative.
fn revision(value: Option<&Value>) -> Option<f64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE_INTEGER && number >= 0.0).then_some(number)
}

/// A revision as `JSON.stringify` writes it (an integer without a fraction).
pub fn revision_json(revision: f64) -> Value {
    if revision.fract() == 0.0 && revision.abs() <= MAX_SAFE_INTEGER {
        json!(revision as i64)
    } else {
        json!(revision)
    }
}

/// `parseSetMcpAccessInput(value)`.
pub fn parse_set_access(value: &Value) -> Result<SetAccess, String> {
    let invalid = || INVALID_CHANGE.to_owned();
    let record = value.as_object().ok_or_else(invalid)?;
    if record.keys().any(|key| key != "revision" && key != "mcpServerId" && key != "access") {
        return Err(invalid());
    }
    let revision = revision(record.get("revision")).ok_or_else(invalid)?;
    let mcp_server_id = record.get("mcpServerId").and_then(Value::as_str).filter(|id| identifier(id)).ok_or_else(invalid)?;
    let access = access(record.get("access")).ok_or_else(invalid)?;
    Ok(SetAccess { revision, mcp_server_id: mcp_server_id.to_owned(), access: access.copied() })
}

/// `decodeMcpAccessSnapshot(value)` (another server's answer): `{ revision, mine, servers? }`, with each access copied.
pub fn decode_snapshot(value: &Value) -> Result<Value, String> {
    let invalid = || "Invalid MCP access.".to_owned();
    let record = value.as_object().ok_or_else(invalid)?;
    let revision = revision(record.get("revision")).ok_or_else(invalid)?;
    let mine = levels(record.get("mine"), SERVER_LIMIT).ok_or_else(invalid)?;
    let servers = match record.get("servers") {
        None => None,
        Some(servers) => {
            let servers = servers.as_object().filter(|servers| servers.len() <= SERVER_LIMIT).ok_or_else(invalid)?;
            let mut copied = Vec::with_capacity(servers.len());
            for (id, value) in js_entries(servers) {
                let access = access(Some(&value)).filter(|_| identifier(&id)).ok_or_else(invalid)?;
                copied.push((id, access.copied().to_json()));
            }
            Some(js_object(copied))
        }
    };
    let mut snapshot = Map::new();
    snapshot.insert("revision".to_owned(), revision_json(revision));
    snapshot.insert("mine".to_owned(), Value::Object(js_object(mine.into_iter().map(|(id, level)| (id, json!(level))))));
    if let Some(servers) = servers {
        snapshot.insert("servers".to_owned(), Value::Object(servers));
    }
    Ok(Value::Object(snapshot))
}

/// `sameMcpAgents(left, right)`.
pub fn same_agents(left: Option<&[String]>, right: Option<&[String]>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            let mut unique_left: Vec<&String> = left.iter().collect();
            unique_left.sort();
            unique_left.dedup();
            let mut unique_right: Vec<&String> = right.iter().collect();
            unique_right.sort();
            unique_right.dedup();
            unique_left.len() == unique_right.len() && right.iter().all(|agent| left.contains(agent))
        }
        (left, right) => left.is_none() && right.is_none(),
    }
}

/// `mcpAgentsOnlyAdded(before, after)`.
pub fn agents_only_added(before: Option<&[String]>, after: Option<&[String]>) -> bool {
    let Some(after) = after else { return true };
    before.is_some_and(|before| before.iter().all(|agent| after.contains(agent)))
}

#[derive(Debug, Default)]
struct State {
    servers: Vec<(String, Access)>,
    revision: f64,
    closed: bool,
}

impl State {
    fn stored(&self, mcp_server_id: &str) -> Option<&Access> {
        self.servers.iter().find(|(id, _)| id == mcp_server_id).map(|(_, access)| access)
    }
}

/// `decodeStored(parsed)`: `None` for a file of another shape; `Err` where `parseSetMcpAccessInput` throws.
fn decode_stored(parsed: &Value) -> Result<Option<State>, String> {
    let Some(record) = parsed.as_object() else { return Ok(None) };
    if record.get("version").and_then(Value::as_f64) != Some(1.0) {
        return Ok(None);
    }
    let Some(servers) = record.get("servers").and_then(Value::as_object) else { return Ok(None) };
    let Some(revision) = record.get("revision").filter(|value| value.is_number()) else { return Ok(None) };
    let mut stored = Vec::new();
    for (mcp_server_id, access) in js_entries(servers) {
        let change = parse_set_access(&json!({ "revision": revision, "mcpServerId": mcp_server_id, "access": access }))?;
        stored.push((mcp_server_id, change.access));
    }
    Ok(Some(State { servers: stored, revision: revision.as_f64().unwrap_or(0.0), closed: false }))
}

/// `McpAccessStore`.
#[derive(Debug)]
pub struct McpAccessStore {
    path: PathBuf,
    state: Mutex<State>,
    /// `#writes`: one write at a time.
    writes: Mutex<()>,
}

impl McpAccessStore {
    /// A store of `<user_data>/codebot-mcp-access-v1.json`, not read yet (every agent is allowed until [`Self::load`]).
    pub fn new(user_data: &Path) -> Self {
        Self { path: user_data.join(MCP_ACCESS_FILE), state: Mutex::default(), writes: Mutex::new(()) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `load()`: false when the file is there but did not read (the store is closed then).
    pub fn load(&self) -> bool {
        let loaded = match files::read_text(&self.path) {
            Text::Missing => return true,
            Text::Failed(_) => None,
            Text::Read(text) => files::parse_json(&text).map(|parsed| decode_stored(&parsed)),
        };
        let mut state = self.state();
        match loaded {
            Some(Ok(Some(stored))) => {
                *state = stored;
                true
            }
            _ => {
                state.closed = true;
                false
            }
        }
    }

    fn read_again_when_closed(&self) -> Result<(), FileFailure> {
        let _write = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.state().closed {
            return Ok(());
        }
        match files::read_text(&self.path) {
            Text::Missing => Ok(()),
            Text::Failed(failure) => Err(failure),
            Text::Read(text) => match files::parse_json(&text).map(|parsed| decode_stored(&parsed)) {
                Some(Ok(Some(stored))) => {
                    *self.state() = stored;
                    Ok(())
                }
                _ => files::keep_damaged_file(&self.path),
            },
        }
    }

    /// `revision()`.
    pub fn revision(&self) -> f64 {
        self.state().revision
    }

    /// `get(mcpServerId)`.
    pub fn get(&self, mcp_server_id: &str) -> Access {
        let state = self.state();
        if state.closed {
            return Access::closed();
        }
        state.stored(mcp_server_id).map_or_else(Access::default_access, Access::copied)
    }

    /// `allowsAgent(mcpServerId, agentId)`.
    pub fn allows_agent(&self, mcp_server_id: &str, agent_id: Option<&str>) -> bool {
        let state = self.state();
        if state.closed {
            return false;
        }
        match state.stored(mcp_server_id).and_then(|access| access.agents.as_ref()) {
            None => true,
            Some(agents) => agent_id.is_some_and(|agent| agents.iter().any(|id| id == agent)),
        }
    }

    /// `set(change, existing)`: the servers that still exist keep their access, the changed one gets the new access,
    /// and the revision goes up by one. A change made from another revision is [`SetFailure::Stale`].
    pub fn set(&self, change: &SetAccess, existing: &[String]) -> Result<(), SetFailure> {
        self.read_again_when_closed().map_err(SetFailure::File)?;
        let saved = self
            .replace(1, |state| {
                if change.revision != state.revision {
                    return None;
                }
                let mut next: Vec<(String, Access)> = Vec::new();
                for id in existing {
                    if next.iter().any(|(kept, _)| kept == id) {
                        continue;
                    }
                    let kept = if state.closed { Some(Access::closed()) } else { state.stored(id).cloned() };
                    if let Some(kept) = kept {
                        next.push((id.clone(), kept));
                    }
                }
                let access = change.access.copied();
                match next.iter_mut().find(|(id, _)| *id == change.mcp_server_id) {
                    Some(slot) => slot.1 = access,
                    None => next.push((change.mcp_server_id.clone(), access)),
                }
                Some(next)
            })
            .map_err(SetFailure::File)?;
        if saved { Ok(()) } else { Err(SetFailure::Stale) }
    }

    /// `remove(mcpServerId)`: nothing is written when the server has no access of its own or the store is closed.
    pub fn remove(&self, mcp_server_id: &str) -> Result<(), FileFailure> {
        self.replace(0, |state| {
            if state.closed || state.stored(mcp_server_id).is_none() {
                return None;
            }
            Some(state.servers.iter().filter(|(id, _)| id != mcp_server_id).cloned().collect())
        })
        .map(|_| ())
    }

    /// `#replace(next, step)`: one write at a time; the state changes after the file is written.
    fn replace(
        &self,
        step: u8,
        next: impl FnOnce(&State) -> Option<Vec<(String, Access)>>,
    ) -> Result<bool, FileFailure> {
        let _write = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let (servers, revision) = {
            let state = self.state();
            let Some(servers) = next(&state) else { return Ok(false) };
            (servers, state.revision + f64::from(step))
        };
        let content = json!({
            "version": 1,
            "revision": revision_json(revision),
            "servers": js_object(servers.iter().map(|(id, access)| (id.clone(), access.to_json()))),
        });
        files::write_json_atomically(&self.path, &content)?;
        *self.state() = State { servers, revision, closed: false };
        Ok(true)
    }

    /// `mcpAccessSnapshot(store, ids, LOCAL_OWNER, [], () => true)`: the owner of this computer manages every server
    /// and sees each server's access.
    pub fn local_snapshot(&self, mcp_server_ids: &[String]) -> Value {
        let mine = js_object(mcp_server_ids.iter().map(|id| (id.clone(), json!("manage"))));
        let servers = js_object(mcp_server_ids.iter().map(|id| (id.clone(), self.get(id).to_json())));
        json!({ "revision": revision_json(self.revision()), "mine": mine, "servers": servers })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access_value() -> Value {
        json!({ "agents": ["a1", "a1", "a2"], "everyone": "none", "roles": { "r1": "use" } })
    }

    #[test]
    fn a_change_is_checked_as_in_the_contracts() {
        let parsed = parse_set_access(&json!({ "revision": 3, "mcpServerId": "m1", "access": access_value() })).unwrap();
        assert_eq!(parsed.revision, 3.0);
        assert_eq!(parsed.access.agents, Some(vec!["a1".to_owned(), "a2".to_owned()]));
        assert_eq!(parsed.access.roles, vec![("r1".to_owned(), "use".to_owned())]);
        for bad in [
            json!(null),
            json!({ "revision": -1, "mcpServerId": "m1", "access": access_value() }),
            json!({ "revision": 1.5, "mcpServerId": "m1", "access": access_value() }),
            json!({ "revision": 1, "mcpServerId": "", "access": access_value() }),
            json!({ "revision": 1, "mcpServerId": "m1", "access": access_value(), "extra": 1 }),
            json!({ "revision": 1, "mcpServerId": "m1", "access": { "agents": null, "everyone": "all", "roles": {} } }),
            json!({ "revision": 1, "mcpServerId": "m1", "access": { "everyone": "use", "roles": {} } }),
            json!({ "revision": 1, "mcpServerId": "m1", "access": { "agents": null, "everyone": "use", "roles": [] } }),
            json!({ "revision": 1, "mcpServerId": "m1", "access": { "agents": [""], "everyone": "use", "roles": {} } }),
            json!({ "revision": 1, "mcpServerId": "x".repeat(129), "access": access_value() }),
        ] {
            assert_eq!(parse_set_access(&bad), Err(INVALID_CHANGE.to_owned()), "{bad}");
        }
        assert!(parse_set_access(&json!({ "revision": 1.0, "mcpServerId": "m1", "access": access_value() })).is_ok());
    }

    #[test]
    fn objects_keep_the_javascript_key_order() {
        let entries = ["b", "10", "a", "2", "01", "4294967295", "2"].map(|key| (key.to_owned(), json!(key)));
        let keys: Vec<String> = js_object(entries).keys().cloned().collect();
        assert_eq!(keys, ["2", "10", "b", "a", "01", "4294967295"]);
    }

    #[test]
    fn agents_compare_as_sets() {
        let list = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        assert!(same_agents(None, None));
        assert!(!same_agents(None, Some(&[])));
        assert!(same_agents(Some(&list(&["a", "b", "a"])), Some(&list(&["b", "a"]))));
        assert!(!same_agents(Some(&list(&["a"])), Some(&list(&["a", "b"]))));
        assert!(agents_only_added(Some(&list(&["a"])), None));
        assert!(agents_only_added(Some(&list(&["a"])), Some(&list(&["a", "b"]))));
        assert!(!agents_only_added(None, Some(&list(&["a"]))));
        assert!(!agents_only_added(Some(&list(&["a"])), Some(&list(&["b"]))));
    }

    #[test]
    fn the_store_saves_removes_and_rejects_a_stale_change() {
        let folder = tempfile::tempdir().unwrap();
        let store = McpAccessStore::new(folder.path());
        assert!(store.load(), "a missing file loads");
        assert!(store.allows_agent("m1", None));
        assert_eq!(store.get("m1"), Access::default_access());
        let change = parse_set_access(&json!({ "revision": 0, "mcpServerId": "m1", "access": access_value() })).unwrap();
        store.set(&change, &["m2".to_owned(), "m1".to_owned()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.path().join(MCP_ACCESS_FILE)).unwrap(),
            "{\"version\":1,\"revision\":1,\"servers\":{\"m1\":{\"agents\":[\"a1\",\"a2\"],\"everyone\":\"none\",\"roles\":{\"r1\":\"use\"}}}}\n"
        );
        assert!(store.allows_agent("m1", Some("a2")));
        assert!(!store.allows_agent("m1", Some("a3")));
        assert!(!store.allows_agent("m1", None));
        assert_eq!(store.set(&change, &["m1".to_owned()]), Err(SetFailure::Stale));
        assert_eq!(
            store.local_snapshot(&["m1".to_owned(), "m2".to_owned()]),
            json!({
                "revision": 1,
                "mine": { "m1": "manage", "m2": "manage" },
                "servers": {
                    "m1": { "agents": ["a1", "a2"], "everyone": "none", "roles": { "r1": "use" } },
                    "m2": { "agents": null, "everyone": "use", "roles": {} },
                },
            })
        );
        store.remove("m2").unwrap();
        store.remove("m1").unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.path().join(MCP_ACCESS_FILE)).unwrap(),
            "{\"version\":1,\"revision\":1,\"servers\":{}}\n"
        );
        let again = McpAccessStore::new(folder.path());
        assert!(again.load());
        assert_eq!(again.revision(), 1.0);
    }

    #[test]
    fn access_that_did_not_read_at_the_start_is_read_before_a_change() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(MCP_ACCESS_FILE);
        std::fs::create_dir(&path).unwrap();
        let store = McpAccessStore::new(folder.path());
        assert!(!store.load());
        let change = |revision: u32| parse_set_access(&json!({ "revision": revision, "mcpServerId": "m1", "access": access_value() })).unwrap();
        let existing = ["m0".to_owned(), "m1".to_owned()];
        assert!(matches!(store.set(&change(0), &existing), Err(SetFailure::File(_))));
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, r#"{"version":1,"revision":4,"servers":{"m0":{"agents":["a7"],"everyone":"use","roles":{}}}}"#).unwrap();
        assert_eq!(store.set(&change(0), &existing), Err(SetFailure::Stale));
        store.set(&change(4), &existing).unwrap();
        assert!(store.allows_agent("m0", Some("a7")) && !store.allows_agent("m0", Some("a1")));
    }

    #[test]
    fn a_damaged_file_closes_the_store_until_an_admin_saves() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(MCP_ACCESS_FILE);
        for damaged in [
            "{",
            "{\"version\":2,\"revision\":0,\"servers\":{}}",
            "{\"version\":1,\"revision\":\"0\",\"servers\":{}}",
            "{\"version\":1,\"revision\":0.5,\"servers\":{\"m1\":{\"agents\":null,\"everyone\":\"use\",\"roles\":{}}}}",
            "{\"version\":1,\"revision\":0,\"servers\":{\"m1\":{\"agents\":null}}}",
        ] {
            std::fs::write(&path, damaged).unwrap();
            let store = McpAccessStore::new(folder.path());
            assert!(!store.load(), "{damaged}");
            assert!(!store.allows_agent("m1", Some("a1")));
            assert_eq!(store.get("m1"), Access::closed());
        }
        let store = McpAccessStore::new(folder.path());
        assert!(!store.load());
        store.remove("m1").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"version\":1,\"revision\":0,\"servers\":{\"m1\":{\"agents\":null}}}");
        let change = parse_set_access(&json!({ "revision": 0, "mcpServerId": "m1", "access": access_value() })).unwrap();
        store.set(&change, &["m0".to_owned(), "m1".to_owned()]).unwrap();
        assert_eq!(store.get("m0"), Access::closed(), "the other servers stay closed");
        let kept = std::fs::read_dir(folder.path()).unwrap().filter(|entry| entry.as_ref().unwrap().path().to_string_lossy().contains(".corrupt-"));
        assert_eq!(kept.count(), 1, "the damaged file is kept");
        assert!(store.allows_agent("m1", Some("a1")));
        assert!(store.load());
    }
}
