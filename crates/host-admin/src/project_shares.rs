//! Project sharing: the share file `codebot-project-shares-v1.json` (`src/main/project-share-store.ts`) and the rule
//! table that gives the level and the chat scope of a member on an agent (`effectiveAccess` of
//! `src/main/project-share-access.ts`; the table is `plans/019-project-sharing/01-design.md` section 3).
//!
//! The calls block: run them on a blocking thread, as the other stores of this crate.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use serde_json::{Map, Value, json};

use crate::files::{self, Text};
use crate::store::parse;

pub const PROJECT_SHARES_FILE: &str = "codebot-project-shares-v1.json";

/// `PROJECT_SHARE_LIMITS` and `PROJECT_LIMITS.agents`.
pub mod limits {
    pub const MEMBERS: usize = 200;
    pub const CHATS_PER_ENTRY: usize = 2000;
    pub const CHATS_PER_PROJECT: usize = 7000;
    pub const STARTED_PER_MEMBER: usize = 2000;
    pub const CHATS_PAGE: usize = 200;
    pub const AGENTS_PER_PROJECT: usize = 16;
    pub const IDENTIFIER: usize = 128;
    pub const CURSOR: usize = 512;
}

pub const ERR_NOT_FOUND: &str = "error.project.notFound";
pub const ERR_UNKNOWN_MEMBER: &str = "error.project.sharingUnknownMember";
pub const ERR_UNKNOWN_CHAT: &str = "error.project.sharingUnknownChat";
pub const ERR_MANAGE_NEEDS_ALL: &str = "error.project.sharingManageNeedsAllChats";
pub const ERR_NOT_SHARED: &str = "error.project.sharingNotShared";
pub const ERR_CHAT_LIMIT: &str = "error.project.sharingChatLimit";
pub const ERR_MEMBERS_LIMIT: &str = "error.project.sharingLimit";
pub const ERR_ENTRY_CHATS_LIMIT: &str = "error.project.sharingEntryChatLimit";
pub const ERR_PROJECT_CHATS_LIMIT: &str = "error.project.sharingProjectChatLimit";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    View,
    Chat,
    Manage,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::View => "view",
            Level::Chat => "chat",
            Level::Manage => "manage",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "view" => Level::View,
            "chat" => Level::Chat,
            "manage" => Level::Manage,
            _ => return None,
        })
    }
}

/// Which chats an entry opens. With `all` the two lists are empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chats {
    pub all: bool,
    pub main: Vec<String>,
    pub tasks: Vec<String>,
}

impl Chats {
    pub fn all() -> Self {
        Self { all: true, main: Vec::new(), tasks: Vec::new() }
    }

    pub fn picked(main: &[&str], tasks: &[&str]) -> Self {
        Self { all: false, main: main.iter().map(|id| (*id).to_owned()).collect(), tasks: tasks.iter().map(|id| (*id).to_owned()).collect() }
    }

    pub fn value(&self) -> Value {
        if self.all { json!({ "all": true }) } else { json!({ "all": false, "main": self.main, "tasks": self.tasks }) }
    }

