//! Who may use which agent of a server, and the audit log of the changes: `AgentAccessStore`
//! (src/main/agent-access-store.ts, `codebot-agent-access-v1.json`), `ServerAuditStore` (src/main/server-audit-store.ts,
//! `codebot-server-audit-v1.json`) and the contract parts of ipc-agent-access.ts and ipc-server-audit.ts. One object of
//! each per data folder: the team API of the host uses the same ones (`HostAdmin::access`, `HostAdmin::audit`).
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use codebot_app_services::{AppServices, RemoteServers};
use serde_json::{Map, Value, json};

use crate::HostAdmin;
use crate::fail::{Failure, Outcome};
use crate::files::{self, Text};
use crate::handlers::blocking;
use crate::identity::js_space;
use crate::remote::{self, capability as cap, route};
use crate::store::parse;
use crate::texts;
use crate::values::{js_length, js_order, record, safe_integer};

pub const AGENT_ACCESS_FILE: &str = "codebot-agent-access-v1.json";
pub const SERVER_AUDIT_FILE: &str = "codebot-server-audit-v1.json";

const COPY_ENDING: &str = ".copy";

/// `AGENT_ACCESS_LEVELS`, in rank order.
pub const AGENT_ACCESS_LEVELS: [&str; 4] = ["none", "view", "chat", "manage"];
/// `AGENT_ACCESS_ROLE_LIMIT`.
pub const ROLE_LIMIT: usize = 100;
/// `AGENT_ACCESS_ROLE_NAME_LIMIT`.
pub const ROLE_NAME_LIMIT: usize = 100;
const AGENT_LIMIT: usize = 1000;
const MEMBER_LIMIT: usize = 1000;
/// `INPUT_LIMITS.identifier`.
const IDENTIFIER_LIMIT: usize = 128;
/// `SERVER_AUDIT_ENTRY_LIMIT`.
pub const SERVER_AUDIT_ENTRY_LIMIT: usize = 500;
const AUDIT_NAME_LIMIT: usize = 200;
const AUDIT_TIME_LIMIT: usize = 40;
const MEMBER_ROLES: [&str; 2] = ["admin", "member"];

/// `LOCAL_OWNER` of host-admin-handlers.ts: the user of this computer, who owns its server.
pub const LOCAL_OWNER: (&str, &str) = ("local-owner", "owner");

/// `isIdentifier`: 1 to 128 characters.
fn is_identifier(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.is_empty() && js_length(text) <= IDENTIFIER_LIMIT)
}

fn bounded(value: Option<&Value>, limit: usize) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| js_length(text) <= limit)
}

/// `agentAccessRank(level)`.
pub fn rank(level: &str) -> usize {
    AGENT_ACCESS_LEVELS.iter().position(|known| *known == level).unwrap_or(0)
}

/// The keys of an object in the order `Object.keys` gives.
fn keys(levels: &Map<String, Value>) -> Vec<String> {
    match js_order(Value::Object(levels.clone())) {
        Value::Object(ordered) => ordered.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `isLevels`.
fn is_levels(value: Option<&Value>) -> bool {
    value.and_then(Value::as_object).is_some_and(|levels| {
        levels.len() <= AGENT_LIMIT
            && levels.iter().all(|(agent, level)| {
                is_identifier(&Value::String(agent.clone())) && level.as_str().is_some_and(|level| AGENT_ACCESS_LEVELS.contains(&level))
            })
    })
}

/// `AgentAccessRole`.
#[derive(Clone, Debug, PartialEq)]
pub struct Role {
    pub id: String,
    pub name: String,
    pub agents: Map<String, Value>,
    pub member_ids: Vec<String>,
}

impl Role {
    fn value(&self, agents: Map<String, Value>) -> Value {
        json!({ "id": self.id, "name": self.name, "agents": agents, "memberIds": self.member_ids })
    }
}

/// `isRole`.
fn is_role(value: &Value) -> bool {
    let Some(role) = record(value) else { return false };
    role.get("id").is_some_and(is_identifier)
        && bounded(role.get("name"), ROLE_NAME_LIMIT).is_some_and(|name| !name.trim_matches(js_space).is_empty())
        && is_levels(role.get("agents"))
        && role.get("memberIds").and_then(Value::as_array).is_some_and(|ids| ids.len() <= MEMBER_LIMIT && ids.iter().all(is_identifier))
}

/// `isRoles`: also no two roles with one id.
fn is_roles(value: Option<&Value>) -> bool {
    let Some(roles) = value.and_then(Value::as_array) else { return false };
    if roles.len() > ROLE_LIMIT || !roles.iter().all(is_role) {
        return false;
    }
    let mut ids: Vec<&str> = roles.iter().filter_map(|role| role.get("id").and_then(Value::as_str)).collect();
    let count = ids.len();
    ids.sort_unstable();
    ids.dedup();
    ids.len() == count
}

/// `copyRole`: the name trimmed, each member once.
fn copy_role(value: &Value) -> Role {
    let text = |name: &str| value.get(name).and_then(Value::as_str).unwrap_or_default();
    let mut member_ids: Vec<String> = Vec::new();
    for id in value.get("memberIds").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if !member_ids.iter().any(|known| known == id) {
            member_ids.push(id.to_owned());
        }
    }
    Role {
        id: text("id").to_owned(),
        name: text("name").trim_matches(js_space).to_owned(),
        agents: value.get("agents").and_then(Value::as_object).cloned().unwrap_or_default(),
        member_ids,
    }
}

/// `AgentAccessChange`.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub revision: i64,
    pub everyone: Map<String, Value>,
    pub roles: Vec<Role>,
}

impl Change {
    pub fn wire(&self) -> Value {
        json!({
            "revision": self.revision,
            "everyone": self.everyone,
            "roles": self.roles.iter().map(|role| role.value(role.agents.clone())).collect::<Vec<_>>(),
        })
    }
}

/// `isRevision`.
fn revision(value: Option<&Value>) -> Option<i64> {
    value.and_then(safe_integer).filter(|revision| *revision >= 0)
}

/// `parseAgentAccessChange`.
pub fn parse_change(value: &Value) -> Outcome<Change> {
    let invalid = || Failure::invalid("Invalid agent access change.");
    let fields = record(value).ok_or_else(invalid)?;
    if fields.keys().any(|key| key != "revision" && key != "everyone" && key != "roles") {
        return Err(invalid());
    }
    let revision = revision(fields.get("revision")).ok_or_else(invalid)?;
    if !is_levels(fields.get("everyone")) || !is_roles(fields.get("roles")) {
        return Err(invalid());
    }
    let everyone = fields.get("everyone").and_then(Value::as_object).cloned().unwrap_or_default();
    let roles = fields.get("roles").and_then(Value::as_array).map(|roles| roles.iter().map(copy_role).collect()).unwrap_or_default();
    Ok(Change { revision, everyone, roles })
}

