//! `agent-notification-level-store.ts`: the notification levels that each member of this computer's server chose
//! (`codebot-agent-notification-levels-v1.json`, file version 2; version 1 is read too). The remote server manager
//! reads and sets the entry of the owner ([`OWNER_NOTIFICATION_KEY`]) for the local server.
//!
//! The file is written as `JSON.stringify({ version: 2, members }) + "\n"` (`writePreferenceFile`), atomically. A file
//! that is missing or is not JSON is an empty store; a file of another shape is ignored; another read error is the
//! error of [`AgentNotificationLevelStore::load`].
use crate::error::{Failure, Outcome};
use crate::js;
use crate::store::NOTIFICATION_LEVELS;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// `OWNER_NOTIFICATION_KEY`.
pub const OWNER_NOTIFICATION_KEY: &str = "owner";
/// `AGENT_NOTIFICATION_LEVELS_FILE` (application-services.ts).
pub const AGENT_NOTIFICATION_LEVELS_FILE: &str = "codebot-agent-notification-levels-v1.json";
/// `AGENT_NOTIFICATION_LEVEL_LIMIT`.
pub const AGENT_NOTIFICATION_LEVEL_LIMIT: usize = 1000;

/// `MemberLevels`: the server level and the agent levels in the key order of the JavaScript object.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MemberLevels {
    pub server: Option<String>,
    pub agents: Vec<(String, String)>,
    /// When a timed mute ends (ms since 1970), by agent id. The agent has the level `nothing` until then. A mute
    /// that has no entry here lasts until the member turns it off.
    pub until: Vec<(String, u64)>,
}

type Listener = Arc<dyn Fn(&str) + Send + Sync>;

/// `EMPTY_AGENT_NOTIFICATION_LEVELS`: `{ server: null, agents: [] }`.
pub fn empty_snapshot() -> Value {
    serde_json::json!({ "server": null, "agents": [] })
}

pub struct AgentNotificationLevelStore {
    path: PathBuf,
    members: Mutex<Vec<(String, MemberLevels)>>,
    writes: tokio::sync::Mutex<()>,
    listeners: Mutex<Vec<Listener>>,
}

fn is_level(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).filter(|level| NOTIFICATION_LEVELS.contains(level)).map(str::to_string)
}

fn decode_levels(value: Option<&Value>) -> Vec<(String, String)> {
    value.and_then(Value::as_object).map_or_else(Vec::new, |record| {
        record.iter().filter_map(|(id, level)| Some((id.clone(), is_level(Some(level))?))).collect()
    })
}

fn decode_until(value: Option<&Value>) -> Vec<(String, u64)> {
    value.and_then(Value::as_object).map_or_else(Vec::new, |record| {
        record.iter().filter_map(|(id, at)| Some((id.clone(), at.as_u64().filter(|at| *at > 0)?))).collect()
    })
}

/// The ms of now.
fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64)
}

/// The entry of the agent ends at `until` (and has an end) before `at`.
fn over(until: &[(String, u64)], agent: &str, at: u64) -> bool {
    until.iter().any(|(id, end)| id == agent && *end <= at)
}

/// `decodeFile(parsed)`.
fn decode_file(parsed: &Value) -> Option<Vec<(String, MemberLevels)>> {
    let record = parsed.as_object()?;
    let members = record.get("members")?.as_object()?;
    let version = record.get("version").and_then(Value::as_f64)?;
    if version != 1.0 && version != 2.0 {
        return None;
    }
    Some(
        members
            .iter()
            .filter(|(_, value)| value.is_object())
            .map(|(key, value)| {
                let levels = if version == 1.0 {
                    MemberLevels { server: None, agents: decode_levels(Some(value)), until: Vec::new() }
                } else {
                    MemberLevels {
                        server: is_level(value.get("server")),
                        agents: decode_levels(value.get("agents")),
                        until: decode_until(value.get("until")),
                    }
                };
                (key.clone(), levels)
            })
            .collect(),
    )
}