    fn count(&self) -> usize {
        if self.all { 0 } else { self.main.len() + self.tasks.len() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub level: Level,
    pub chats: Chats,
}

impl Entry {
    pub fn value(&self) -> Value {
        json!({ "level": self.level.as_str(), "chats": self.chats.value() })
    }

    /// The wire shape of a member row: `{ memberId, level, chats }`.
    pub fn member_value(&self, member_id: &str) -> Value {
        json!({ "memberId": member_id, "level": self.level.as_str(), "chats": self.chats.value() })
    }
}

/// The chats that one person started in the project. `hidden` is a part of `tasks`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartedRecord {
    pub tasks: Vec<String>,
    pub hidden: Vec<String>,
}

/// A list of keyed rows that keeps the order of insertion (as a JavaScript object does).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rows<T>(pub Vec<(String, T)>);

impl<T> Default for Rows<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Rows<T> {
    pub fn get(&self, key: &str) -> Option<&T> {
        self.0.iter().find(|(id, _)| id == key).map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut T> {
        self.0.iter_mut().find(|(id, _)| id == key).map(|(_, value)| value)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn insert(&mut self, key: &str, value: T) {
        match self.get_mut(key) {
            Some(known) => *known = value,
            None => self.0.push((key.to_owned(), value)),
        }
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|(id, _)| id != key);
        self.0.len() != before
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &T)> {
        self.0.iter().map(|(key, value)| (key, value))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub everyone: Option<Entry>,
    pub members: Rows<Entry>,
    pub started: Rows<StartedRecord>,
    pub trusted_full_access: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerState {
    pub revision: u64,
    pub projects: Rows<Record>,
}

/// The entry that decides for a person: the own entry, else the Everyone entry. The two are never mixed.
pub fn deciding_entry<'a>(record: Option<&'a Record>, member_id: &str) -> Option<&'a Entry> {
    let record = record?;
    record.members.get(member_id).or(record.everyone.as_ref())
}

fn entry_value_of(value: &Value) -> Option<Entry> {
    let fields = value.as_object()?;
    let level = Level::parse(fields.get("level")?.as_str()?)?;
    let chats = fields.get("chats")?.as_object()?;
    match chats.get("all")? {
        Value::Bool(true) => Some(Entry { level, chats: Chats::all() }),
        Value::Bool(false) => {
            let main = identifier_list(chats.get("main")?, limits::AGENTS_PER_PROJECT)?;
            let tasks = identifier_list(chats.get("tasks")?, limits::CHATS_PER_ENTRY)?;
            Some(Entry { level, chats: Chats { all: false, main, tasks } })
        }
        _ => None,
    }
}

fn identifier_list(value: &Value, limit: usize) -> Option<Vec<String>> {
    let list = value.as_array()?;
    if list.len() > limit {
        return None;
    }
    list.iter().map(|id| id.as_str().filter(|id| is_identifier(id)).map(str::to_owned)).collect()
}

fn is_identifier(id: &str) -> bool {
    !id.is_empty() && id.encode_utf16().count() <= limits::IDENTIFIER
}

fn string_list(value: &Value, limit: usize) -> Option<Vec<String>> {
    let list = value.as_array()?;
    if list.len() > limit {
        return None;
    }
    list.iter().map(|id| id.as_str().map(str::to_owned)).collect()
}

fn decode_started(value: &Value) -> Option<Rows<StartedRecord>> {
    let mut started = Rows::default();
    for (member_id, row) in value.as_object()? {
        let row = row.as_object()?;
        let tasks = string_list(row.get("tasks")?, limits::STARTED_PER_MEMBER)?;
        let hidden = string_list(row.get("hidden")?, limits::STARTED_PER_MEMBER)?;
        started.insert(member_id, StartedRecord { tasks, hidden });
    }
    Some(started)
}

fn decode_record(value: &Value) -> Option<Record> {
    let fields = value.as_object()?;
    let members_value = fields.get("members")?.as_object()?;
    let everyone = match fields.get("everyone")? {
        Value::Null => None,
        other => Some(entry_value_of(other)?),
    };
    let mut members = Rows::default();
    for (member_id, entry) in members_value {
        members.insert(member_id, entry_value_of(entry)?);
    }
    let started = match fields.get("started") {
        None | Some(Value::Null) => Rows::default(),
        Some(started) => decode_started(started)?,
    };
    Some(Record { everyone, members, started, trusted_full_access: fields.get("trustedFullAccess") == Some(&Value::Bool(true)) })
}

fn decode_servers(parsed: &Value) -> Option<Vec<(String, ServerState)>> {
    let fields = parsed.as_object()?;
    if fields.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let mut servers: Vec<(String, ServerState)> = Vec::new();
    for (server_id, value) in fields.get("servers")?.as_object()? {
        let value = value.as_object()?;
        let revision = value.get("revision")?.as_f64()?;
        let mut projects = Rows::default();
        for (project_id, record) in value.get("projects")?.as_object()? {
            projects.insert(project_id, decode_record(record)?);
        }
        let state = ServerState { revision: if revision >= 0.0 && revision.fract() == 0.0 { revision as u64 } else { 0 }, projects };
        match servers.iter_mut().find(|(id, _)| id == server_id) {
            Some(known) => known.1 = state,
            None => servers.push((server_id.clone(), state)),
        }
    }
    Some(servers)
}

fn record_value(record: &Record) -> Value {
    let members: Map<String, Value> = record.members.iter().map(|(id, entry)| (id.clone(), entry.value())).collect();
    let started: Map<String, Value> = record
        .started
        .iter()
        .map(|(id, row)| (id.clone(), json!({ "tasks": row.tasks, "hidden": row.hidden })))
        .collect();
    json!({
        "everyone": record.everyone.as_ref().map_or(Value::Null, Entry::value),
        "members": members,
        "started": started,
        "trustedFullAccess": record.trusted_full_access,
    })
}

fn server_value(state: &ServerState) -> Value {
    let projects: Map<String, Value> = state.projects.iter().map(|(id, record)| (id.clone(), record_value(record))).collect();
    json!({ "revision": state.revision, "projects": projects })
}

/// What exists on the host. The store drops everything that is not in it.
#[derive(Clone, Debug, Default)]
pub struct World {
    /// The plain members (not owner, not admin) of the server.
    pub member_ids: HashSet<String>,
    /// Project id to the agents and the tasks (threads) of the project.
    pub projects: HashMap<String, WorldProject>,
}

#[derive(Clone, Debug, Default)]
pub struct WorldProject {
    pub agent_ids: HashSet<String>,
    pub task_ids: HashSet<String>,
}

/// `SetProjectSharingInput`.
#[derive(Clone, Debug, PartialEq)]
pub struct SetInput {
    pub project_id: String,
    pub revision: u64,
    pub everyone: Option<Entry>,
    pub members: Vec<(String, Entry)>,
    pub hidden_started: Option<Vec<(String, Vec<String>)>>,
    pub trust_full_access: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareFailure {
    Stale,
    /// The key of the refusal text (`error.project.*`).
    Refused(&'static str),
    Damaged,
    Write(String),
}

/// `projectShareLimitPassed(input)`: the key of the text of the limit that the save passes.
pub fn limit_passed(everyone: Option<&Entry>, members: &[(String, Entry)], hidden: Option<&[(String, Vec<String>)]>) -> Option<&'static str> {
    if members.len() > limits::MEMBERS {
        return Some(ERR_MEMBERS_LIMIT);
    }
    let counts: Vec<usize> = everyone.into_iter().chain(members.iter().map(|(_, entry)| entry)).map(|entry| entry.chats.count()).collect();
    if counts.iter().any(|count| *count > limits::CHATS_PER_ENTRY) {
        return Some(ERR_ENTRY_CHATS_LIMIT);
    }
    let hidden: usize = hidden.unwrap_or_default().iter().map(|(_, ids)| ids.len()).sum();
    (counts.iter().sum::<usize>() + hidden > limits::CHATS_PER_PROJECT).then_some(ERR_PROJECT_CHATS_LIMIT)
}

fn require_string(value: Option<&Value>, field: &str, limit: usize) -> Result<String, String> {
    match value.and_then(Value::as_str) {
        Some(text) if !text.trim().is_empty() => {
            if text.encode_utf16().count() > limit { Err(format!("{field} is too long.")) } else { Ok(text.to_owned()) }
        }
        _ => Err(format!("{field} is required.")),
    }
}

fn identifiers(value: Option<&Value>, field: &str, limit: usize) -> Result<Vec<String>, String> {
    let Some(list) = value.and_then(Value::as_array).filter(|list| list.len() <= limit) else {
        return Err(format!("Invalid {field}."));
    };
    list.iter().map(|id| require_string(Some(id), field, limits::IDENTIFIER)).collect()
}

fn require_unique(ids: &[String], field: &str) -> Result<(), String> {
    let unique: HashSet<&String> = ids.iter().collect();
    if unique.len() == ids.len() { Ok(()) } else { Err(format!("{field} must not name an id twice.")) }
}

fn share_chats(value: Option<&Value>) -> Result<Chats, Invalid> {
    let Some(fields) = value.and_then(Value::as_object) else { return Err("Invalid shared chats.".into()) };
    let Some(all) = fields.get("all").and_then(Value::as_bool) else { return Err("Invalid shared chats.".into()) };
    if all {
        return Ok(Chats::all());
    }
    let main = identifiers(fields.get("main"), "main", limits::AGENTS_PER_PROJECT)?;
    require_unique(&main, "main")?;
    Ok(Chats { all: false, main, tasks: identifiers(fields.get("tasks"), "tasks", limits::CHATS_PER_ENTRY)? })
}

fn share_entry(value: Option<&Value>) -> Result<Entry, Invalid> {
    let Some(fields) = value.and_then(Value::as_object) else { return Err("Invalid project share.".into()) };
    let Some(level) = fields.get("level").and_then(Value::as_str).and_then(Level::parse) else {
        return Err("Invalid project share.".into());
    };
    let chats = share_chats(fields.get("chats"))?;
    if level == Level::Manage && !chats.all {
        return Err(Invalid::Key(ERR_MANAGE_NEEDS_ALL));
    }
    Ok(Entry { level, chats })
}

/// `{limit}` in the text of a limit key.
pub fn key_limit(key: &str) -> Option<usize> {
    match key {
        ERR_MEMBERS_LIMIT => Some(limits::MEMBERS),
        ERR_ENTRY_CHATS_LIMIT => Some(limits::CHATS_PER_ENTRY),
        ERR_PROJECT_CHATS_LIMIT => Some(limits::CHATS_PER_PROJECT),
        _ => None,
    }
}

/// A refusal of an input: a plain message, or the key of a source text (with `{limit}` for a limit key).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invalid {
    Message(String),
    Key(&'static str),
}

impl From<String> for Invalid {
    fn from(message: String) -> Self {
        Invalid::Message(message)
    }
}

impl From<&str> for Invalid {
    fn from(message: &str) -> Self {
        Invalid::Message(message.to_owned())
    }
}

/// `parseSetProjectSharing(value)`: the refusals have the texts of the TypeScript parser.
pub fn parse_set_input(value: &Value) -> Result<SetInput, Invalid> {
    let Some(fields) = value.as_object() else { return Err("Invalid project sharing request.".into()) };
    let revision = match fields.get("revision").and_then(Value::as_f64) {
        Some(revision) if revision >= 0.0 && revision.fract() == 0.0 && revision <= 9_007_199_254_740_991.0 => revision as u64,
        _ => return Err("Invalid revision.".into()),
    };
    let trust_full_access = match fields.get("trustFullAccess") {
        None => None,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => return Err("trustFullAccess must be a boolean.".into()),
    };
    if fields.get("members").and_then(Value::as_array).is_some_and(|members| members.len() > limits::MEMBERS) {
        return Err(Invalid::Key(ERR_MEMBERS_LIMIT));
    }
    let project_id = require_string(fields.get("projectId"), "projectId", limits::IDENTIFIER)?;
    let everyone = match fields.get("everyone") {
        Some(Value::Null) => None,
        other => Some(share_entry(other)?),
    };
    let Some(member_rows) = fields.get("members").and_then(Value::as_array) else { return Err("Invalid project share.".into()) };
    let mut members = Vec::new();
    for row in member_rows {
        let Some(row_fields) = row.as_object() else { return Err("Invalid project share.".into()) };
        let member_id = require_string(row_fields.get("memberId"), "memberId", limits::IDENTIFIER)?;
        members.push((member_id, share_entry(Some(row))?));
    }
    require_unique(&members.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(), "members")?;
    let hidden_started = match fields.get("hiddenStarted") {
        None => None,
        Some(Value::Array(rows)) => {
            let mut parsed = Vec::new();
            for row in rows {
                let Some(row_fields) = row.as_object() else { return Err("Invalid hiddenStarted.".into()) };
                let member_id = require_string(row_fields.get("memberId"), "memberId", limits::IDENTIFIER)?;
                parsed.push((member_id, identifiers(row_fields.get("hidden"), "hidden", limits::STARTED_PER_MEMBER)?));
            }
            require_unique(&parsed.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(), "hiddenStarted")?;
            Some(parsed)
        }
        Some(_) => return Err("Invalid hiddenStarted.".into()),
    };
    if let Some(key) = limit_passed(everyone.as_ref(), &members, hidden_started.as_deref()) {
        return Err(Invalid::Key(key));
    }
    Ok(SetInput { project_id, revision, everyone, members, hidden_started, trust_full_access })
}

fn drop_unknown(record: &mut Record, member_ids: &HashSet<String>, agent_ids: &HashSet<String>, task_ids: &HashSet<String>) {
    let clean = |entry: &mut Entry| {
        if !entry.chats.all {
            entry.chats.main.retain(|id| agent_ids.contains(id));
            entry.chats.tasks.retain(|id| task_ids.contains(id));
        }
    };
    if let Some(everyone) = record.everyone.as_mut() {
        clean(everyone);
    }
    record.members.0.retain(|(member_id, _)| member_ids.contains(member_id));
    for (_, entry) in &mut record.members.0 {
        clean(entry);
    }
    let known: Vec<String> = record.started.iter().map(|(id, _)| id.clone()).collect();
    for member_id in known {
        let keep = member_ids.contains(&member_id) && deciding_entry(Some(record), &member_id).is_some();
        let Some(row) = record.started.get_mut(&member_id) else { continue };
        row.tasks.retain(|id| task_ids.contains(id));
        let tasks = row.tasks.clone();
        row.hidden.retain(|id| tasks.contains(id));
        if !keep || row.tasks.is_empty() {
            record.started.remove(&member_id);
        }
    }
}

fn pruned(state: &ServerState, world: &World) -> ServerState {
    let mut next = state.clone();
    let mut kept = Rows::default();
    for (project_id, mut record) in std::mem::take(&mut next.projects).0 {
        let Some(project) = world.projects.get(&project_id) else { continue };
        drop_unknown(&mut record, &world.member_ids, &project.agent_ids, &project.task_ids);
        let empty = record.everyone.is_none() && record.members.is_empty() && record.started.is_empty() && !record.trusted_full_access;
        if !empty {
            kept.insert(&project_id, record);
        }
    }
    next.projects = kept;
    next
}

/// The state of one server, or the file that could not be read.
#[derive(Clone, Debug)]
pub enum View {
    Damaged,
    State(Arc<ServerState>),
}

/// The record of one project, or the file that could not be read.
#[derive(Clone, Debug)]
pub enum RecordView {
    Damaged,
    Record(Record),
}

type Listener = Box<dyn Fn(&str, Option<&str>) + Send + Sync>;

struct Loaded {
    servers: Vec<(String, Arc<ServerState>)>,
    damaged: bool,
}

/// `ProjectShareStore`.
pub struct ProjectShareStore {
    path: PathBuf,
    loaded: RwLock<Option<Loaded>>,
    writes: Mutex<()>,
    listeners: Mutex<Vec<Listener>>,
    reads: std::sync::atomic::AtomicU64,
}

/// What a replacement gives: the next state, no change, or a stale revision.
enum Next {
    State(ServerState),
    Unchanged,
    Stale,
}

impl ProjectShareStore {
    pub fn new(folder: &Path) -> Self {
        Self { path: folder.join(PROJECT_SHARES_FILE), loaded: RwLock::new(None), writes: Mutex::new(()), listeners: Mutex::default(), reads: std::sync::atomic::AtomicU64::new(0) }
    }