/// `decodeAgentAccessSnapshot`.
pub fn decode_snapshot(value: &Value) -> Result<Value, String> {
    let message = "Invalid agent access.";
    let fields = record(value).ok_or(message)?;
    let revision = revision(fields.get("revision")).ok_or(message)?;
    let everyone = fields.get("everyone");
    let roles = fields.get("roles");
    if !is_levels(fields.get("mine")) || everyone.is_some_and(|e| !is_levels(Some(e))) || roles.is_some_and(|r| !is_roles(Some(r))) {
        return Err(message.into());
    }
    let mut snapshot = Map::new();
    snapshot.insert("revision".into(), json!(revision));
    snapshot.insert("mine".into(), fields.get("mine").cloned().unwrap_or_default());
    if let Some(everyone) = everyone {
        snapshot.insert("everyone".into(), everyone.clone());
    }
    if let Some(Value::Array(roles)) = roles {
        let roles: Vec<Value> = roles.iter().map(copy_role).map(|role| role.value(role.agents.clone())).collect();
        snapshot.insert("roles".into(), Value::Array(roles));
    }
    Ok(Value::Object(snapshot))
}

/// `AgentAccessState`: the stored roles of one server.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct State {
    pub revision: i64,
    pub everyone: Map<String, Value>,
    pub roles: Vec<Role>,
    /// The member who created each agent: that member always manages it.
    pub owners: Option<Map<String, Value>>,
}

impl State {
    /// The stored shape (`copyState`).
    pub fn value(&self) -> Value {
        let mut state = Map::new();
        state.insert("revision".into(), json!(self.revision));
        state.insert("everyone".into(), Value::Object(self.everyone.clone()));
        state.insert("roles".into(), Value::Array(self.roles.iter().map(|role| role.value(role.agents.clone())).collect()));
        if let Some(owners) = &self.owners {
            state.insert("owners".into(), Value::Object(owners.clone()));
        }
        Value::Object(state)
    }

    /// `onlyAgents(state, agents)`: the levels of these agents only, without the owners.
    fn only_agents(&self, agents: &[String]) -> Self {
        Self {
            revision: self.revision,
            everyone: only(&self.everyone, agents),
            roles: self.roles.iter().map(|role| Role { agents: only(&role.agents, agents), ..role.clone() }).collect(),
            owners: None,
        }
    }
}

fn only(levels: &Map<String, Value>, agents: &[String]) -> Map<String, Value> {
    levels.iter().filter(|(agent, _)| agents.contains(agent)).map(|(agent, level)| (agent.clone(), level.clone())).collect()
}

/// What `levels(serverId)` gives: the state, or `"closed"` when the file could not be read (nobody but owners and
/// admins gets an agent).
#[derive(Clone, Debug, PartialEq)]
pub enum Levels {
    Open(State),
    Closed,
}

/// `agentAccessLevel(state, member, agentId)`.
pub fn level(levels: &Levels, member_id: &str, member_role: &str, agent_id: &str) -> &'static str {
    if member_role != "member" {
        return "manage";
    }
    let Levels::Open(state) = levels else { return "none" };
    if state.owners.as_ref().and_then(|owners| owners.get(agent_id)).and_then(Value::as_str) == Some(member_id) {
        return "manage";
    }
    let known = |value: Option<&Value>| value.and_then(Value::as_str).and_then(|level| AGENT_ACCESS_LEVELS.iter().copied().find(|known| *known == level));
    let mut level = known(state.everyone.get(agent_id)).unwrap_or("none");
    for role in &state.roles {
        if level == "manage" {
            break;
        }
        if !role.member_ids.iter().any(|id| id == member_id) {
            continue;
        }
        if let Some(granted) = known(role.agents.get(agent_id))
            && rank(granted) > rank(level)
        {
            level = granted;
        }
    }
    level
}

/// `agentAccessSnapshot(state, member, shown)`.
pub fn snapshot(levels: &Levels, member_id: &str, member_role: &str, shown: &[String]) -> Value {
    let mut mine = Map::new();
    for agent in shown {
        let granted = level(levels, member_id, member_role, agent);
        if granted != "none" {
            mine.insert(agent.clone(), json!(granted));
        }
    }
    let stored = match levels {
        Levels::Open(state) => state.clone(),
        Levels::Closed => State::default(),
    };
    if member_role == "member" {
        return json!({ "revision": stored.revision, "mine": mine });
    }
    json!({
        "revision": stored.revision,
        "mine": mine,
        "everyone": only(&stored.everyone, shown),
        "roles": stored.roles.iter().map(|role| role.value(only(&role.agents, shown))).collect::<Vec<_>>(),
    })
}

/// `mergeShown(stored, sent, shown, existing)`: the levels of the agents the sender could not see stay.
fn merge_shown(stored: &Map<String, Value>, sent: &Map<String, Value>, shown: &[String], existing: &[String]) -> Map<String, Value> {
    let mut merged: Map<String, Value> = stored
        .iter()
        .filter(|(agent, _)| !shown.contains(agent) && (existing.is_empty() || existing.contains(agent)))
        .map(|(agent, level)| (agent.clone(), level.clone()))
        .collect();
    for (agent, level) in sent {
        if shown.contains(agent) {
            merged.insert(agent.clone(), level.clone());
        }
    }
    merged
}

/// A failed `set`: the change was made on an old revision (`AgentAccessStale`), or the file write failed.
#[derive(Debug, Clone, PartialEq)]
pub enum SetFailure {
    Stale,
    Failed(Failure),
}

type Servers = Vec<(String, State)>;

type Owners = Vec<(String, Map<String, Value>)>;

struct Loaded {
    servers: Servers,
    closed: bool,
    unreadable: bool,
    owners: Option<Owners>,
}

impl Loaded {
    fn open(servers: Servers) -> Self {
        Self { servers, closed: false, unreadable: false, owners: None }
    }

    fn closed(owners: Option<Owners>, unreadable: bool) -> Self {
        Self { servers: Servers::new(), closed: true, unreadable, owners }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum AgentOwner {
    Server,
    Member(String),
    Unknown,
}

type Listener = Box<dyn Fn(&str, &State) + Send + Sync>;

/// The result of a replacement: `None` is stale, `Some(None)` is unchanged.
type Replacement = Option<Option<State>>;

/// `AgentAccessStore`.
pub struct AgentAccessStore {
    path: PathBuf,
    loaded: Mutex<Option<Loaded>>,
    writes: Mutex<()>,
    listeners: Mutex<Vec<Listener>>,
}

fn decode_owners(value: Option<&Value>) -> Option<Option<Map<String, Value>>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(Value::Object(owners)) => Some(Some(owners.clone())),
        Some(_) => None,
    }
}

fn owners_in(parsed: &Value) -> Option<Owners> {
    let mut owners = Owners::new();
    for (server_id, state) in record(record(parsed)?.get("servers")?)? {
        owners.push((server_id.clone(), decode_owners(record(state)?.get("owners"))?.unwrap_or_default()));
    }
    Some(owners)
}

fn copy_path(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.file_name().map(|name| name.to_os_string()).unwrap_or_default();
    name.push(ending);
    path.with_file_name(name)
}