fn file_value(members: &[(String, MemberLevels)]) -> Value {
    let mut out = Map::new();
    for (key, levels) in members {
        let mut agents = Map::new();
        for (agent, level) in &levels.agents {
            js::set_key(&mut agents, agent, Value::String(level.clone()));
        }
        let mut member = json!({ "server": levels.server, "agents": agents });
        // The key is there only for a timed mute: an app that does not know it ignores it.
        if !levels.until.is_empty() {
            let mut until = Map::new();
            for (agent, at) in &levels.until {
                js::set_key(&mut until, agent, json!(at));
            }
            member["until"] = Value::Object(until);
        }
        js::set_key(&mut out, key, member);
    }
    json!({ "version": 2, "members": out })
}

/// `{ ...record, [key]: value }` on a list in JavaScript key order.
fn with_entry<T: Clone>(entries: &[(String, T)], key: &str, value: T) -> Vec<(String, T)> {
    let mut map = Map::new();
    for (index, (name, _)) in entries.iter().enumerate() {
        js::set_key(&mut map, name, json!(index));
    }
    js::set_key(&mut map, key, json!(-1));
    map.iter()
        .map(|(name, index)| {
            let item = match index.as_i64() {
                Some(-1) => value.clone(),
                Some(index) => entries[index as usize].1.clone(),
                None => value.clone(),
            };
            (name.clone(), item)
        })
        .collect()
}