    fn load(&self) -> Loaded {
        match files::read_text(&self.path) {
            Text::Missing => Loaded { servers: Vec::new(), damaged: false },
            Text::Failed(_) => {
                tracing::warn!(target: "project-sharing", "The project shares did not load; members are closed until they are saved.");
                Loaded { servers: Vec::new(), damaged: true }
            }
            Text::Read(text) => match parse(&text).and_then(|parsed| decode_servers(&parsed)) {
                Some(servers) => Loaded { servers: servers.into_iter().map(|(id, state)| (id, Arc::new(state))).collect(), damaged: false },
                None => {
                    tracing::warn!(target: "project-sharing", "The project shares did not decode; members are closed until they are saved.");
                    Loaded { servers: Vec::new(), damaged: true }
                }
            },
        }
    }

    /// How many times the state was read. A test counts the reads of one check instead of timing it.
    pub fn reads(&self) -> u64 {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn with_loaded<T>(&self, read: impl FnOnce(&Loaded) -> T) -> T {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(loaded) = self.loaded.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
            return read(loaded);
        }
        let mut slot = self.loaded.write().unwrap_or_else(PoisonError::into_inner);
        read(slot.get_or_insert_with(|| self.load()))
    }

    /// True when the file could not be read or decoded.
    pub fn damaged(&self) -> bool {
        self.with_loaded(|loaded| loaded.damaged)
    }