fn keep_damaged_file(path: &Path) -> Result<(), Failure> {
    let copy = (0..1000).map(|number| copy_path(path, &format!(".damaged-{number}"))).find(|copy| !copy.exists());
    let Some(copy) = copy else { return Ok(()) };
    std::fs::copy(path, &copy).map(drop).map_err(|error| Failure::io(&error, "copy", path))
}

/// `decodeServers` of the access file: `None` when any server is not valid.
fn decode_servers(parsed: &Value) -> Option<Servers> {
    let fields = record(parsed)?;
    if fields.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let mut servers = Servers::new();
    for (server_id, value) in record(fields.get("servers")?)? {
        let state = record(value)?;
        state.get("revision")?.as_f64()?;
        let mut change = Map::new();
        for key in ["revision", "everyone", "roles"] {
            change.insert(key.into(), state.get(key).cloned().unwrap_or(Value::Null));
        }
        let change = parse_change(&Value::Object(change)).ok()?;
        let entry = State { revision: change.revision, everyone: change.everyone, roles: change.roles, owners: decode_owners(state.get("owners"))? };
        match servers.iter_mut().find(|(id, _)| id == server_id) {
            Some(known) => known.1 = entry,
            None => servers.push((server_id.clone(), entry)),
        }
    }
    Some(servers)
}

impl AgentAccessStore {
    pub fn new(folder: &Path) -> Self {
        Self { path: folder.join(AGENT_ACCESS_FILE), loaded: Mutex::new(None), writes: Mutex::new(()), listeners: Mutex::default() }
    }

    fn load(&self) -> Loaded {
        match files::read_text(&self.path) {
            Text::Missing => Loaded::open(Servers::new()),
            Text::Failed(failure) => {
                tracing::error!(error = %failure.message, "The access of the members could not be read. Members have no access until it can be read.");
                Loaded::closed(self.saved_owners(), true)
            }
            Text::Read(text) => {
                let parsed = parse(&text);
                if let Some(servers) = parsed.as_ref().and_then(decode_servers) {
                    self.keep_copy(&text);
                    return Loaded::open(servers);
                }
                tracing::error!("The access of the members is damaged. Members have no access until an owner or admin saves the roles again.");
                Loaded::closed(parsed.as_ref().and_then(owners_in).or_else(|| self.saved_owners()), false)
            }
        }
    }

    fn saved_owners(&self) -> Option<Owners> {
        let Text::Read(text) = files::read_text(&copy_path(&self.path, COPY_ENDING)) else { return None };
        owners_in(&parse(&text)?)
    }

    fn keep_copy(&self, text: &str) {
        let path = copy_path(&self.path, COPY_ENDING);
        if matches!(files::read_text(&path), Text::Read(known) if known == text) {
            return;
        }
        if let Err(failure) = files::write_atomically(&path, text.as_bytes()) {
            tracing::warn!(error = %failure.message, "The copy of the access of the members was not saved.");
        }
    }

    fn with_loaded<T>(&self, read: impl FnOnce(&mut Loaded) -> T) -> T {
        let mut slot = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_none_or(|loaded| loaded.unreadable) {
            *slot = Some(self.load());
        }
        read(slot.get_or_insert_with(|| Loaded::closed(None, true)))
    }

    pub fn owner(&self, server_id: &str, agent_id: &str) -> AgentOwner {
        self.with_loaded(|loaded| {
            let owners = if loaded.closed {
                let Some(owners) = &loaded.owners else { return AgentOwner::Unknown };
                owners.iter().find(|(id, _)| id == server_id).map(|(_, owners)| owners)
            } else {
                loaded.servers.iter().find(|(id, _)| id == server_id).and_then(|(_, state)| state.owners.as_ref())
            };
            match owners.and_then(|owners| owners.get(agent_id)) {
                Some(Value::String(id)) if !id.is_empty() => AgentOwner::Member(id.clone()),
                None | Some(Value::String(_)) => AgentOwner::Server,
                Some(_) => AgentOwner::Unknown,
            }
        })
    }

    fn current(loaded: &Loaded, server_id: &str) -> State {
        if loaded.closed {
            return State::default();
        }
        loaded.servers.iter().find(|(id, _)| id == server_id).map(|(_, state)| state.clone()).unwrap_or_default()
    }

    /// `get(serverId)` (blocking).
    pub fn get(&self, server_id: &str) -> State {
        self.with_loaded(|loaded| Self::current(loaded, server_id))
    }

    /// `levels(serverId)` (blocking).
    pub fn levels(&self, server_id: &str) -> Levels {
        self.with_loaded(|loaded| if loaded.closed { Levels::Closed } else { Levels::Open(Self::current(loaded, server_id)) })
    }