impl AgentNotificationLevelStore {
    pub fn new(path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            path,
            members: Mutex::new(Vec::new()),
            writes: tokio::sync::Mutex::new(()),
            listeners: Mutex::new(Vec::new()),
        })
    }

    /// The store of the app data folder.
    pub fn in_folder(user_data: &Path) -> Arc<Self> {
        Self::new(user_data.join(AGENT_NOTIFICATION_LEVELS_FILE))
    }

    /// `load()`.
    pub fn load(&self) -> Outcome<()> {
        let text = match std::fs::read(&self.path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(crate::store::io_failure(&error)),
        };
        // `JSON.parse` fails on a byte order mark: a `SyntaxError`, which the store ignores.
        let Some(parsed) = js::parse(&text).filter(|_| !text.starts_with('\u{feff}')) else { return Ok(()) };
        if let Some(members) = decode_file(&parsed) {
            *self.members.lock().unwrap_or_else(PoisonError::into_inner) = members;
        }
        Ok(())
    }

    /// `subscribe(listener)`: the listener gets the member key of each change.
    pub fn subscribe(&self, listener: impl Fn(&str) + Send + Sync + 'static) {
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::new(listener));
    }

    fn member(&self, key: &str) -> MemberLevels {
        self.members
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, levels)| levels.clone())
            .unwrap_or_default()
    }

    /// `levels(key)`: without the mutes that have ended.
    pub fn levels(&self, key: &str) -> Vec<(String, String)> {
        self.levels_at(key, now())
    }

    /// [`Self::levels`] at the time `at` (ms).
    pub fn levels_at(&self, key: &str, at: u64) -> Vec<(String, String)> {
        let member = self.member(key);
        member.agents.into_iter().filter(|(agent, _)| !over(&member.until, agent, at)).collect()
    }

    /// `serverLevel(key)`.
    pub fn server_level(&self, key: &str) -> Option<String> {
        self.member(key).server
    }

    /// `snapshot(key, hidden)`: `{ server, agents: [{ agentId, level }] }`, and `mutedUntil: { agentId: ms }` when a
    /// timed mute runs. A mute that has ended is not in it.
    pub fn snapshot(&self, key: &str, hidden: &[String]) -> Value {
        self.snapshot_at(key, hidden, now())
    }

    /// [`Self::snapshot`] at the time `at` (ms).
    pub fn snapshot_at(&self, key: &str, hidden: &[String], at: u64) -> Value {
        let member = self.member(key);
        let shown = |agent: &String| !hidden.contains(agent) && !over(&member.until, agent, at);
        let agents: Vec<Value> = member
            .agents
            .iter()
            .filter(|(agent, _)| shown(agent))
            .map(|(agent, level)| json!({ "agentId": agent, "level": level }))
            .collect();
        let mut snapshot = json!({ "server": member.server, "agents": agents });
        let mut until = Map::new();
        for (agent, end) in member.until.iter().filter(|(agent, _)| shown(agent)) {
            js::set_key(&mut until, agent, json!(end));
        }
        if !until.is_empty() {
            snapshot["mutedUntil"] = Value::Object(until);
        }
        snapshot
    }

    /// `set(key, { agentId, level })`. A timed mute of the agent ends.
    pub async fn set(&self, key: &str, agent_id: &str, level: Option<&str>) -> Outcome<Value> {
        self.apply(key, agent_id, level, None).await
    }

    /// The agent has the level `nothing` (the mute) until `until` (ms since 1970). When the time comes, the store
    /// removes the mute and tells its listeners, as it does for a change that the member makes.
    pub async fn set_until(self: &Arc<Self>, key: &str, agent_id: &str, until: u64) -> Outcome<Value> {
        let snapshot = self.apply(key, agent_id, Some("nothing"), Some(until)).await?;
        let (store, key, agent_id) = (Arc::clone(self), key.to_string(), agent_id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(until.saturating_sub(now()))).await;
            // A later change of this agent has replaced or removed the end time: leave it.
            let current = store.member(&key).until.into_iter().find(|(id, _)| *id == agent_id);
            if current.is_some_and(|(_, end)| end == until) {
                let _ = store.apply(&key, &agent_id, None, None).await;
            }
        });
        Ok(snapshot)
    }

    async fn apply(&self, key: &str, agent_id: &str, level: Option<&str>, until: Option<u64>) -> Outcome<Value> {
        self.update(|members| {
            let current = members.iter().find(|(name, _)| name == key).map(|(_, levels)| levels.clone()).unwrap_or_default();
            let mut agents: Vec<(String, String)> = match level {
                None => current.agents.into_iter().filter(|(agent, _)| agent != agent_id).collect(),
                Some(level) => {
                    let existing = current.agents.iter().any(|(agent, _)| agent == agent_id);
                    if existing {
                        current
                            .agents
                            .into_iter()
                            .map(|(agent, old)| if agent == agent_id { (agent, level.to_string()) } else { (agent, old) })
                            .collect()
                    } else {
                        with_entry(&current.agents, agent_id, level.to_string())
                    }
                }
            };
            if agents.len() > AGENT_NOTIFICATION_LEVEL_LIMIT {
                agents.drain(..agents.len() - AGENT_NOTIFICATION_LEVEL_LIMIT);
            }
            let mut ends: Vec<(String, u64)> = current.until.into_iter().filter(|(agent, _)| agent != agent_id).collect();
            if let Some(until) = until {
                ends = with_entry(&ends, agent_id, until);
            }
            ends.retain(|(agent, _)| agents.iter().any(|(id, _)| id == agent));
            Some(with_entry(members, key, MemberLevels { server: current.server, agents, until: ends }))
        })
        .await?;
        self.changed(key);
        Ok(self.snapshot(key, &[]))
    }

    /// `setServer(key, level)`.
    pub async fn set_server(&self, key: &str, level: Option<&str>) -> Outcome<Value> {
        self.update(|members| {
            let agents = members.iter().find(|(name, _)| name == key).map(|(_, levels)| levels.agents.clone()).unwrap_or_default();
            let until = members.iter().find(|(name, _)| name == key).map(|(_, levels)| levels.until.clone()).unwrap_or_default();
            Some(with_entry(members, key, MemberLevels { server: level.map(str::to_string), agents, until }))
        })
        .await?;
        self.changed(key);
        Ok(self.snapshot(key, &[]))
    }

    /// `removeMember(key)`.
    pub async fn remove_member(&self, key: &str) -> Outcome<()> {
        self.update(|members| {
            members.iter().any(|(name, _)| name == key).then(|| members.iter().filter(|(name, _)| name != key).cloned().collect())
        })
        .await
    }

    fn changed(&self, key: &str) {
        let listeners: Vec<Listener> = self.listeners.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for listener in listeners {
            listener(key);
        }
    }

    async fn update(
        &self,
        change: impl FnOnce(&[(String, MemberLevels)]) -> Option<Vec<(String, MemberLevels)>>,
    ) -> Outcome<()> {
        let _permit = self.writes.lock().await;
        let current = self.members.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let Some(members) = change(&current) else { return Ok(()) };
        let kept: Vec<(String, MemberLevels)> =
            members.into_iter().filter(|(_, levels)| levels.server.is_some() || !levels.agents.is_empty()).collect();
        let text = format!("{}\n", js::stringify(&file_value(&kept)));
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || codebot_services::fsutil::write_atomically(&path, &text, false))
            .await
            .map_err(|error| Failure::plain(error.to_string()))?
            .map_err(|error| crate::store::io_failure(&error))?;
        *self.members.lock().unwrap_or_else(PoisonError::into_inner) = kept;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn levels_are_written_and_read_in_the_typescript_format() {
        let folder = tempfile::tempdir().unwrap();
        let store = AgentNotificationLevelStore::in_folder(folder.path());
        store.load().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        store.subscribe(move |key| record.lock().unwrap().push(key.to_string()));
        assert_eq!(store.set_server(OWNER_NOTIFICATION_KEY, Some("needs-me")).await.unwrap(), json!({"server": "needs-me", "agents": []}));
        store.set(OWNER_NOTIFICATION_KEY, "b", Some("nothing")).await.unwrap();
        store.set(OWNER_NOTIFICATION_KEY, "7", Some("all")).await.unwrap();
        let text = std::fs::read_to_string(folder.path().join(AGENT_NOTIFICATION_LEVELS_FILE)).unwrap();
        assert_eq!(text, "{\"version\":2,\"members\":{\"owner\":{\"server\":\"needs-me\",\"agents\":{\"7\":\"all\",\"b\":\"nothing\"}}}}\n");
        let again = AgentNotificationLevelStore::in_folder(folder.path());
        again.load().unwrap();
        assert_eq!(again.snapshot(OWNER_NOTIFICATION_KEY, &[]), store.snapshot(OWNER_NOTIFICATION_KEY, &[]));
        store.set_server(OWNER_NOTIFICATION_KEY, None).await.unwrap();
        store.set(OWNER_NOTIFICATION_KEY, "b", None).await.unwrap();
        store.set(OWNER_NOTIFICATION_KEY, "7", None).await.unwrap();
        let empty = std::fs::read_to_string(folder.path().join(AGENT_NOTIFICATION_LEVELS_FILE)).unwrap();
        assert_eq!(empty, "{\"version\":2,\"members\":{}}\n");
        assert_eq!(seen.lock().unwrap().len(), 6);
    }

    #[tokio::test]
    async fn a_timed_mute_ends_at_its_time_and_stays_over_a_restart() {
        let folder = tempfile::tempdir().unwrap();
        let store = AgentNotificationLevelStore::in_folder(folder.path());
        store.load().unwrap();
        let end = now() + 3_600_000;
        store.set_until("owner", "chat", end).await.unwrap();
        store.set("owner", "other", Some("needs-me")).await.unwrap();
        let running = store.snapshot_at("owner", &[], end - 1);
        assert_eq!(running["agents"][0], json!({"agentId": "chat", "level": "nothing"}));
        assert_eq!(running["mutedUntil"], json!({"chat": end}));
        // The app starts again: the file keeps the end time.
        let again = AgentNotificationLevelStore::in_folder(folder.path());
        again.load().unwrap();
        assert_eq!(again.snapshot_at("owner", &[], end - 1), running);
        // The time is over: the mute is not in the snapshot or the levels, so no notice is held back.
        let over = again.snapshot_at("owner", &[], end);
        assert_eq!(over, json!({"server": null, "agents": [{"agentId": "other", "level": "needs-me"}]}));
        assert_eq!(again.levels_at("owner", end), vec![("other".to_string(), "needs-me".to_string())]);
        assert_eq!(again.levels_at("owner", end - 1).len(), 2);
    }

    #[tokio::test]
    async fn a_mute_is_personal_for_two_people_in_one_chat() {
        let folder = tempfile::tempdir().unwrap();
        let store = AgentNotificationLevelStore::in_folder(folder.path());
        store.load().unwrap();
        let end = now() + 3_600_000;
        // Ada mutes the chat for an hour; Ben has nothing set, and then mutes it without an end.
        store.set_until("ada", "chat", end).await.unwrap();
        assert_eq!(store.levels("ada"), vec![("chat".to_string(), "nothing".to_string())]);
        assert!(store.levels("ben").is_empty(), "the mute of Ada does not reach Ben");
        assert_eq!(store.snapshot("ben", &[]), json!({"server": null, "agents": []}));
        store.set("ben", "chat", Some("nothing")).await.unwrap();
        // Ada turns hers off: Ben keeps his.
        store.set("ada", "chat", None).await.unwrap();
        assert!(store.levels("ada").is_empty());
        assert_eq!(store.levels("ben"), vec![("chat".to_string(), "nothing".to_string())]);
        assert_eq!(store.snapshot("ben", &[]).get("mutedUntil"), None, "no end time for Ben");
    }

    #[tokio::test]
    async fn a_new_choice_ends_the_timer_of_the_old_one() {
        let folder = tempfile::tempdir().unwrap();
        let store = AgentNotificationLevelStore::in_folder(folder.path());
        store.load().unwrap();
        store.set_until("owner", "chat", now() + 3_600_000).await.unwrap();
        store.set("owner", "chat", Some("nothing")).await.unwrap();
        let snapshot = store.snapshot("owner", &[]);
        assert_eq!(snapshot, json!({"server": null, "agents": [{"agentId": "chat", "level": "nothing"}]}));
        store.set("owner", "chat", None).await.unwrap();
        let text = std::fs::read_to_string(folder.path().join(AGENT_NOTIFICATION_LEVELS_FILE)).unwrap();
        assert_eq!(text, "{\"version\":2,\"members\":{}}\n");
    }

    #[tokio::test(start_paused = true)]
    async fn the_store_removes_a_mute_and_tells_its_listeners_when_the_time_is_over() {
        let folder = tempfile::tempdir().unwrap();
        let store = AgentNotificationLevelStore::in_folder(folder.path());
        store.load().unwrap();
        let seen = Arc::new(Mutex::new(0));
        let count = Arc::clone(&seen);
        store.subscribe(move |_| *count.lock().unwrap() += 1);
        store.set_until("owner", "chat", now() + 60_000).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), 1);
        tokio::time::sleep(std::time::Duration::from_secs(61)).await;
        assert_eq!(*seen.lock().unwrap(), 2);
        assert_eq!(store.snapshot("owner", &[]), json!({"server": null, "agents": []}));
    }

    #[test]
    fn version_one_and_bad_files_are_read_as_typescript_reads_them() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(AGENT_NOTIFICATION_LEVELS_FILE);
        std::fs::write(&path, r#"{"version":1,"members":{"owner":{"a":"nothing","b":"loud"}}}"#).unwrap();
        let store = AgentNotificationLevelStore::new(path.clone());
        store.load().unwrap();
        assert_eq!(store.snapshot("owner", &[]), json!({"server": null, "agents": [{"agentId": "a", "level": "nothing"}]}));
        std::fs::write(&path, "not json").unwrap();
        let store = AgentNotificationLevelStore::new(path);
        store.load().unwrap();
        assert_eq!(store.snapshot("owner", &[]), json!({"server": null, "agents": []}));
    }
}