    /// The state of one server, or `Damaged`.
    pub fn view(&self, server_id: &str) -> View {
        self.with_loaded(|loaded| {
            if loaded.damaged {
                return View::Damaged;
            }
            let state = loaded.servers.iter().find(|(id, _)| id == server_id).map(|(_, state)| Arc::clone(state));
            View::State(state.unwrap_or_default())
        })
    }

    pub fn record(&self, server_id: &str, project_id: &str) -> RecordView {
        match self.view(server_id) {
            View::Damaged => RecordView::Damaged,
            View::State(state) => RecordView::Record(state.projects.get(project_id).cloned().unwrap_or_default()),
        }
    }

    /// The state of one server (empty when the file is damaged).
    pub fn get(&self, server_id: &str) -> ServerState {
        match self.view(server_id) {
            View::Damaged => ServerState::default(),
            View::State(state) => (*state).clone(),
        }
    }

    /// `subscribe(listener)`: called after each saved change with the server and the project (`None`: no one project).
    pub fn subscribe(&self, listener: Listener) {
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner).push(listener);
    }

    /// `#replace`: one write at a time. `world` prunes the saved state. Gives the saved state.
    fn replace(
        &self,
        server_id: &str,
        project_id: Option<&str>,
        world: Option<&World>,
        next: impl FnOnce(&ServerState) -> Next,
    ) -> Result<ServerState, ShareFailure> {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let (current, servers, was_damaged) = self.with_loaded(|loaded| {
            let servers = if loaded.damaged { Vec::new() } else { loaded.servers.clone() };
            let current = servers.iter().find(|(id, _)| id == server_id).map(|(_, state)| (**state).clone()).unwrap_or_default();
            (current, servers, loaded.damaged)
        });
        let replacement = match next(&current) {
            Next::Stale => return Err(ShareFailure::Stale),
            Next::Unchanged => return Ok(current),
            Next::State(state) => state,
        };
        let saved = world.map_or_else(|| replacement.clone(), |world| pruned(&replacement, world));
        let mut servers = servers;
        let shared = Arc::new(saved.clone());
        match servers.iter_mut().find(|(id, _)| id == server_id) {
            Some(known) => known.1 = shared,
            None => servers.push((server_id.to_owned(), shared)),
        }
        if was_damaged {
            self.keep_damaged_copy()?;
        }
        let file: Map<String, Value> = servers.iter().map(|(id, state)| (id.clone(), server_value(state))).collect();
        files::write_json_atomically(&self.path, &json!({ "version": 1, "servers": file })).map_err(|failure| ShareFailure::Write(failure.message))?;
        *self.loaded.write().unwrap_or_else(PoisonError::into_inner) = Some(Loaded { servers, damaged: false });
        for listener in self.listeners.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            listener(server_id, project_id);
        }
        Ok(saved)
    }