    /// `subscribe(listener)`: called after each saved change.
    pub fn subscribe(&self, listener: Listener) {
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner).push(listener);
    }

    /// `#replace(serverId, next)`: one write at a time; a saved change gets the next revision (blocking).
    fn replace(&self, server_id: &str, next: impl FnOnce(&State, bool) -> Replacement) -> Result<State, SetFailure> {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let (current, closed, servers) = self.with_loaded(|loaded| {
            if !loaded.closed {
                return (Self::current(loaded, server_id), None, loaded.servers.clone());
            }
            let owners = loaded.owners.clone().filter(|_| !loaded.unreadable);
            let known = |owners: &Map<String, Value>| Some(owners.clone()).filter(|owners| !owners.is_empty());
            let servers: Servers =
                owners.iter().flatten().map(|(id, owners)| (id.clone(), State { owners: known(owners), ..State::default() })).collect();
            let current = servers.iter().find(|(id, _)| id == server_id).map(|(_, state)| state.clone()).unwrap_or_default();
            (current, Some(owners.is_some()), servers)
        });
        let Some(replacement) = next(&current, closed.is_some()) else { return Err(SetFailure::Stale) };
        let Some(replacement) = replacement else { return Ok(current) };
        match closed {
            Some(false) => return Err(SetFailure::Failed(Failure::text(texts::AGENT_ACCESS_UNREADABLE))),
            Some(true) => keep_damaged_file(&self.path).map_err(SetFailure::Failed)?,
            None => {}
        }
        let saved = State { revision: current.revision + 1, ..replacement };
        let mut servers = servers;
        match servers.iter_mut().find(|(id, _)| id == server_id) {
            Some(known) => known.1 = saved.clone(),
            None => servers.push((server_id.to_owned(), saved.clone())),
        }
        let file: Map<String, Value> = servers.iter().map(|(id, state)| (id.clone(), state.value())).collect();
        let text = format!("{}\n", codebot_services::js::stringify(&json!({ "version": 1, "servers": file })));
        files::write_atomically(&self.path, text.as_bytes()).map_err(SetFailure::Failed)?;
        self.keep_copy(&text);
        self.with_loaded(|loaded| *loaded = Loaded::open(servers));
        for listener in self.listeners.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            listener(server_id, &saved);
        }
        Ok(saved)
    }

    /// `set(serverId, change, shown, existing)` without the audit: the state before and the saved state (blocking).
    pub fn set(&self, server_id: &str, change: &Change, shown: &[String], existing: &[String]) -> Result<(State, State), SetFailure> {
        let mut before = None;
        let saved = self.replace(server_id, |current, _| {
            before = Some(current.clone());
            if change.revision != current.revision {
                return None;
            }
            let roles = change
                .roles
                .iter()
                .map(|role| {
                    let stored = current.roles.iter().find(|known| known.id == role.id).map(|known| known.agents.clone()).unwrap_or_default();
                    Role { agents: merge_shown(&stored, &role.agents, shown, existing), ..role.clone() }
                })
                .collect();
            Some(Some(State { revision: 0, everyone: merge_shown(&current.everyone, &change.everyone, shown, existing), roles, owners: current.owners.clone() }))
        })?;
        Ok((before.unwrap_or_default(), saved))
    }

    /// `removeMember(serverId, memberId)` (blocking).
    pub fn remove_member(&self, server_id: &str, member_id: &str) -> Result<(), SetFailure> {
        self.replace(server_id, |state, _| {
            if !state.roles.iter().any(|role| role.member_ids.iter().any(|id| id == member_id)) {
                return Some(None);
            }
            let roles = state
                .roles
                .iter()
                .map(|role| Role { member_ids: role.member_ids.iter().filter(|id| *id != member_id).cloned().collect(), ..role.clone() })
                .collect();
            Some(Some(State { roles, ..state.clone() }))
        })
        .map(|_| ())
    }

    /// `copyAgent(serverId, sourceAgentId, agentId)`: the copy gets the levels of the source (blocking).
    pub fn copy_agent(&self, server_id: &str, source_agent_id: &str, agent_id: &str) -> Result<(), SetFailure> {
        self.replace(server_id, |state, closed| {
            if closed {
                return Some(None);
            }
            let mut changed = false;
            let mut copy = |levels: &Map<String, Value>| {
                let mut levels = levels.clone();
                if let Some(level) = levels.get(source_agent_id).cloned() {
                    levels.insert(agent_id.to_owned(), level);
                    changed = true;
                }
                levels
            };
            let everyone = copy(&state.everyone);
            let roles = state.roles.iter().map(|role| Role { agents: copy(&role.agents), ..role.clone() }).collect();
            changed.then(|| State { everyone, roles, ..state.clone() }).map_or(Some(None), |next| Some(Some(next)))
        })
        .map(|_| ())
    }

    /// `claimAgents(serverId, agentIds, memberId)`: an agent without an owner gets this member (blocking).
    pub fn claim_agents(&self, server_id: &str, agent_ids: &[String], member_id: &str) -> Result<(), SetFailure> {
        self.replace(server_id, |state, closed| {
            if closed {
                return None;
            }
            let owners = state.owners.clone().unwrap_or_default();
            let added: Vec<&String> = agent_ids.iter().filter(|agent| !owners.contains_key(agent.as_str())).collect();
            if added.is_empty() {
                return Some(None);
            }
            let mut owners = owners;
            for agent in added {
                owners.insert(agent.clone(), Value::String(member_id.to_owned()));
            }
            Some(Some(State { owners: Some(owners), ..state.clone() }))
        })
        .map(|_| ())
    }
}

// The server audit log.

/// `serverAuditText(name)`: at most 200 UTF-16 units, cut between characters.
fn audit_text(name: &str) -> String {
    if js_length(name) <= AUDIT_NAME_LIMIT {
        return name.to_owned();
    }
    let mut cut = String::new();
    let mut length = 0;
    for character in name.chars() {
        if length + character.len_utf16() > AUDIT_NAME_LIMIT {
            break;
        }
        cut.push(character);
        length += character.len_utf16();
    }
    cut
}

/// `serverAuditName(id, name)`.
pub fn audit_name(id: &str, name: &str) -> Value {
    json!({ "id": id, "name": audit_text(name) })
}

/// `memberAuditName(member)`: the member's name, else the user name.
pub fn member_audit_name(member: &Value) -> Value {
    let id = member.get("id").and_then(Value::as_str).unwrap_or_default();
    let name = member.get("name").and_then(Value::as_str).map(|name| name.trim_matches(js_space)).filter(|name| !name.is_empty());
    let name = name.or_else(|| member.get("username").and_then(Value::as_str)).unwrap_or_default();
    audit_name(id, name)
}

fn is_name(value: Option<&Value>) -> bool {
    value.and_then(Value::as_object).is_some_and(|name| {
        name.get("id").is_some_and(is_identifier) && bounded(name.get("name"), AUDIT_NAME_LIMIT).is_some()
    })
}

fn copy_name(value: &Value) -> Value {
    json!({ "id": value.get("id"), "name": value.get("name") })
}

/// `decodeChange`: `Ok(None)` for a change of a kind this app does not know.
fn decode_change(value: Option<&Value>) -> Result<Option<Value>, ()> {
    let change = value.and_then(Value::as_object).ok_or(())?;
    let field = |name: &str| change.get(name);
    let member_role = |name: &str| field(name).and_then(Value::as_str).filter(|role| MEMBER_ROLES.contains(role));
    let level = |name: &str| field(name).and_then(Value::as_str).filter(|level| AGENT_ACCESS_LEVELS.contains(level));
    let kind = field("kind");
    let decoded = match kind.and_then(Value::as_str) {
        Some(kind @ "member-joined") if is_name(field("member")) => {
            member_role("role").map(|role| json!({ "kind": kind, "member": copy_name(&change["member"]), "role": role }))
        }
        Some(kind @ ("member-removed" | "terminal-opened" | "terminal-closed" | "dev-server-started" | "dev-server-restarted" | "project-scripts-saved")) if is_name(field("member")) => Some(json!({ "kind": kind, "member": copy_name(&change["member"]) })),
        Some(kind @ "member-role") if is_name(field("member")) => match (member_role("from"), member_role("to")) {
            (Some(from), Some(to)) => Some(json!({ "kind": kind, "member": copy_name(&change["member"]), "from": from, "to": to })),
            _ => None,
        },
        Some(kind @ ("role-created" | "role-deleted")) if is_name(field("role")) => Some(json!({ "kind": kind, "role": copy_name(&change["role"]) })),
        Some(kind @ "role-renamed") if field("roleId").is_some_and(is_identifier) => {
            match (bounded(field("from"), AUDIT_NAME_LIMIT), bounded(field("to"), AUDIT_NAME_LIMIT)) {
                (Some(from), Some(to)) => Some(json!({ "kind": kind, "roleId": change["roleId"], "from": from, "to": to })),
                _ => None,
            }
        }
        Some(kind @ "role-member") if is_name(field("role")) && is_name(field("member")) => field("added").and_then(Value::as_bool).map(|added| {
            json!({ "kind": kind, "role": copy_name(&change["role"]), "member": copy_name(&change["member"]), "added": added })
        }),
        Some(kind @ "agent-level") if (field("role") == Some(&Value::Null) || is_name(field("role"))) && is_name(field("agent")) => {
            match (level("from"), level("to")) {
                (Some(from), Some(to)) => {
                    let role = if field("role") == Some(&Value::Null) { Value::Null } else { copy_name(&change["role"]) };
                    Some(json!({ "kind": kind, "role": role, "agent": copy_name(&change["agent"]), "from": from, "to": to }))
                }
                _ => None,
            }
        }
        Some(
            "member-joined" | "member-removed" | "member-role" | "role-created" | "role-deleted" | "role-renamed" | "role-member"
            | "agent-level" | "terminal-opened" | "terminal-closed" | "dev-server-started" | "dev-server-restarted" | "project-scripts-saved",
        ) => None,
        Some(_) => return Ok(None),
        None => None,
    };
    decoded.map(Some).ok_or(())
}

