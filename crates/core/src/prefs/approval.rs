//! `ApprovalAutomation` and `readApprovalAutomation` (src/main/approval-automation-store.ts): which agents answer
//! approval requests on their own. File `codebot-approval-automation-v3.json` (`{version: 3, defaultAutoApprove,
//! autoApproveOverrides}`), read once with the migrations of the v2 and v1 files; Electron reads it at its start, here
//! at the first use, with the agents known then.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value, json};

use super::fail::{Failure, Outcome};
use super::files::{self, Text};
use super::inputs::identifier;
use super::texts;
use crate::app_prefs::versioned;

/// `APPROVAL_AUTOMATION_FILE`, `V2_APPROVAL_AUTOMATION_FILE`, `LEGACY_APPROVAL_AUTOMATION_FILE`.
pub const FILE: &str = "codebot-approval-automation-v3.json";
pub const V2_FILE: &str = "codebot-approval-automation-v2.json";
pub const V1_FILE: &str = "codebot-approval-automation-v1.json";
/// `IPC_ENDPOINTS.app.approvalAutomation`.
pub const EVENT: &str = "app:approval-automation";
/// `INPUT_LIMITS.agents`.
const AGENTS_LIMIT: usize = 100;

/// `ApprovalAutomationPreference`.
#[derive(Clone, Debug, PartialEq)]
pub struct Preference {
    pub default_auto_approve: bool,
    /// Agent id to grant, in insertion order.
    pub overrides: Vec<(String, bool)>,
}

impl Preference {
    const DENY_ALL: Preference = Preference { default_auto_approve: false, overrides: Vec::new() };
    const TURBO_ON: Preference = Preference { default_auto_approve: true, overrides: Vec::new() };
    /// `DEFAULT_APPROVAL_AUTOMATION_PREFERENCE`.
    const DEFAULT: Preference = Preference { default_auto_approve: true, overrides: Vec::new() };

    pub fn to_json(&self) -> Value {
        let overrides: Map<String, Value> = self.overrides.iter().map(|(id, on)| (id.clone(), json!(on))).collect();
        json!({ "defaultAutoApprove": self.default_auto_approve, "autoApproveOverrides": overrides })
    }

    /// `isApprovalAutomationPreference(record)`.
    fn decode(record: &Map<String, Value>) -> Option<Self> {
        let default_auto_approve = record.get("defaultAutoApprove")?.as_bool()?;
        let overrides = record.get("autoApproveOverrides")?.as_object()?;
        if overrides.len() > AGENTS_LIMIT {
            return None;
        }
        let overrides = overrides
            .iter()
            .map(|(id, on)| Some((identifier(Some(&json!(id)))?.to_owned(), on.as_bool()?)))
            .collect::<Option<Vec<_>>>()?;
        Some(Self { default_auto_approve, overrides })
    }

    /// `agentAutoApprovalEnabled(preference, agentId)`.
    pub fn enabled(&self, agent_id: &str) -> bool {
        match self.overrides.iter().find(|(id, _)| id == agent_id) {
            Some((_, on)) => *on,
            None => self.default_auto_approve,
        }
    }

    fn known_only(&self, known: &HashSet<String>) -> Self {
        Self {
            default_auto_approve: self.default_auto_approve,
            overrides: self.overrides.iter().filter(|(id, _)| known.contains(id)).cloned().collect(),
        }
    }
}

/// `writeApprovalAutomation(path, preference)`.
fn write(path: &Path, preference: &Preference) -> Outcome<()> {
    let mut file = Map::new();
    file.insert("version".into(), json!(3));
    if let Value::Object(fields) = preference.to_json() {
        file.extend(fields);
    }
    files::write_json_atomically(path, &Value::Object(file))
}

/// `readApprovalAutomation(path, knownAgentIds, [v2, v1])`.
pub fn read(folder: &Path, known: &[String]) -> Outcome<Preference> {
    let path = folder.join(FILE);
    let mut text = None;
    for candidate in [FILE, V2_FILE, V1_FILE] {
        match files::read_text(&folder.join(candidate)) {
            Text::Missing => continue,
            Text::Failed(failure) => return Err(failure),
            Text::Read(read) => {
                text = Some(read);
                break;
            }
        }
    }
    let Some(text) = text else { return Ok(Preference::DEFAULT) };
    let Ok(parsed) = codebot_bridge::line_json::parse_value(text.as_bytes()) else { return Ok(Preference::DENY_ALL) };
    if let Some(record) = versioned(&parsed, 3.0)
        && let Some(preference) = Preference::decode(record)
    {
        return Ok(preference);
    }
    if let Some(record) = versioned(&parsed, 2.0)
        && let Some(turbo) = record.get("turbo").and_then(Value::as_bool)
        && let Some(preference) = Preference::decode(record)
    {
        return Ok(if turbo { Preference::TURBO_ON } else { preference });
    }
    if let Some(record) = versioned(&parsed, 1.0)
        && let Some(turbo) = record.get("turbo").and_then(Value::as_bool)
        && let Some(ids) = record.get("autoApproveAgentIds").and_then(Value::as_array)
        && ids.len() <= AGENTS_LIMIT
        && ids.iter().all(Value::is_string)
    {
        if turbo {
            write(&path, &Preference::TURBO_ON)?;
            return Ok(Preference::TURBO_ON);
        }
        let granted: HashSet<&str> = ids.iter().filter_map(Value::as_str).collect();
        let mut overrides: Vec<(String, bool)> = Vec::new();
        for id in known {
            let on = granted.contains(id.as_str());
            match overrides.iter_mut().find(|(seen, _)| seen == id) {
                Some(entry) => entry.1 = on,
                None => overrides.push((id.clone(), on)),
            }
        }
        let migrated = Preference { default_auto_approve: true, overrides };
        write(&path, &migrated)?;
        return Ok(migrated);
    }
    Ok(Preference::DENY_ALL)
}