    /// Copies the damaged file next to it before the first save, so the shares of all servers stay on the disk.
    fn keep_damaged_copy(&self) -> Result<(), ShareFailure> {
        if !self.path.exists() {
            return Ok(());
        }
        let name = self.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        for number in 0..1000 {
            let copy = self.path.with_file_name(format!("{name}.damaged-{number}"));
            if !copy.exists() {
                return std::fs::copy(&self.path, &copy).map(|_| ()).map_err(|failure| ShareFailure::Write(failure.to_string()));
            }
        }
        Ok(())
    }

    /// `set`: saves the whole list of a project. `trusted` is the stored trust confirmation after the save.
    pub fn set(&self, server_id: &str, input: &SetInput, world: &World, trusted: bool) -> Result<ServerState, ShareFailure> {
        if let Some(key) = limit_passed(input.everyone.as_ref(), &input.members, input.hidden_started.as_deref()) {
            return Err(ShareFailure::Refused(key));
        }
        let Some(project) = world.projects.get(&input.project_id) else { return Err(ShareFailure::Refused(ERR_NOT_FOUND)) };
        let mut members: Rows<Entry> = Rows::default();
        for (member_id, entry) in &input.members {
            if !world.member_ids.contains(member_id) || members.contains(member_id) {
                return Err(ShareFailure::Refused(ERR_UNKNOWN_MEMBER));
            }
            members.insert(member_id, entry.clone());
        }
        for entry in input.everyone.iter().chain(members.iter().map(|(_, entry)| entry)) {
            if entry.level == Level::Manage && !entry.chats.all {
                return Err(ShareFailure::Refused(ERR_MANAGE_NEEDS_ALL));
            }
            if !entry.chats.all
                && (!entry.chats.main.iter().all(|id| project.agent_ids.contains(id)) || !entry.chats.tasks.iter().all(|id| project.task_ids.contains(id)))
            {
                return Err(ShareFailure::Refused(ERR_UNKNOWN_CHAT));
            }
        }
        self.replace(server_id, Some(&input.project_id), Some(world), |current| {
            if input.revision != current.revision {
                return Next::Stale;
            }
            let mut record = Record {
                everyone: input.everyone.clone(),
                members,
                started: current.projects.get(&input.project_id).map(|before| before.started.clone()).unwrap_or_default(),
                trusted_full_access: trusted,
            };
            for (member_id, hidden) in input.hidden_started.iter().flatten() {
                if let Some(row) = record.started.get_mut(member_id) {
                    row.hidden = hidden.iter().filter(|id| row.tasks.contains(id)).cloned().collect();
                }
            }
            let mut next = current.clone();
            next.revision += 1;
            next.projects.insert(&input.project_id, record);
            Next::State(next)
        })
    }