/// `Date.parse(text)` (V8, local time for a text without a zone).
fn date_ms(text: &str) -> Option<i64> {
    codebot_workflows::jsdate::parse_local(text)
}

/// One entry of `decodeServerAuditLog`: `Ok(None)` for a change of an unknown kind; the error is the decoder's text.
fn decode_entry(entry: &Value) -> Result<Option<Value>, &'static str> {
    let invalid = "Invalid server audit log.";
    let fields = entry.as_object().ok_or(invalid)?;
    let at = bounded(fields.get("at"), AUDIT_TIME_LIMIT).filter(|at| date_ms(at).is_some()).ok_or(invalid)?;
    let actor = fields.get("actor").ok_or(invalid)?;
    if !fields.get("id").is_some_and(is_identifier) || (!actor.is_null() && !is_name(Some(actor))) {
        return Err(invalid);
    }
    let Some(change) = decode_change(fields.get("change")).map_err(|()| "Invalid server audit change.")? else { return Ok(None) };
    let actor = if actor.is_null() { Value::Null } else { copy_name(actor) };
    Ok(Some(json!({ "id": fields["id"], "at": at, "actor": actor, "change": change })))
}

/// `decodeServerAuditLog`.
pub fn decode_audit_log(value: &Value) -> Result<Value, String> {
    let message = "Invalid server audit log.";
    let fields = record(value).ok_or(message)?;
    let Some(Value::Array(entries)) = fields.get("entries") else { return Err(message.into()) };
    if entries.len() > SERVER_AUDIT_ENTRY_LIMIT {
        return Err(message.into());
    }
    let mut decoded = Vec::new();
    for entry in entries {
        decoded.extend(decode_entry(entry)?);
    }
    Ok(json!({ "entries": decoded }))
}

/// JavaScript truthiness of a field.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// `new Date(value).toISOString()`, or `None` for an invalid date.
fn iso_date(value: Option<&Value>) -> Option<String> {
    let ms = match value? {
        Value::String(text) => date_ms(text)?,
        Value::Number(number) => number.as_f64().filter(|number| number.abs() <= 8.64e15).map(|number| number.trunc() as i64)?,
        Value::Null => 0,
        Value::Bool(flag) => i64::from(*flag),
        _ => return None,
    };
    Some(codebot_workflows::schedule::to_iso(ms))
}

/// `memberAuditChanges(before, after)`: joined members and new roles, then removed members; never the owner. A member
/// who was not in `before` joined at `createdAt`.
pub fn member_audit_changes(before: &[Value], after: &[Value]) -> Vec<(Value, Option<String>)> {
    let id = |member: &Value| member.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
    let role = |member: &Value| member.get("role").cloned().unwrap_or(Value::Null);
    let owner = |member: &Value| member.get("role").and_then(Value::as_str) == Some("owner");
    let present = |members: &[Value]| {
        let mut present: Vec<(String, Value)> = Vec::new();
        for member in members.iter().filter(|member| !truthy(member.get("disabled"))) {
            match present.iter_mut().find(|(known, _)| *known == id(member)) {
                Some(entry) => entry.1 = member.clone(),
                None => present.push((id(member), member.clone())),
            }
        }
        present
    };
    let known: Vec<String> = before.iter().map(id).collect();
    let old = present(before);
    let next = present(after);
    let mut changes = Vec::new();
    for (member_id, member) in &next {
        if owner(member) {
            continue;
        }
        match old.iter().find(|(known, _)| known == member_id) {
            None => {
                let at = if known.contains(member_id) { None } else { iso_date(member.get("createdAt")) };
                changes.push((json!({ "kind": "member-joined", "member": member_audit_name(member), "role": role(member) }), at));
            }
            Some((_, previous)) if !owner(previous) && role(previous) != role(member) => changes.push((
                json!({ "kind": "member-role", "member": member_audit_name(member), "from": role(previous), "to": role(member) }),
                None,
            )),
            Some(_) => {}
        }
    }
    for (member_id, member) in &old {
        if !owner(member) && !next.iter().any(|(known, _)| known == member_id) {
            changes.push((json!({ "kind": "member-removed", "member": member_audit_name(member) }), None));
        }
    }
    changes
}

/// `ServerAuditNames`: the names of members and agents, else their ids.
pub struct AuditNames {
    members: Vec<(String, String)>,
    agents: Vec<(String, String)>,
}

impl AuditNames {
    /// `serverAuditNames(members, agents)`.
    pub fn new(members: &[Value], agents: &[Value]) -> Self {
        let pairs = |list: &[Value], name: &dyn Fn(&Value) -> String| -> Vec<(String, String)> {
            let mut pairs: Vec<(String, String)> = Vec::new();
            for item in list {
                let id = item.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                let text = name(item);
                match pairs.iter_mut().find(|(known, _)| *known == id) {
                    Some(pair) => pair.1 = text,
                    None => pairs.push((id, text)),
                }
            }
            pairs
        };
        Self {
            members: pairs(members, &|member| member_audit_name(member)["name"].as_str().unwrap_or_default().to_owned()),
            agents: pairs(agents, &|agent| agent.get("name").and_then(Value::as_str).unwrap_or_default().to_owned()),
        }
    }

    fn member(&self, id: &str) -> String {
        self.members.iter().find(|(known, _)| known == id).map_or_else(|| id.to_owned(), |(_, name)| name.clone())
    }

    fn agent(&self, id: &str) -> String {
        self.agents.iter().find(|(known, _)| known == id).map_or_else(|| id.to_owned(), |(_, name)| name.clone())
    }
}