/// `ApprovalAutomation`. The agent ids come from the caller (`knownAgentIds()`).
pub struct ApprovalAutomation {
    folder: PathBuf,
    preference: Mutex<Option<Preference>>,
    /// `#writes`: one change at a time.
    writes: Mutex<()>,
    deleting: Mutex<HashSet<String>>,
}

impl ApprovalAutomation {
    pub fn new(folder: &Path) -> Self {
        Self {
            folder: folder.to_path_buf(),
            preference: Mutex::new(None),
            writes: Mutex::new(()),
            deleting: Mutex::new(HashSet::new()),
        }
    }

    pub fn path(&self) -> PathBuf {
        self.folder.join(FILE)
    }

    /// The kept preference; the first call reads the file.
    fn kept(&self, known: &[String]) -> Outcome<Preference> {
        let mut slot = self.preference.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(preference) = slot.as_ref() {
            return Ok(preference.clone());
        }
        let preference = read(&self.folder, known)?;
        *slot = Some(preference.clone());
        Ok(preference)
    }

    /// `current()`: the overrides of known agents only.
    pub fn current(&self, known: &[String]) -> Outcome<Preference> {
        let set: HashSet<String> = known.iter().cloned().collect();
        Ok(self.kept(known)?.known_only(&set))
    }

    /// `autoApproves(agentId)`.
    pub fn auto_approves(&self, agent_id: &str, known: &[String]) -> Outcome<bool> {
        let deleting = self.deleting.lock().unwrap_or_else(PoisonError::into_inner).contains(agent_id);
        Ok(!deleting && known.iter().any(|id| id == agent_id) && self.kept(known)?.enabled(agent_id))
    }

    /// `set({ agentId, autoApprove })`: the new `current()`. The caller sends the change (`subscribe` listeners).
    pub fn set(&self, agent_id: &str, auto_approve: bool, known: &[String]) -> Outcome<Preference> {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        if auto_approve && self.deleting.lock().unwrap_or_else(PoisonError::into_inner).contains(agent_id) {
            return Err(Failure::text(texts::APPROVAL_WHILE_DELETING));
        }
        self.apply(agent_id, auto_approve, known)
    }

    /// `deleteAgent(agentId, remove)`: the grant is taken back first, then `remove` runs; the agent is not granted
    /// again meanwhile.
    pub fn delete_agent(&self, agent_id: &str, known: &[String], remove: impl FnOnce() -> Outcome<()>) -> Outcome<()> {
        self.deleting.lock().unwrap_or_else(PoisonError::into_inner).insert(agent_id.to_owned());
        let result = (|| {
            {
                let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
                self.apply(agent_id, false, known)?;
            }
            remove()
        })();
        self.deleting.lock().unwrap_or_else(PoisonError::into_inner).remove(agent_id);
        result
    }

    pub fn begin_delete(&self, agent_id: &str, known: &[String]) -> Outcome<()> {
        self.deleting.lock().unwrap_or_else(PoisonError::into_inner).insert(agent_id.to_owned());
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let applied = self.apply(agent_id, false, known).map(|_| ());
        if applied.is_err() {
            self.deleting.lock().unwrap_or_else(PoisonError::into_inner).remove(agent_id);
        }
        applied
    }

    pub fn end_delete(&self, agent_id: &str, remaining: &[String]) -> Outcome<()> {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        self.deleting.lock().unwrap_or_else(PoisonError::into_inner).remove(agent_id);
        if remaining.iter().any(|id| id == agent_id) {
            return Ok(());
        }
        let previous = self.kept(remaining)?;
        if !previous.overrides.iter().any(|(id, _)| id == agent_id) {
            return Ok(());
        }
        let next = Preference {
            default_auto_approve: previous.default_auto_approve,
            overrides: previous.overrides.iter().filter(|(id, _)| id != agent_id).cloned().collect(),
        };
        *self.preference.lock().unwrap_or_else(PoisonError::into_inner) = Some(next.clone());
        if let Err(failure) = write(&self.path(), &next) {
            *self.preference.lock().unwrap_or_else(PoisonError::into_inner) = Some(previous);
            return Err(failure);
        }
        Ok(())
    }