    /// `leave`: removes the own entry of a member. The Everyone entry stays.
    pub fn leave(&self, server_id: &str, project_id: &str, member_id: &str, world: &World) -> Result<ServerState, ShareFailure> {
        match self.record(server_id, project_id) {
            RecordView::Damaged => return Err(ShareFailure::Refused(ERR_NOT_SHARED)),
            RecordView::Record(record) if !record.members.contains(member_id) => return Err(ShareFailure::Refused(ERR_NOT_SHARED)),
            RecordView::Record(_) => {}
        }
        self.replace(server_id, Some(project_id), Some(world), |current| {
            let Some(mut record) = current.projects.get(project_id).cloned().filter(|record| record.members.contains(member_id)) else {
                return Next::Stale;
            };
            record.members.remove(member_id);
            let mut next = current.clone();
            next.revision += 1;
            next.projects.insert(project_id, record);
            Next::State(next)
        })
    }

    /// `addStarted`: records a chat that these people started. It never makes or changes an entry and keeps the
    /// revision. A person with no deciding entry, or with an entry for all chats, gets no record.
    pub fn add_started(&self, server_id: &str, project_id: &str, member_ids: &[String], task_id: &str) -> Result<(), ShareFailure> {
        if self.damaged() {
            return Err(ShareFailure::Damaged);
        }
        let current = self.get(server_id);
        let before = current.projects.get(project_id);
        let targets: Vec<&String> = member_ids
            .iter()
            .filter(|member_id| deciding_entry(before, member_id).is_some_and(|entry| !entry.chats.all))
            .collect();
        for member_id in &targets {
            if let Some(row) = before.and_then(|record| record.started.get(member_id))
                && !row.tasks.iter().any(|id| id == task_id)
                && row.tasks.len() >= limits::STARTED_PER_MEMBER
            {
                return Err(ShareFailure::Refused(ERR_CHAT_LIMIT));
            }
        }
        if targets.is_empty() {
            return Ok(());
        }
        self.replace(server_id, Some(project_id), None, |state| {
            let Some(mut record) = state.projects.get(project_id).cloned() else { return Next::Unchanged };
            for member_id in &targets {
                let mut row = record.started.get(member_id).cloned().unwrap_or_default();
                if !row.tasks.iter().any(|id| id == task_id) {
                    row.tasks.push(task_id.to_owned());
                }
                record.started.insert(member_id, row);
            }
            let mut next = state.clone();
            next.projects.insert(project_id, record);
            Next::State(next)
        })
        .map(|_| ())
    }