/// `agentAccessAuditChanges(before, after, names)`: new and renamed roles, then role members, then levels, then
/// deleted roles.
pub fn access_audit_changes(before: &State, after: &State, names: &AuditNames) -> Vec<Value> {
    let role_name = |role: &Role| audit_name(&role.id, &role.name);
    let mut named = Vec::new();
    let mut members = Vec::new();
    let mut levels = Vec::new();
    let mut level_changes = |role: Value, from: &Map<String, Value>, to: &Map<String, Value>| {
        let mut agents = keys(from);
        for agent in keys(to) {
            if !agents.contains(&agent) {
                agents.push(agent);
            }
        }
        for agent in agents {
            let old = from.get(&agent).and_then(Value::as_str).unwrap_or("none");
            let new = to.get(&agent).and_then(Value::as_str).unwrap_or("none");
            if old != new {
                levels.push(json!({ "kind": "agent-level", "role": role, "agent": audit_name(&agent, &names.agent(&agent)), "from": old, "to": new }));
            }
        }
    };
    level_changes(Value::Null, &before.everyone, &after.everyone);
    let unique = |ids: &[String]| {
        let mut set: Vec<String> = Vec::new();
        for id in ids {
            if !set.contains(id) {
                set.push(id.clone());
            }
        }
        set
    };
    for role in &after.roles {
        let old = before.roles.iter().find(|known| known.id == role.id);
        match old {
            None => named.push(json!({ "kind": "role-created", "role": role_name(role) })),
            Some(old) if old.name != role.name => named.push(json!({
                "kind": "role-renamed", "roleId": role.id, "from": audit_text(&old.name), "to": audit_text(&role.name),
            })),
            Some(_) => {}
        }
        let old_members = unique(old.map(|old| old.member_ids.as_slice()).unwrap_or_default());
        let new_members = unique(&role.member_ids);
        for id in new_members.iter().filter(|id| !old_members.contains(id)) {
            members.push(json!({ "kind": "role-member", "role": role_name(role), "member": audit_name(id, &names.member(id)), "added": true }));
        }
        for id in old_members.iter().filter(|id| !new_members.contains(id)) {
            members.push(json!({ "kind": "role-member", "role": role_name(role), "member": audit_name(id, &names.member(id)), "added": false }));
        }
        let empty = Map::new();
        level_changes(role_name(role), old.map_or(&empty, |old| &old.agents), &role.agents);
    }
    let deleted = before
        .roles
        .iter()
        .filter(|role| !after.roles.iter().any(|known| known.id == role.id))
        .map(|role| json!({ "kind": "role-deleted", "role": role_name(role) }));
    let mut changes = named;
    changes.extend(members);
    changes.extend(levels);
    changes.extend(deleted);
    changes
}

/// The entries of each server, in file order.
type AuditServers = Vec<(String, Vec<Value>)>;

/// `ServerAuditStore`: up to 500 entries per server, newest first. Failures to read or write are logged, never
/// returned.
pub struct ServerAuditStore {
    path: PathBuf,
    servers: Mutex<Option<AuditServers>>,
    writes: Mutex<()>,
}

impl ServerAuditStore {
    pub fn new(folder: &Path) -> Self {
        Self { path: folder.join(SERVER_AUDIT_FILE), servers: Mutex::new(None), writes: Mutex::new(()) }
    }

    fn decode(parsed: &Value) -> Option<AuditServers> {
        let fields = record(parsed)?;
        if fields.get("version").and_then(Value::as_f64) != Some(1.0) {
            return None;
        }
        let servers = record(fields.get("servers")?)?;
        Some(
            servers
                .iter()
                .map(|(server_id, value)| {
                    let entries = value.as_array().map(|list| {
                        list.iter().take(SERVER_AUDIT_ENTRY_LIMIT).filter_map(|entry| decode_entry(entry).ok().flatten()).collect()
                    });
                    (server_id.clone(), entries.unwrap_or_default())
                })
                .collect(),
        )
    }

    fn with_servers<T>(&self, read: impl FnOnce(&mut Vec<(String, Vec<Value>)>) -> T) -> T {
        let mut slot = self.servers.lock().unwrap_or_else(PoisonError::into_inner);
        let servers = slot.get_or_insert_with(|| match files::read_text(&self.path) {
            Text::Missing => Vec::new(),
            Text::Failed(failure) => {
                tracing::warn!(target: "server-audit", error = %failure.message, "The server audit log did not load; it starts empty.");
                Vec::new()
            }
            Text::Read(text) => match parse(&text) {
                None => {
                    tracing::warn!(target: "server-audit", "The server audit log did not load; it starts empty.");
                    Vec::new()
                }
                Some(parsed) => Self::decode(&parsed).unwrap_or_else(|| {
                    tracing::warn!(target: "server-audit", "The server audit log did not decode; it starts empty.");
                    Vec::new()
                }),
            },
        });
        read(servers)
    }

    /// `read(serverId)` (blocking).
    pub fn read(&self, server_id: &str) -> Value {
        let entries = self.with_servers(|servers| servers.iter().find(|(id, _)| id == server_id).map(|(_, entries)| entries.clone()));
        json!({ "entries": entries.unwrap_or_default() })
    }

    /// `record(serverId, actor, changes)`: each change at `at` (else now), newest first (blocking).
    pub fn record(&self, server_id: &str, actor: &Value, changes: Vec<(Value, Option<String>)>) {
        if changes.is_empty() {
            return;
        }
        let now = codebot_workflows::schedule::to_iso(now_ms());
        let mut added: Vec<Value> = changes
            .into_iter()
            .map(|(change, at)| json!({ "id": uuid::Uuid::new_v4().to_string(), "at": at.unwrap_or_else(|| now.clone()), "actor": actor, "change": change }))
            .collect();
        added.reverse();
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let mut servers = self.with_servers(|servers| servers.clone());
        let existing = servers.iter().find(|(id, _)| id == server_id).map(|(_, entries)| entries.clone()).unwrap_or_default();
        let mut entries: Vec<Value> = added.into_iter().chain(existing).collect();
        let time = |entry: &Value| entry.get("at").and_then(Value::as_str).and_then(date_ms).unwrap_or(0);
        entries.sort_by_key(|entry| std::cmp::Reverse(time(entry)));
        entries.truncate(SERVER_AUDIT_ENTRY_LIMIT);
        match servers.iter_mut().find(|(id, _)| id == server_id) {
            Some(known) => known.1 = entries,
            None => servers.push((server_id.to_owned(), entries)),
        }
        let file: Map<String, Value> = servers.iter().map(|(id, entries)| (id.clone(), Value::Array(entries.clone()))).collect();
        match files::write_json_atomically(&self.path, &json!({ "version": 1, "servers": file })) {
            Ok(()) => self.with_servers(|kept| *kept = servers),
            Err(failure) => tracing::warn!(target: "server-audit", error = %failure.message, "The server audit log did not save."),
        }
    }

    /// `recordAgentAccess(serverId, actor, before, after, names)`.
    pub fn record_agent_access(&self, server_id: &str, actor: &Value, before: &State, after: &State, names: &AuditNames) {
        let changes = access_audit_changes(before, after, names).into_iter().map(|change| (change, None)).collect();
        self.record(server_id, actor, changes);
    }
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

impl HostAdmin {
    /// `localAccessServerId()`: the team's server id, else `error.team.agentAccessUnsupported`.
    async fn local_access_server_id(&self) -> Outcome<String> {
        self.services().host().team_server_id().await.filter(|id| !id.is_empty()).ok_or_else(|| Failure::text(texts::AGENT_ACCESS_UNSUPPORTED))
    }