    /// `#apply`: the next preference is kept before the write and put back when the write fails.
    fn apply(&self, agent_id: &str, auto_approve: bool, known: &[String]) -> Outcome<Preference> {
        let previous = self.kept(known)?;
        let set: HashSet<String> = known.iter().cloned().collect();
        let mut next = previous.known_only(&set);
        if set.contains(agent_id) {
            match next.overrides.iter_mut().find(|(id, _)| id == agent_id) {
                Some(entry) => entry.1 = auto_approve,
                None => next.overrides.push((agent_id.to_owned(), auto_approve)),
            }
        }
        *self.preference.lock().unwrap_or_else(PoisonError::into_inner) = Some(next.clone());
        if let Err(failure) = write(&self.path(), &next) {
            *self.preference.lock().unwrap_or_else(PoisonError::into_inner) = Some(previous);
            return Err(failure);
        }
        Ok(next.known_only(&set))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn reads_migrates_and_writes() {
        let folder = tempfile::tempdir().unwrap();
        let known = ids(&["a1", "a2"]);
        assert_eq!(read(folder.path(), &known).unwrap(), Preference::DEFAULT);
        std::fs::write(folder.path().join(V1_FILE), r#"{"version":1,"turbo":false,"autoApproveAgentIds":["a2","x"]}"#)
            .unwrap();
        let migrated = read(folder.path(), &known).unwrap();
        assert_eq!(
            migrated.to_json(),
            json!({ "defaultAutoApprove": true, "autoApproveOverrides": { "a1": false, "a2": true } })
        );
        assert_eq!(
            std::fs::read_to_string(folder.path().join(FILE)).unwrap(),
            "{\"version\":3,\"defaultAutoApprove\":true,\"autoApproveOverrides\":{\"a1\":false,\"a2\":true}}\n"
        );
        std::fs::write(folder.path().join(FILE), "{").unwrap();
        assert_eq!(read(folder.path(), &known).unwrap(), Preference::DENY_ALL);
        std::fs::remove_file(folder.path().join(FILE)).unwrap();
        std::fs::write(
            folder.path().join(V2_FILE),
            r#"{"version":2,"turbo":true,"defaultAutoApprove":false,"autoApproveOverrides":{}}"#,
        )
        .unwrap();
        assert_eq!(read(folder.path(), &known).unwrap(), Preference::TURBO_ON);
        assert!(!folder.path().join(FILE).exists(), "a v2 file is not written again at the read");
    }

    #[test]
    fn set_keeps_known_agents_and_refuses_while_deleting() {
        let folder = tempfile::tempdir().unwrap();
        let store = ApprovalAutomation::new(folder.path());
        let known = ids(&["a1"]);
        let current = store.set("a1", false, &known).unwrap();
        assert_eq!(current.to_json(), json!({ "defaultAutoApprove": true, "autoApproveOverrides": { "a1": false } }));
        assert_eq!(store.set("zz", true, &known).unwrap(), current, "an unknown agent is not stored");
        assert!(!store.auto_approves("a1", &known).unwrap());
        let refused = store.delete_agent("a1", &known, || {
            assert_eq!(store.set("a1", true, &known).unwrap_err().message, texts::APPROVAL_WHILE_DELETING);
            Ok(())
        });
        assert!(refused.is_ok());
        assert!(store.set("a1", true, &known).is_ok());
        assert!(store.auto_approves("a1", &known).unwrap());
    }

    #[test]
    fn a_deleted_agent_loses_its_grant_and_its_rule() {
        let folder = tempfile::tempdir().unwrap();
        let store = ApprovalAutomation::new(folder.path());
        let known = ids(&["a1", "a2"]);
        store.set("a1", true, &known).unwrap();
        store.set("a2", false, &known).unwrap();
        store.begin_delete("a1", &known).unwrap();
        assert!(!store.auto_approves("a1", &known).unwrap());
        assert_eq!(store.set("a1", true, &known).unwrap_err().message, texts::APPROVAL_WHILE_DELETING);
        store.end_delete("a1", &ids(&["a2"])).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.path().join(FILE)).unwrap(),
            "{\"version\":3,\"defaultAutoApprove\":true,\"autoApproveOverrides\":{\"a2\":false}}\n"
        );
        store.begin_delete("a2", &ids(&["a2"])).unwrap();
        store.end_delete("a2", &ids(&["a2"])).unwrap();
        assert!(store.set("a2", true, &ids(&["a2"])).is_ok(), "a failed delete keeps the agent and ends the guard");
    }
}