    /// `prune`: drops what no longer exists. The revision does not change.
    pub fn prune(&self, server_id: &str, world: &World) -> Result<(), ShareFailure> {
        if self.damaged() {
            return Ok(());
        }
        self.replace(server_id, None, None, |state| {
            let next = pruned(state, world);
            if next == *state { Next::Unchanged } else { Next::State(next) }
        })
        .map(|_| ())
    }

    /// `removeMember`: the entries and the started record of a removed member.
    pub fn remove_member(&self, server_id: &str, member_id: &str) -> Result<(), ShareFailure> {
        if self.damaged() {
            return Ok(());
        }
        self.replace(server_id, None, None, |state| {
            let mut next = state.clone();
            let mut changed = false;
            for (_, record) in &mut next.projects.0 {
                changed |= record.members.remove(member_id);
                changed |= record.started.remove(member_id);
            }
            if changed { Next::State(next) } else { Next::Unchanged }
        })
        .map(|_| ())
    }

    /// `removeProject`.
    pub fn remove_project(&self, server_id: &str, project_id: &str) -> Result<(), ShareFailure> {
        if self.damaged() {
            return Ok(());
        }
        self.replace(server_id, Some(project_id), None, |state| {
            let mut next = state.clone();
            if next.projects.remove(project_id) { Next::State(next) } else { Next::Unchanged }
        })
        .map(|_| ())
    }
}

// ------------------------------------------------------------------------------------------------ the rule table

/// Which chats of one agent a member reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    None,
    Full,
    Scoped { main: bool, tasks: HashSet<String> },
}

/// The chat that a read asks for.
pub enum Chat<'a> {
    Main,
    Task(&'a str),
}

impl Scope {
    pub fn can_read(&self, chat: &Chat<'_>) -> bool {
        match (self, chat) {
            (Scope::Full, _) => true,
            (Scope::None, _) => false,
            (Scope::Scoped { main, .. }, Chat::Main) => *main,
            (Scope::Scoped { tasks, .. }, Chat::Task(id)) => tasks.contains(*id),
        }
    }