    async fn local_agent_ids(&self) -> Outcome<Vec<String>> {
        let agents = self.services().agents().list_agents().await?;
        Ok(agents.iter().filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned)).collect())
    }

    /// `localOwner()`: the owner of the team, else none.
    async fn local_owner(&self) -> Value {
        let members = self.services().host().team_members().await;
        members.iter().find(|member| member.get("role").and_then(Value::as_str) == Some("owner")).map_or(Value::Null, member_audit_name)
    }

    /// `set` of the store with the audit of a saved change (the `audit` option of application-services.ts).
    pub async fn set_agent_access(
        &self,
        server_id: &str,
        change: Change,
        shown: Vec<String>,
        existing: Vec<String>,
        actor: Value,
    ) -> Result<State, SetFailure> {
        let access = Arc::clone(&self.access);
        let (id, visible, known) = (server_id.to_owned(), shown, existing.clone());
        let (before, saved) = blocking(move || Ok(access.set(&id, &change, &visible, &known)))
            .await
            .map_err(SetFailure::Failed)??;
        if saved.revision != before.revision {
            let services: &AppServices = self.services();
            let members = services.host().team_members().await;
            let agents = services.agents().list_agents().await.unwrap_or_default();
            let names = AuditNames::new(&members, &agents);
            let (audit, id) = (Arc::clone(&self.audit), server_id.to_owned());
            let (before, after) = (before.only_agents(&existing), saved.only_agents(&existing));
            let _ = blocking(move || {
                audit.record_agent_access(&id, &actor, &before, &after, &names);
                Ok(())
            })
            .await;
        }
        Ok(saved)
    }

    /// `getAgentAccess`, `setAgentAccess` and `getAuditLog`.
    pub(crate) async fn agent_access(
        &self,
        channel: &str,
        local: bool,
        servers: &dyn RemoteServers,
        server_id: &str,
        payload: Option<&Value>,
    ) -> Outcome<Value> {
        let (owner_id, owner_role) = LOCAL_OWNER;
        let unsupported = texts::AGENT_ACCESS_UNSUPPORTED;
        match channel {
            "host-admin:get-agent-access" => {
                if !local {
                    return remote::admin(servers, server_id, cap::AGENT_ACCESS, unsupported, route::AGENT_ACCESS_READ, json!({}), decode_snapshot)
                        .await;
                }
                let local_id = self.local_access_server_id().await?;
                let shown = self.local_agent_ids().await?;
                let access = Arc::clone(&self.access);
                let levels = blocking(move || Ok(access.levels(&local_id))).await?;
                Ok(snapshot(&levels, owner_id, owner_role, &shown))
            }
            "host-admin:set-agent-access" => {
                let change = parse_change(payload.unwrap_or(&Value::Null))?;
                if !local {
                    return remote::admin(servers, server_id, cap::AGENT_ACCESS, unsupported, route::AGENT_ACCESS_SET, change.wire(), decode_snapshot)
                        .await;
                }
                let local_id = self.local_access_server_id().await?;
                let shown = self.local_agent_ids().await?;
                let actor = self.local_owner().await;
                match self.set_agent_access(&local_id, change, shown.clone(), shown.clone(), actor).await {
                    Ok(_) => {}
                    Err(SetFailure::Stale) => return Err(Failure::text(texts::AGENT_ACCESS_STALE)),
                    Err(SetFailure::Failed(failure)) => return Err(failure),
                }
                let access = Arc::clone(&self.access);
                let levels = blocking(move || Ok(access.levels(&local_id))).await?;
                Ok(snapshot(&levels, owner_id, owner_role, &shown))
            }
            _ => {
                if !local {
                    let unsupported = texts::SERVER_AUDIT_UNSUPPORTED;
                    return remote::admin(servers, server_id, cap::SERVER_AUDIT, unsupported, route::SERVER_AUDIT_READ, json!({}), decode_audit_log)
                        .await;
                }
                let Some(local_id) = self.services().host().team_server_id().await.filter(|id| !id.is_empty()) else {
                    return Ok(json!({ "entries": [] }));
                };
                let audit = Arc::clone(&self.audit);
                blocking(move || Ok(audit.read(&local_id))).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(id: &str, name: &str, agents: Value, members: &[&str]) -> Value {
        json!({ "id": id, "name": name, "agents": agents, "memberIds": members })
    }

    #[test]
    fn changes_and_snapshots() {
        let change = parse_change(&json!({ "revision": 0, "everyone": { "a": "view" }, "roles": [role("r", " R ", json!({ "a": "manage" }), &["m", "m"])] })).unwrap();
        assert_eq!(change.roles[0].name, "R");
        assert_eq!(change.roles[0].member_ids, vec!["m".to_owned()]);
        assert!(parse_change(&json!({ "revision": 0, "everyone": {}, "roles": [], "x": 1 })).is_err());
        assert!(parse_change(&json!({ "revision": 0, "everyone": {}, "roles": [role("r", "A", json!({}), &[]), role("r", "B", json!({}), &[])] })).is_err());
        let state = Levels::Open(State { revision: 3, everyone: change.everyone.clone(), roles: change.roles.clone(), owners: None });
        assert_eq!(level(&state, "m", "member", "a"), "manage");
        assert_eq!(level(&state, "x", "member", "a"), "view");
        assert_eq!(level(&Levels::Closed, "x", "member", "a"), "none");
        let shown = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(
            snapshot(&state, "local-owner", "owner", &shown).to_string(),
            r#"{"revision":3,"mine":{"a":"manage","b":"manage"},"everyone":{"a":"view"},"roles":[{"id":"r","name":"R","agents":{"a":"manage"},"memberIds":["m"]}]}"#
        );
        assert_eq!(snapshot(&state, "x", "member", &shown).to_string(), r#"{"revision":3,"mine":{"a":"view"}}"#);
    }

    #[test]
    fn the_store_merges_and_refuses_old_revisions() {
        let folder = tempfile::tempdir().unwrap();
        let store = AgentAccessStore::new(folder.path());
        let change = parse_change(&json!({ "revision": 0, "everyone": { "a": "chat", "hidden": "view" }, "roles": [] })).unwrap();
        let shown = vec!["a".to_owned()];
        let (before, saved) = store.set("s", &change, &shown, &shown).unwrap();
        assert_eq!((before.revision, saved.revision), (0, 1));
        assert_eq!(Value::Object(saved.everyone.clone()).to_string(), r#"{"a":"chat"}"#);
        assert_eq!(store.set("s", &change, &shown, &shown), Err(SetFailure::Stale));
        let text = std::fs::read_to_string(folder.path().join(AGENT_ACCESS_FILE)).unwrap();
        assert_eq!(text, "{\"version\":1,\"servers\":{\"s\":{\"revision\":1,\"everyone\":{\"a\":\"chat\"},\"roles\":[]}}}\n");
        std::fs::write(folder.path().join(AGENT_ACCESS_FILE), "{").unwrap();
        assert_eq!(AgentAccessStore::new(folder.path()).levels("s"), Levels::Closed);
    }

    fn with_agent_of_a_member(folder: &Path) -> AgentAccessStore {
        let store = AgentAccessStore::new(folder);
        store.claim_agents("s", &["mine".to_owned()], "m").unwrap();
        store
    }

    fn roles(revision: i64) -> Change {
        parse_change(&json!({ "revision": revision, "everyone": { "a": "chat" }, "roles": [] })).unwrap()
    }

    #[test]
    fn a_damaged_file_keeps_the_owners_of_the_agents_and_the_next_save_too() {
        let whole = r#"{"version":1,"servers":{"s":{"revision":"x","everyone":{},"roles":[],"owners":{"mine":"m"}}}}"#;
        for damaged in ["{", "", whole] {
            let folder = tempfile::tempdir().unwrap();
            drop(with_agent_of_a_member(folder.path()));
            let file = folder.path().join(AGENT_ACCESS_FILE);
            std::fs::write(&file, damaged).unwrap();
            let store = AgentAccessStore::new(folder.path());
            assert_eq!(store.levels("s"), Levels::Closed);
            assert_eq!(store.owner("s", "mine"), AgentOwner::Member("m".into()));
            assert_eq!(store.owner("s", "a"), AgentOwner::Server);
            assert_eq!(store.claim_agents("s", &["new".to_owned()], "m"), Err(SetFailure::Stale));
            let shown = ["a".to_owned()];
            store.set("s", &roles(0), &shown, &shown).unwrap();
            assert_eq!(std::fs::read_to_string(copy_path(&file, ".damaged-0")).unwrap(), damaged);
            for store in [store, AgentAccessStore::new(folder.path())] {
                assert!(matches!(store.levels("s"), Levels::Open(_)));
                assert_eq!(store.owner("s", "mine"), AgentOwner::Member("m".into()));
            }
        }
    }

    #[test]
    fn one_damaged_owner_closes_only_that_agent_and_stays_in_the_file() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(AGENT_ACCESS_FILE);
        std::fs::write(&file, r#"{"version":1,"servers":{"s":{"revision":2,"everyone":{},"roles":[],"owners":{"mine":"m","lost":7}}}}"#).unwrap();
        let store = AgentAccessStore::new(folder.path());
        store.set("s", &roles(2), &["a".to_owned()], &["a".to_owned()]).unwrap();
        store.claim_agents("s", &["lost".to_owned()], "m").unwrap();
        for store in [store, AgentAccessStore::new(folder.path())] {
            assert!(matches!(store.levels("s"), Levels::Open(state) if state.revision == 3));
            assert_eq!(store.owner("s", "mine"), AgentOwner::Member("m".into()));
            assert_eq!(store.owner("s", "lost"), AgentOwner::Unknown);
            assert_eq!(store.owner("s", "a"), AgentOwner::Server);
        }
    }

    #[test]
    fn a_damaged_file_without_a_copy_names_no_owner_and_is_not_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(AGENT_ACCESS_FILE);
        std::fs::write(&file, "{").unwrap();
        let store = AgentAccessStore::new(folder.path());
        assert_eq!(store.owner("s", "a"), AgentOwner::Unknown);
        assert!(matches!(store.set("s", &roles(0), &["a".to_owned()], &["a".to_owned()]), Err(SetFailure::Failed(_))));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_read_again_and_never_replaced() {
        let folder = tempfile::tempdir().unwrap();
        drop(with_agent_of_a_member(folder.path()));
        let file = folder.path().join(AGENT_ACCESS_FILE);
        let away = folder.path().join("away");
        std::fs::rename(&file, &away).unwrap();
        std::fs::create_dir(&file).unwrap();
        let store = AgentAccessStore::new(folder.path());
        assert_eq!(store.levels("s"), Levels::Closed);
        assert_eq!(store.owner("s", "mine"), AgentOwner::Member("m".into()));
        assert!(matches!(store.set("s", &roles(0), &[], &[]), Err(SetFailure::Failed(_))));
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(&away, &file).unwrap();
        assert!(matches!(store.levels("s"), Levels::Open(_)));
        assert_eq!(store.owner("s", "mine"), AgentOwner::Member("m".into()));
    }

    #[test]
    fn a_save_without_a_list_of_agents_keeps_the_levels() {
        let folder = tempfile::tempdir().unwrap();
        let store = AgentAccessStore::new(folder.path());
        let shown = vec!["a".to_owned()];
        let first = parse_change(&json!({ "revision": 0, "everyone": { "a": "chat" }, "roles": [role("r", "Old", json!({ "a": "manage" }), &[])] })).unwrap();
        store.set("s", &first, &shown, &shown).unwrap();
        let renamed = parse_change(&json!({ "revision": 1, "everyone": {}, "roles": [role("r", "New", json!({}), &[])] })).unwrap();
        let (_, saved) = store.set("s", &renamed, &[], &[]).unwrap();
        assert_eq!(Value::Object(saved.everyone.clone()).to_string(), r#"{"a":"chat"}"#);
        assert_eq!(saved.roles[0].name, "New");
        assert_eq!(Value::Object(saved.roles[0].agents.clone()).to_string(), r#"{"a":"manage"}"#);
    }

    #[test]
    fn audit_changes_and_log() {
        let before = State { revision: 1, everyone: Map::new(), roles: vec![copy_role(&role("r", "Old", json!({}), &["m1"]))], owners: None };
        let after = State {
            revision: 2,
            everyone: json!({ "a": "view" }).as_object().cloned().unwrap(),
            roles: vec![copy_role(&role("r", "New", json!({ "a": "chat" }), &["m2"])), copy_role(&role("q", "Q", json!({}), &[]))],
            owners: None,
        };
        let names = AuditNames::new(&[json!({ "id": "m2", "name": " ", "username": "bob" })], &[json!({ "id": "a", "name": "Agent A" })]);
        let kinds: Vec<String> = access_audit_changes(&before, &after, &names).iter().map(|change| change["kind"].as_str().unwrap().to_owned()).collect();
        assert_eq!(kinds, ["role-renamed", "role-created", "role-member", "role-member", "agent-level", "agent-level"]);
        let folder = tempfile::tempdir().unwrap();
        let audit = ServerAuditStore::new(folder.path());
        audit.record_agent_access("s", &Value::Null, &before, &after, &names);
        let log = audit.read("s");
        assert_eq!(log["entries"].as_array().unwrap().len(), 6);
        assert_eq!(log["entries"][0]["change"]["kind"], "agent-level");
        assert_eq!(log["entries"][5]["change"]["kind"], "role-renamed");
        assert_eq!(decode_audit_log(&log).unwrap(), log);
        let unknown = json!({ "entries": [{ "id": "e", "at": "2026-01-01T00:00:00.000Z", "actor": null, "change": { "kind": "later" } }] });
        assert_eq!(decode_audit_log(&unknown).unwrap(), json!({ "entries": [] }));
        let bad = json!({ "entries": [{ "id": "e", "at": "nope", "actor": null, "change": { "kind": "later" } }] });
        assert_eq!(decode_audit_log(&bad).unwrap_err(), "Invalid server audit log.");
    }
}