    pub fn is_scoped(&self) -> bool {
        matches!(self, Scope::Scoped { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effective {
    /// `none`, `view`, `chat` or `manage`.
    pub level: &'static str,
    pub scope: Scope,
    /// The row of the rule table that decided.
    pub rule: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry<'a> {
    pub owner_id: Option<&'a str>,
    pub archived: bool,
}

/// `agentId -> projectId` and `projectId -> { ownerId, archived }`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectIndex {
    by_agent: HashMap<String, String>,
    projects: HashMap<String, (Option<String>, bool)>,
}

impl ProjectIndex {
    pub fn new(
        projects: impl IntoIterator<Item = (String, Option<String>, bool, Vec<String>)>,
    ) -> Self {
        let mut index = Self::default();
        for (id, owner_id, archived, agent_ids) in projects {
            for agent_id in agent_ids {
                index.by_agent.insert(agent_id, id.clone());
            }
            index.projects.insert(id, (owner_id, archived));
        }
        index
    }

    pub fn project_of_agent(&self, agent_id: &str) -> Option<&str> {
        self.by_agent.get(agent_id).map(String::as_str)
    }

    pub fn project(&self, project_id: &str) -> Option<IndexEntry<'_>> {
        self.projects.get(project_id).map(|(owner_id, archived)| IndexEntry { owner_id: owner_id.as_deref(), archived: *archived })
    }
}

pub struct EffectiveInput<'a> {
    /// `None`: the member is not in the member list, or is disabled.
    pub member: Option<(&'a str, &'a str)>,
    pub agent_id: &'a str,
    /// `None`: the host has no project index yet.
    pub index: Option<&'a ProjectIndex>,
    pub shares: &'a View,
    /// The answer of the agent access store. Read only when a row needs it.
    pub agent_access: &'a dyn Fn() -> &'static str,
    /// The client sent `project-sharing-v1`.
    pub capability: bool,
}

fn from_agent_access(level: &'static str, rule: u8) -> Effective {
    Effective { level, scope: if level == "none" { Scope::None } else { Scope::Full }, rule }
}

/// The one place that decides the level and the chat scope of a member on an agent. The first row that matches decides.
pub fn effective_access(input: &EffectiveInput<'_>) -> Effective {
    let closed = |rule| Effective { level: "none", scope: Scope::None, rule };
    let Some((member_id, role)) = input.member else { return closed(1) };
    if role != "member" {
        return Effective { level: "manage", scope: Scope::Full, rule: 2 };
    }
    let Some(index) = input.index else { return closed(3) };
    let project_id = index.project_of_agent(input.agent_id);
    let Some((project_id, project)) = project_id.and_then(|id| index.project(id).map(|project| (id, project))) else {
        return from_agent_access((input.agent_access)(), 4);
    };
    if project.owner_id == Some(member_id) {
        return Effective { level: "manage", scope: Scope::Full, rule: 5 };
    }
    let View::State(state) = input.shares else { return closed(6) };
    let record = state.projects.get(project_id);
    let Some(entry) = deciding_entry(record, member_id) else { return from_agent_access((input.agent_access)(), 7) };
    if project.archived {
        return closed(8);
    }
    if entry.chats.all {
        return Effective { level: entry.level.as_str(), scope: Scope::Full, rule: 9 };
    }
    if !input.capability {
        return closed(10);
    }
    let mut tasks: HashSet<String> = entry.chats.tasks.iter().cloned().collect();
    if let Some(started) = record.and_then(|record| record.started.get(member_id)) {
        tasks.extend(started.tasks.iter().filter(|id| !started.hidden.contains(id)).cloned());
    }
    Effective { level: entry.level.as_str(), scope: Scope::Scoped { main: entry.chats.main.iter().any(|id| id == input.agent_id), tasks }, rule: 11 }
}

/// The access of a member to a project, from the share file. `None` for the level: the member has no share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectAccess {
    pub level: Option<ProjectLevel>,
    /// The member reads all chats of the project's agents.
    pub all_chats: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProjectLevel {
    View,
    Chat,
    Manage,
    Owner,
}

impl ProjectLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            ProjectLevel::View => "view",
            ProjectLevel::Chat => "chat",
            ProjectLevel::Manage => "manage",
            ProjectLevel::Owner => "owner",
        }
    }
}

/// `projectAccess(member, project, projectId, shares, capability)`.
pub fn project_access(
    member: (&str, &str),
    project: IndexEntry<'_>,
    project_id: &str,
    shares: &View,
    capability: bool,
) -> ProjectAccess {
    let (member_id, role) = member;
    if role != "member" || project.owner_id == Some(member_id) {
        return ProjectAccess { level: Some(ProjectLevel::Owner), all_chats: true };
    }
    let View::State(state) = shares else { return ProjectAccess { level: None, all_chats: true } };
    if project.archived {
        return ProjectAccess { level: None, all_chats: true };
    }
    let Some(entry) = deciding_entry(state.projects.get(project_id), member_id) else {
        return ProjectAccess { level: None, all_chats: true };
    };
    if !entry.chats.all && !capability {
        return ProjectAccess { level: None, all_chats: false };
    }
    let level = match entry.level {
        Level::View => ProjectLevel::View,
        Level::Chat => ProjectLevel::Chat,
        Level::Manage => ProjectLevel::Manage,
    };
    ProjectAccess { level: Some(level), all_chats: entry.chats.all }
}

/// `satisfies(access, need)`.
pub fn satisfies(access: ProjectAccess, need: ProjectLevel) -> bool {
    access.level.is_some_and(|level| level >= need)
}
