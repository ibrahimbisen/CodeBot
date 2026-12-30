//! `ProjectService` (src/backend/projects/project-service.ts) with the TypeScript project rules (the default of the
//! Electron app: `CODEBOT_RUST_WORKFLOWS` is off there). One instance holds the projects of the app in memory, as the
//! TypeScript service does, and is used under one lock: calls run one after the other.
//!
//! Events go to [`ProjectService::take_events`] as renderer events (`projects:changed`, `projects:chats-changed`,
//! `projects:activity-changed`, with `serverId: "local"`, as `forwardProjectEvent` sends them).
use super::instructions;
use super::provider_use::ProviderUseStore;
use super::queries::{ChatRow, ProjectChatQueries, search_excerpt};
use super::store::{ChatChange, ProjectStore};
use crate::agents::{AgentNotice, ProjectAgents};
use crate::contracts::{
    DEFAULT_PROJECT_ACCESS_LEVEL, folder_inside, inside_project_folders, project_agent_workspace, project_folders,
    project_limits, provider_name, strings,
};
use crate::db::Database;
use crate::fail::{Failure, Outcome};
use crate::js;
use crate::text::{text, text_with};
use codebot_workflows::project_service::{Checked, DiskFolders, ProjectRules};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

pub const LOCAL_SERVER_ID: &str = "local";
const DEFAULT_PAGE: usize = 50;

const WATCHED_EVENTS: &[&str] = &[
    "agent-tasks-changed",
    "thread-turn-completed",
    "prompt",
    "agent-input-resolved",
    "approval",
    "browser-takeover-requested",
    "browser-takeover-resolved",
    "agents-changed",
];

#[derive(Debug, Clone)]
struct OpenChat {
    agent_id: String,
    thread_id: String,
    state: String,
}

/// What other services read without the service lock (the context sources of `project-context.ts`): the projects in
/// the order of the service's map and the provider settings of each project.
pub struct SharedProjects {
    projects: Vec<Value>,
    pub(crate) provider_use: ProviderUseStore,
}

impl SharedProjects {
    fn provider_use_of(&self, project_id: &str) -> Option<&Value> {
        self.provider_use.get(project_id)
    }

    fn active_project_of(&self, agent_id: &str) -> Option<&Value> {
        self.projects.iter().find(|p| p["archivedAt"].is_null() && has_agent(p, agent_id))
    }

    /// `#contextOf(agentId)`.
    pub fn context_of(&self, agent_id: &str) -> Option<Value> {
        let project = self.projects.iter().find(|p| has_agent(p, agent_id))?;
        Some(json!({
            "projectId": project["id"],
            "projectName": project["name"],
            "mainFolder": project["mainFolder"],
            "workspace": project_agent_workspace(project, agent_id),
            "folders": project_folders(project),
            "accessLevel": project["accessLevel"],
            "replyRule": project["replyRule"],
            "instructions": project["instructions"],
        }))
    }

    /// `#providerBlock(agentId, provider, accountId)`: the refusal text, if the project turns the provider or the
    /// account off. `globally_on` is `agents.providerGloballyOn(provider)`.
    pub fn provider_block(&self, agent_id: &str, provider: &str, account_id: Option<&str>, globally_on: bool) -> Option<String> {
        if provider == "acp" {
            return None;
        }
        let project = self.active_project_of(agent_id)?;
        let use_ = self.provider_use_of(project["id"].as_str().unwrap_or_default())?;
        let name = project["name"].as_str().unwrap_or_default();
        let names = [("provider", provider_name(provider)), ("project", name)];
        if !provider_on(Some(use_), provider, globally_on) {
            return Some(text_with("error.project.providerOff", &names));
        }
        if !account_on(Some(use_), provider, account_id) {
            return Some(text_with("error.project.accountOff", &names));
        }
        None
    }

    /// `forcesOn(agentId, provider)`.
    pub fn forces_on(&self, agent_id: &str, provider: &str) -> bool {
        self.active_project_of(agent_id).is_some_and(|project| {
            self.provider_use_of(project["id"].as_str().unwrap_or_default())
                .is_some_and(|use_| use_["providers"][provider] == "on")
        })
    }

    /// `accountOn(agentId, provider, accountId)`.
    pub fn account_on(&self, agent_id: &str, provider: &str, account_id: Option<&str>) -> bool {
        match self.active_project_of(agent_id) {
            None => true,
            Some(project) => account_on(self.provider_use_of(project["id"].as_str().unwrap_or_default()), provider, account_id),
        }
    }
}

/// `projectProviderOn`.
fn provider_on(use_: Option<&Value>, provider: &str, globally_on: bool) -> bool {
    match use_.and_then(|u| u["providers"].get(provider)) {
        None => globally_on,
        Some(choice) => choice == "on",
    }
}

/// `projectAccountOn`.
fn account_on(use_: Option<&Value>, provider: &str, account_id: Option<&str>) -> bool {
    let account = account_id.unwrap_or(crate::contracts::DEFAULT_PROVIDER_ACCOUNT_ID);
    !use_
        .and_then(|u| u["offAccounts"].get(provider))
        .and_then(Value::as_array)
        .is_some_and(|off| off.iter().any(|id| id == account))
}

/// `projectProvidersOn(projects)`.
fn providers_on(projects: &[Value]) -> BTreeSet<String> {
    projects
        .iter()
        .filter(|p| p["archivedAt"].is_null())
        .flat_map(|p| {
            p.get("providerUse")
                .and_then(|u| u["providers"].as_object())
                .into_iter()
                .flatten()
                .filter(|(provider, choice)| *choice == "on" && crate::contracts::AGENT_PROVIDERS.contains(&provider.as_str()))
                .map(|(provider, _)| provider.clone())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn has_agent(project: &Value, agent_id: &str) -> bool {
    project["agentIds"].as_array().is_some_and(|ids| ids.iter().any(|id| id == agent_id))
}

/// `scaffoldFolders(folders)`: copies the project template into each folder, in the background (`Effect.runFork`).
fn scaffold_folders(folders: Vec<String>) {
    for folder in folders {
        std::thread::spawn(move || {
            if let Err(error) = codebot_workflows::scaffold::copy_template(
                std::path::Path::new(&folder),
                codebot_workflows::scaffold::Target::Project,
            ) {
                tracing::warn!(%error, folder, "The project template could not be copied.");
            }
        });
    }
}

fn id_of(value: &Value) -> &str {
    value["id"].as_str().unwrap_or_default()
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn access_for(level: &str) -> &'static str {
    if level == "open" { "full" } else { "workspace" }
}

/// `withoutWorkspace`.
fn without_workspace(project: &Value, agent_id: &str) -> Value {
    Value::Object(
        project["agentWorkspaces"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(id, _)| id.as_str() != agent_id)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

/// `runtimeOf(agent)`.
fn runtime_of(agent: &Value) -> Value {
    let mut runtime = json!({
        "provider": agent["provider"],
        "model": agent["model"],
        "reasoningEffort": agent["reasoningEffort"],
    });
    if let Some(account) = agent.get("providerAccountId") {
        runtime["providerAccountId"] = account.clone();
    }
    runtime
}

/// A whole number as JSON (`count` and offsets read from SQLite as numbers).
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 { json!(value as i64) } else { json!(value) }
}

fn change(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

/// `fail(key)`.
fn refuse<T>(key: &str) -> Outcome<T> {
    Err(Failure::text(text(key)))
}

fn limit_failure(key: &str, limit: usize) -> Failure {
    Failure::text(text_with(key, &[("limit", &limit.to_string())]))
}

/// The input of `#addAgent`: name, role, instructions, runtime.
struct AgentInput {
    name: String,
    role: String,
    instructions: Option<String>,
    runtime: Value,
}

impl AgentInput {
    fn from_json(value: &Value) -> Self {
        Self {
            name: str_of(value, "name").to_owned(),
            role: str_of(value, "role").to_owned(),
            instructions: value.get("instructions").and_then(Value::as_str).map(str::to_owned),
            runtime: value.get("runtime").cloned().unwrap_or(Value::Null),
        }
    }
}

pub struct ProjectService {
    store: ProjectStore,
    queries: ProjectChatQueries,
    agents: Arc<dyn ProjectAgents>,
    user_data: PathBuf,
    shared: Arc<RwLock<SharedProjects>>,
    projects: Vec<Value>,
    open: Vec<(String, OpenChat)>,
    unseen: Vec<(String, (String, String))>,
    last_chats: HashMap<String, String>,
    last_activity: String,
    attention: HashSet<String>,
    settling: Vec<String>,
    started: bool,
    reconciled_with_agents: bool,
    events: Vec<(&'static str, Value)>,
}

impl ProjectService {
    /// `new ProjectService(...)`: the projects of the store, in the store's order.
    pub fn new(db: Database, agents: Arc<dyn ProjectAgents>, shared: Arc<RwLock<SharedProjects>>) -> Outcome<Self> {
        let user_data = db.user_data().clone();
        let store = ProjectStore::new(db.clone());
        let projects = store.list()?;
        let service = Self {
            store,
            queries: ProjectChatQueries::new(db),
            agents,
            user_data,
            shared,
            projects,
            open: Vec::new(),
            unseen: Vec::new(),
            last_chats: HashMap::new(),
            last_activity: "[]".to_owned(),
            attention: HashSet::new(),
            settling: Vec::new(),
            started: false,
            reconciled_with_agents: false,
            events: Vec::new(),
        };
        service.publish();
        Ok(service)
    }

    pub fn shared_state(user_data: &std::path::Path) -> Arc<RwLock<SharedProjects>> {
        Arc::new(RwLock::new(SharedProjects { projects: Vec::new(), provider_use: ProviderUseStore::load(user_data) }))
    }

    fn publish(&self) {
        self.shared.write().unwrap_or_else(PoisonError::into_inner).projects = self.projects.clone();
    }

    fn provider_use_of(&self, project_id: &str) -> Option<Value> {
        self.shared.read().unwrap_or_else(PoisonError::into_inner).provider_use_of(project_id).cloned()
    }

    fn set_project(&mut self, project: Value) {
        match self.projects.iter_mut().find(|p| id_of(p) == id_of(&project)) {
            Some(slot) => *slot = project,
            None => self.projects.push(project),
        }
        self.publish();
    }

    fn remove_project(&mut self, project_id: &str) {
        self.projects.retain(|p| id_of(p) != project_id);
        self.publish();
    }

    fn project(&self, project_id: &str) -> Option<&Value> {
        self.projects.iter().find(|p| id_of(p) == project_id)
    }

    /// The renderer events of the calls since the last take, in order.
    pub fn take_events(&mut self) -> Vec<(&'static str, Value)> {
        std::mem::take(&mut self.events)
    }

    fn with_provider_use(&self, project: &Value) -> Value {
        match self.provider_use_of(id_of(project)) {
            Some(use_) => {
                let mut out = project.clone();
                out["providerUse"] = use_;
                out
            }
            None => project.clone(),
        }
    }

    // ---- agent events ----

    /// Handles the agent events queued by the host since the last call (the listeners of `agents.on`).
    fn drain_notices(&mut self) {
        let notices = self.agents.take_notices();
        if !self.started {
            return;
        }
        for notice in notices {
            match notice {
                AgentNotice::Event(event) => self.handle_event(&event),
                AgentNotice::TaskRead { agent_id, task_id, unread_count } => {
                    self.handle_read(&agent_id, &task_id, unread_count);
                }
            }
        }
    }

    /// The agent events that came outside a call, and the settles that wait (`setImmediate`).
    pub fn wake(&mut self) {
        self.drain_notices();
        self.run_settles();
    }

    /// True when a `#settle` waits for the end of the call.
    pub fn has_settles(&self) -> bool {
        !self.settling.is_empty()
    }

    /// `#settle` runs after the call that asked for it (`setImmediate`).
    pub fn run_settles(&mut self) {
        while !self.settling.is_empty() {
            let agent_id = self.settling.remove(0);
            if !self.started {
                continue;
            }
            let outcome = (|| -> Outcome<()> {
                self.attention = self.agents.attention_thread_ids();
                let tasks = self.agents.list_tasks(&agent_id);
                self.tasks_changed(&agent_id, &tasks)
            })();
            if let Err(error) = outcome {
                tracing::warn!(message = %error.message, "Could not settle the project chats of an agent.");
            }
            self.drain_notices();
        }
    }

    fn handle_event(&mut self, event: &Value) {
        let kind = str_of(event, "type");
        if !WATCHED_EVENTS.contains(&kind) {
            return;
        }
        let outcome = (|| -> Outcome<()> {
            self.attention = self.agents.attention_thread_ids();
            match kind {
                "agent-tasks-changed" => {
                    let snapshot = &event["snapshot"];
                    let tasks = snapshot["tasks"].as_array().cloned().unwrap_or_default();
                    self.tasks_changed(str_of(snapshot, "agentId"), &tasks)
                }
                "thread-turn-completed" => self.turn_completed(str_of(event, "taskId"), str_of(&event["turn"], "status")),
                "agents-changed" => {
                    self.emit_activity();
                    Ok(())
                }
                _ => self.refresh_attention(),
            }
        })();
        if let Err(error) = outcome {
            tracing::warn!(message = %error.message, "Could not update the project chats after an agent event.");
        }
    }

    fn handle_read(&mut self, agent_id: &str, task_id: &str, unread_count: u64) {
        let _ = (|| -> Outcome<()> {
            let Some(project) = self.project_of_agent(agent_id).cloned() else { return Ok(()) };
            let Some(row) = self.queries.chat(agent_id, task_id)? else { return Ok(()) };
            if unread_count == 0 && row.settings.unseen_outcome.is_some() {
                self.set_chat(&row, &ChatChange::unseen(None))?;
            }
            self.emit_chat(&project, &row.thread_id)
        })();
    }

    // ---- host calls that can raise agent events ----

    fn agent_project_changed(&mut self, agent_ids: &[String]) {
        self.agents.agent_project_changed(agent_ids);
        self.drain_notices();
    }

    fn update_agent_on_host(&mut self, update: &Value) -> Outcome<Value> {
        let result = self.agents.update_agent(update);
        self.drain_notices();
        result
    }

    fn delete_agent_on_host(&mut self, agent_id: &str) -> Outcome<()> {
        let result = self.agents.delete_agent(agent_id);
        self.drain_notices();
        result
    }

    fn sync_providers_on(&mut self) {
        let on = providers_on(&self.list());
        if let Err(error) = self.agents.set_project_providers_on(&on) {
            tracing::warn!(message = %error.message, "A provider that a project turns on did not change.");
        }
        self.drain_notices();
    }

    // ---- start ----

    /// `start()`: `reconcile`, the agent listeners, the activity baseline, then the providers the projects turn on.
    /// While the agent service is not loaded (`agents_loaded`), the reconcile does not change projects or agents from
    /// its empty list; [`ProjectService::ensure_started`] runs `start` again once it is loaded.
    pub fn start(&mut self) -> Outcome<()> {
        let authoritative = self.agents.agents_loaded();
        self.reconcile(authoritative)?;
        self.reconciled_with_agents = authoritative;
        if !self.started {
            self.started = true;
            let _ = self.agents.take_notices();
            self.last_activity = js::stringify(&json!(self.list_activity()));
        }
        self.sync_providers_on();
        Ok(())
    }

    /// Starts the service at its first call, and again once the agent service has loaded its agents.
    pub fn ensure_started(&mut self) -> Outcome<()> {
        if !self.started || (!self.reconciled_with_agents && self.agents.agents_loaded()) {
            self.start()?;
        }
        Ok(())
    }

    fn reconcile(&mut self, authoritative: bool) -> Outcome<()> {
        if authoritative {
            let agents = self.agents.list_agents();
            let known: HashSet<&str> = agents.iter().map(id_of).collect();
            for project in self.store.list()? {
                let ids = strings(&project["agentIds"]);
                let present: Vec<String> = ids.iter().filter(|id| known.contains(id.as_str())).cloned().collect();
                if present.len() != ids.len() {
                    let next = self.store.update(id_of(&project), &change(vec![("agentIds", json!(present))]), "project.updated")?;
                    self.set_project(next);
                }
            }
            let owners: HashSet<String> = self.projects.iter().flat_map(|p| strings(&p["agentIds"])).collect();
            for agent in &agents {
                let Some(project_id) = agent.get("projectId").and_then(Value::as_str) else { continue };
                if owners.contains(id_of(agent)) {
                    continue;
                }
                if let Some(project) = self.project(project_id).cloned() {
                    let mut ids = strings(&project["agentIds"]);
                    ids.push(id_of(agent).to_owned());
                    ids.truncate(project_limits::AGENTS);
                    let next = self.store.update(project_id, &change(vec![("agentIds", json!(ids))]), "project.updated")?;
                    self.set_project(next);
                    continue;
                }
                let _ = self.agents.delete_agent(id_of(agent));
            }
        }
        let orphans = self.store.chats_without_thread()?;
        self.store.forget_chats(&orphans)?;
        self.unseen.clear();
        for chat in self.queries.unseen()? {
            self.set_unseen(&chat.thread_id, &chat.agent_id, &chat.outcome);
        }
        self.open.clear();
        let agent_ids: Vec<String> = self.projects.iter().flat_map(|p| strings(&p["agentIds"])).collect();
        for agent_id in agent_ids {
            let tasks = self.agents.list_tasks(&agent_id);
            self.absorb_tasks(&agent_id, &tasks)?;
        }
        self.attention = self.agents.attention_thread_ids();
        Ok(())
    }

    // ---- reads ----

    /// `list()`: by `createdAt`, then id, with the provider settings.
    pub fn list(&self) -> Vec<Value> {
        let mut sorted: Vec<&Value> = self.projects.iter().collect();
        sorted.sort_by(|a, b| str_of(a, "createdAt").cmp(str_of(b, "createdAt")).then_with(|| id_of(a).cmp(id_of(b))));
        sorted.into_iter().map(|p| self.with_provider_use(p)).collect()
    }

    /// `find(projectId)`.
    pub fn find(&self, project_id: &str) -> Option<Value> {
        self.project(project_id).map(|p| self.with_provider_use(p))
    }

    fn require(&self, project_id: &str) -> Outcome<Value> {
        self.project(project_id).cloned().ok_or_else(|| Failure::text(text("error.project.notFound")))
    }

    fn require_active(&self, project_id: &str) -> Outcome<Value> {
        let project = self.require(project_id)?;
        if !project["archivedAt"].is_null() {
            return refuse("error.project.archived");
        }
        Ok(project)
    }

    fn folders(&self) -> ProjectRules<DiskFolders> {
        ProjectRules::new(DiskFolders::new(&self.user_data.to_string_lossy(), &self.agents.shared_root()))
    }

    /// `#checkedFolder`.
    fn checked_folder(&self, picked: &str) -> Checked {
        self.folders().check(picked)
    }

    fn checked_or_refused(&self, picked: &str) -> Outcome<String> {
        match self.checked_folder(picked) {
            Checked::Chosen(path) => Ok(path),
            Checked::Refused { refusal, .. } => {
                refuse(if refusal == "missing" { "error.project.folderMissing" } else { "error.project.folderProtected" })
            }
        }
    }

    fn folder_state(project: &Value) -> Vec<Value> {
        let main = str_of(project, "mainFolder");
        project_folders(project)
            .into_iter()
            .map(|path| {
                let found = std::fs::metadata(&path).is_ok_and(|m| m.is_dir());
                json!({ "path": path, "main": path == main, "found": found })
            })
            .collect()
    }

    /// `#detail(project)`: the project, its agents and its folders.
    fn detail(&self, project: &Value) -> Outcome<Value> {
        let agents = self.agents.list_agents();
        let ids = strings(&project["agentIds"]);
        let counts = self.queries.counts(&ids)?;
        let mut out = Vec::new();
        for agent_id in &ids {
            let Some(agent) = agents.iter().find(|a| id_of(a) == agent_id) else { continue };
            let mut entry = Map::new();
            entry.insert("id".into(), agent["id"].clone());
            entry.insert("projectId".into(), project["id"].clone());
            entry.insert("name".into(), agent["name"].clone());
            entry.insert("role".into(), agent["title"].clone());
            entry.insert("instructions".into(), json!(instructions::text_or_empty(str_of(agent, "workspacePath"))));
            entry.insert("runtime".into(), runtime_of(agent));
            entry.insert("avatarSeed".into(), agent["avatarSeed"].clone());
            if let Some(hue) = agent.get("avatarHue") {
                entry.insert("avatarHue".into(), hue.clone());
            }
            entry.insert("avatarColor".into(), agent.get("avatarColor").cloned().unwrap_or(Value::Null));
            let count = counts.iter().find(|(id, _)| id == agent_id).map_or(0.0, |(_, c)| *c);
            entry.insert("chatCount".into(), number(count));
            out.push(Value::Object(entry));
        }
        Ok(json!({
            "project": self.with_provider_use(project),
            "agents": out,
            "folders": Self::folder_state(project),
        }))
    }

    pub fn get(&self, project_id: &str) -> Outcome<Value> {
        let project = self.require(project_id)?;
        self.detail(&project)
    }

    /// `checkFolder(path)`: a `ProjectFolderChoice`.
    pub fn check_folder(&self, path: &str) -> Value {
        self.folders().folder_choice(path)
    }

    // ---- events ----

    fn emit(&mut self, name: &'static str, payload: Value) {
        self.events.push((name, payload));
    }

    /// `#changed(project, agentIds)`.
    fn changed(&mut self, project: Option<Value>, agent_ids: Option<Vec<String>>) {
        let agent_ids = agent_ids.unwrap_or_else(|| project.as_ref().map(|p| strings(&p["agentIds"])).unwrap_or_default());
        let project_id = project.as_ref().map_or(Value::Null, |p| p["id"].clone());
        if let Some(project) = project {
            self.set_project(project);
        }
        self.agent_project_changed(&agent_ids);
        let projects = self.list();
        self.emit("projects:changed", json!({ "serverId": LOCAL_SERVER_ID, "projectId": project_id, "projects": projects }));
        self.emit_activity();
    }

    /// `#update(projectId, change, notifyAgents)`.
    fn update_record(&mut self, project_id: &str, change: Map<String, Value>, notify_agents: bool) -> Outcome<Value> {
        let next = self.store.update(project_id, &change, "project.updated")?;
        self.set_project(next.clone());
        if notify_agents {
            self.agent_project_changed(&strings(&next["agentIds"]));
        }
        Ok(next)
    }

    fn emit_activity(&mut self) {
        let activity = self.list_activity();
        let key = js::stringify(&json!(activity));
        if key == self.last_activity {
            return;
        }
        self.last_activity = key;
        self.emit("projects:activity-changed", json!({ "serverId": LOCAL_SERVER_ID, "activity": activity }));
    }

    fn publish_chats(&mut self, project_id: &str, chats: Vec<Value>, removed_task_ids: &[String]) {
        let mut changed = Vec::new();
        for chat in chats {
            let key = js::stringify(&chat);
            let thread_id = str_of(&chat, "threadId").to_owned();
            if self.last_chats.get(&thread_id) == Some(&key) {
                continue;
            }
            self.last_chats.insert(thread_id, key);
            changed.push(chat);
        }
        for task_id in removed_task_ids {
            self.last_chats.remove(task_id);
        }
        if changed.len() + removed_task_ids.len() == 0 {
            return;
        }
        let page = project_limits::CHATS_PAGE;
        let mut at = 0;
        while at < changed.len().max(1) {
            let chunk: Vec<Value> = changed.iter().skip(at).take(page).cloned().collect();
            let removed: Vec<&String> = if at == 0 { removed_task_ids.iter().take(page).collect() } else { Vec::new() };
            self.emit(
                "projects:chats-changed",
                json!({ "serverId": LOCAL_SERVER_ID, "projectId": project_id, "chats": chunk, "removedTaskIds": removed }),
            );
            at += page;
        }
    }

    fn emit_removed(&mut self, project_id: &str, task_ids: &[String]) {
        let removed: Vec<&String> = task_ids.iter().take(project_limits::CHATS_PAGE).collect();
        self.emit(
            "projects:chats-changed",
            json!({ "serverId": LOCAL_SERVER_ID, "projectId": project_id, "chats": [], "removedTaskIds": removed }),
        );
    }

    // ---- open chats and unseen outcomes ----

    fn set_unseen(&mut self, thread_id: &str, agent_id: &str, outcome: &str) {
        let entry = (agent_id.to_owned(), outcome.to_owned());
        match self.unseen.iter_mut().find(|(id, _)| id == thread_id) {
            Some(slot) => slot.1 = entry,
            None => self.unseen.push((thread_id.to_owned(), entry)),
        }
    }

    fn delete_unseen(&mut self, thread_id: &str) {
        self.unseen.retain(|(id, _)| id != thread_id);
    }

    fn unseen_of(&self, thread_id: &str) -> Option<&str> {
        self.unseen.iter().find(|(id, _)| id == thread_id).map(|(_, (_, outcome))| outcome.as_str())
    }

    fn set_open(&mut self, task_id: &str, chat: OpenChat) {
        match self.open.iter_mut().find(|(id, _)| id == task_id) {
            Some(slot) => slot.1 = chat,
            None => self.open.push((task_id.to_owned(), chat)),
        }
    }

    fn open_task_ids_of(&self, agent_ids: &[&str]) -> Vec<String> {
        self.open.iter().filter(|(_, chat)| agent_ids.contains(&chat.agent_id.as_str())).map(|(id, _)| id.clone()).collect()
    }

    /// `#absorbTasks`: the open chats of the agent; a chat that left the agent's list and has no row is forgotten.
    fn absorb_tasks(&mut self, agent_id: &str, tasks: &[Value]) -> Outcome<Vec<String>> {
        let mut seen = HashSet::new();
        for task in tasks {
            let task_id = str_of(task, "id").to_owned();
            seen.insert(task_id.clone());
            if task.get("routineId").is_some_and(|r| r.as_str().is_some_and(|r| !r.is_empty())) {
                continue;
            }
            let chat = OpenChat {
                agent_id: agent_id.to_owned(),
                thread_id: str_of(task, "threadId").to_owned(),
                state: str_of(task, "state").to_owned(),
            };
            self.set_open(&task_id, chat);
        }
        let mut gone = Vec::new();
        let candidates: Vec<(String, OpenChat)> =
            self.open.iter().filter(|(id, chat)| chat.agent_id == agent_id && !seen.contains(id)).cloned().collect();
        for (task_id, chat) in candidates {
            if self.queries.chat(agent_id, &task_id)?.is_some() {
                continue;
            }
            self.open.retain(|(id, _)| *id != task_id);
            self.delete_unseen(&chat.thread_id);
            self.store.forget_chats(std::slice::from_ref(&chat.thread_id))?;
            self.last_chats.remove(&chat.thread_id);
            gone.push(task_id);
        }
        Ok(gone)
    }

    fn project_of_agent(&self, agent_id: &str) -> Option<&Value> {
        self.projects.iter().find(|p| has_agent(p, agent_id))
    }

    fn tasks_changed(&mut self, agent_id: &str, tasks: &[Value]) -> Outcome<()> {
        let Some(project) = self.project_of_agent(agent_id).cloned() else { return Ok(()) };
        let gone = self.absorb_tasks(agent_id, tasks)?;
        let thread_ids: Vec<String> = tasks
            .iter()
            .filter(|t| !t.get("routineId").is_some_and(|r| r.as_str().is_some_and(|r| !r.is_empty())))
            .map(|t| str_of(t, "threadId").to_owned())
            .collect();
        let mut rows = self.queries.chats_of_threads(&thread_ids)?;
        for row in &mut rows {
            if !row.settings.archived || row.closed_at.is_some() {
                continue;
            }
            self.set_chat(row, &ChatChange::archived(false))?;
            row.settings.archived = false;
        }
        let views = self.chat_views(&rows)?;
        self.publish_chats(id_of(&project), views, &gone);
        self.emit_activity();
        Ok(())
    }

    fn turn_completed(&mut self, task_id: &str, status: &str) -> Outcome<()> {
        let Some(chat) = self.open.iter().find(|(id, _)| id == task_id).map(|(_, c)| c.clone()) else { return Ok(()) };
        let rows = self.queries.chats_of_threads(std::slice::from_ref(&chat.thread_id))?;
        let Some(row) = rows.first() else { return Ok(()) };
        if status == "completed" || status == "failed" {
            self.set_chat(row, &ChatChange::unseen(Some(status)))?;
        }
        if let Some(project) = self.project_of_agent(&chat.agent_id).cloned() {
            self.emit_chat(&project, &chat.thread_id)?;
        }
        self.emit_activity();
        if !self.settling.contains(&chat.agent_id) {
            self.settling.push(chat.agent_id);
        }
        Ok(())
    }

    fn refresh_attention(&mut self) -> Outcome<()> {
        let mut by_project: Vec<(String, Vec<String>)> = Vec::new();
        for (_, chat) in &self.open {
            let Some(project) = self.project_of_agent(&chat.agent_id) else { continue };
            if !(self.last_chats.contains_key(&chat.thread_id) || self.attention.contains(&chat.thread_id)) {
                continue;
            }
            let project_id = id_of(project).to_owned();
            match by_project.iter_mut().find(|(id, _)| *id == project_id) {
                Some((_, ids)) => ids.push(chat.thread_id.clone()),
                None => by_project.push((project_id, vec![chat.thread_id.clone()])),
            }
        }
        for (project_id, thread_ids) in by_project {
            let rows = self.queries.chats_of_threads(&thread_ids)?;
            let views = self.chat_views(&rows)?;
            self.publish_chats(&project_id, views, &[]);
        }
        self.emit_activity();
        Ok(())
    }

    // ---- chat views ----

    fn reader_id(&self) -> Option<String> {
        self.agents.sender().and_then(|sender| sender["id"].as_str().map(str::to_owned))
    }

    /// `sender()?.id ?? null`: the owner of a new project.
    pub fn owner_id(&self) -> Option<String> {
        self.reader_id()
    }

    fn chat_views(&self, rows: &[ChatRow]) -> Outcome<Vec<Value>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let unread = match self.reader_id() {
            None => HashMap::new(),
            Some(reader) => {
                let thread_ids: Vec<String> = rows.iter().map(|r| r.thread_id.clone()).collect();
                self.agents.task_read_states(&reader, &thread_ids)
            }
        };
        let mut live: HashMap<String, Value> = HashMap::new();
        let mut agent_ids: Vec<&str> = Vec::new();
        for row in rows {
            if !agent_ids.contains(&row.agent_id.as_str()) {
                agent_ids.push(&row.agent_id);
            }
        }
        for agent_id in agent_ids {
            for task in self.agents.list_tasks(agent_id) {
                live.insert(str_of(&task, "id").to_owned(), task);
            }
        }
        Ok(rows
            .iter()
            .filter_map(|row| {
                let project = self.project_of_agent(&row.agent_id)?;
                let count = unread.get(&row.thread_id).and_then(|s| s["unreadCount"].as_f64()).unwrap_or(0.0);
                Some(self.chat_view(project, row, live.get(&row.task_id), count))
            })
            .collect())
    }

    fn chat_view(&self, project: &Value, row: &ChatRow, task: Option<&Value>, unread: f64) -> Value {
        let state = match task {
            Some(task) if task["closedAt"].is_null() => {
                let state = str_of(task, "state");
                if state == "closed" { "idle".to_owned() } else { state.to_owned() }
            }
            _ => "idle".to_owned(),
        };
        let hold = if state == "queued" { task.and_then(|t| t.get("hold")).cloned().unwrap_or(Value::Null) } else { Value::Null };
        let unseen = row.settings.unseen_outcome.as_deref();
        let activity = if row.closed_at.is_none() && self.attention.contains(&row.thread_id) {
            "needs-input"
        } else if unseen == Some("failed") {
            "error"
        } else if state == "running" || state == "queued" {
            "working"
        } else if unseen == Some("completed") || unread > 0.0 {
            "done"
        } else {
            "idle"
        };
        let error = if row.outcome.as_deref() == Some("failed") { row.error.clone() } else { None };
        json!({
            "projectId": project["id"],
            "agentId": row.agent_id,
            "taskId": row.task_id,
            "threadId": row.thread_id,
            "title": row.title,
            "state": state,
            "activity": activity,
            "hold": hold,
            "error": error.map(|e| js::slice(&e, 0, 2000)),
            "unreadCount": number(unread),
            "archived": row.settings.archived,
            "pinned": row.settings.pinned,
            "runtime": row.settings.runtime,
            "createdAt": row.created_at,
            "updatedAt": row.updated_at,
        })
    }

    fn set_chat(&mut self, row: &ChatRow, change: &ChatChange) -> Outcome<()> {
        let next = self.store.set_chat(&row.thread_id, change)?;
        match next.unseen_outcome {
            None => self.delete_unseen(&row.thread_id),
            Some(outcome) => self.set_unseen(&row.thread_id, &row.agent_id, &outcome),
        }
        Ok(())
    }

    fn emit_chat(&mut self, project: &Value, thread_id: &str) -> Outcome<()> {
        let rows = self.queries.chats_of_threads(&[thread_id.to_owned()])?;
        let Some(row) = rows.first() else { return Ok(()) };
        let chats = self.chat_views(std::slice::from_ref(row))?;
        self.publish_chats(id_of(project), chats, &[]);
        self.emit_activity();
        Ok(())
    }

    /// `listActivity()`.
    pub fn list_activity(&self) -> Vec<Value> {
        let mut per_project: Vec<(String, [u64; 4])> =
            self.projects.iter().map(|p| (id_of(p).to_owned(), [0; 4])).collect();
        const WORKING: usize = 0;
        const DONE: usize = 1;
        const NEEDS_INPUT: usize = 2;
        const ERROR: usize = 3;
        let mut counted = HashSet::new();
        for (_, chat) in &self.open {
            let Some(project) = self.project_of_agent(&chat.agent_id) else { continue };
            let Some(entry) = per_project.iter_mut().find(|(id, _)| id == id_of(project)) else { continue };
            counted.insert(chat.thread_id.clone());
            let unseen = self.unseen_of(&chat.thread_id);
            if self.attention.contains(&chat.thread_id) {
                entry.1[NEEDS_INPUT] += 1;
            } else if unseen == Some("failed") {
                entry.1[ERROR] += 1;
            } else if chat.state == "running" || chat.state == "queued" {
                entry.1[WORKING] += 1;
            } else if unseen == Some("completed") {
                entry.1[DONE] += 1;
            }
        }
        for (thread_id, (agent_id, outcome)) in &self.unseen {
            if counted.contains(thread_id) {
                continue;
            }
            let Some(project) = self.project_of_agent(agent_id) else { continue };
            let Some(entry) = per_project.iter_mut().find(|(id, _)| id == id_of(project)) else { continue };
            if outcome == "failed" {
                entry.1[ERROR] += 1;
            } else {
                entry.1[DONE] += 1;
            }
        }
        per_project
            .into_iter()
            .map(|(project_id, counts)| {
                let state = if counts[NEEDS_INPUT] > 0 {
                    "needs-input"
                } else if counts[ERROR] > 0 {
                    "error"
                } else if counts[WORKING] > 0 {
                    "working"
                } else if counts[DONE] > 0 {
                    "done"
                } else {
                    "idle"
                };
                json!({
                    "projectId": project_id,
                    "state": state,
                    "working": counts[WORKING],
                    "done": counts[DONE],
                    "needsInput": counts[NEEDS_INPUT],
                    "error": counts[ERROR],
                })
            })
            .collect()
    }

    // ---- changes ----

    /// `setProviderUse(input)`.
    pub fn set_provider_use(&mut self, input: &Value) -> Outcome<Value> {
        if !crate::contracts::is_project_provider_use(&input["providerUse"]) {
            return refuse("error.project.providerUseInvalid");
        }
        let project = self.require_active(str_of(input, "projectId"))?;
        let project_id = id_of(&project).to_owned();
        let previous = self.provider_use_of(&project_id);
        let next = normalized_provider_use(&input["providerUse"]);
        let forced = |this: &Self, use_: Option<&Value>| {
            let list: Vec<Value> = this
                .list()
                .into_iter()
                .map(|mut summary| {
                    if id_of(&summary) == project_id {
                        match use_ {
                            Some(use_) => summary["providerUse"] = use_.clone(),
                            None => {
                                if let Some(object) = summary.as_object_mut() {
                                    object.remove("providerUse");
                                }
                            }
                        }
                    }
                    summary
                })
                .collect();
            providers_on(&list)
        };
        let on = forced(self, Some(&next));
        let result = self.agents.set_project_providers_on(&on);
        self.drain_notices();
        result?;
        let stored = self.shared.write().unwrap_or_else(PoisonError::into_inner).provider_use.set(&project_id, Some(&next));
        if let Err(error) = stored {
            let back = forced(self, previous.as_ref());
            let _ = self.agents.set_project_providers_on(&back);
            self.drain_notices();
            return Err(error);
        }
        self.changed(Some(project), None);
        self.get(&project_id)
    }

    /// `create(input, ownerId)`.
    pub fn create(&mut self, input: &Value, owner_id: Option<&str>) -> Outcome<Value> {
        let operation_id = input.get("operationId").and_then(Value::as_str);
        if let Some(operation_id) = operation_id
            && let Some(existing) = self.store.created_by(operation_id)?
        {
            let current = self.project(id_of(&existing)).cloned().unwrap_or(existing);
            return self.detail(&current);
        }
        let (record, agent_inputs) = self.create_plan(input, owner_id)?;
        let mut project = self.store.create(&record, operation_id)?;
        self.set_project(project.clone());
        for agent in &agent_inputs {
            match self.add_agent_record(&project, agent, owner_id) {
                Ok(next) => project = next,
                Err(error) => {
                    self.discard(&project);
                    return Err(error);
                }
            }
        }
        self.changed(Some(project.clone()), None);
        scaffold_folders(project_folders(&project));
        self.detail(&project)
    }

    fn create_plan(&self, input: &Value, owner_id: Option<&str>) -> Outcome<(Value, Vec<AgentInput>)> {
        let name = js::trim(str_of(input, "name")).to_owned();
        if name.is_empty() {
            return refuse("error.project.nameRequired");
        }
        if self.projects.len() >= project_limits::PROJECTS {
            return Err(limit_failure("error.project.limit", project_limits::PROJECTS));
        }
        let given = input["agents"].as_array().cloned().unwrap_or_default();
        let agent_inputs: Vec<AgentInput> = if given.is_empty() {
            vec![AgentInput { name: codebot_workflows::project_service::first_agent_name(&name), role: String::new(), instructions: None, runtime: Value::Null }]
        } else {
            given.iter().map(AgentInput::from_json).collect()
        };
        if agent_inputs.len() > project_limits::AGENTS {
            return Err(limit_failure("error.project.agentLimit", project_limits::AGENTS));
        }
        let main = self.checked_or_refused(str_of(input, "mainFolder"))?;
        let mut extra: Vec<String> = Vec::new();
        for picked in strings(&input["additionalFolders"]) {
            let Checked::Chosen(path) = self.checked_folder(&picked) else { continue };
            if folder_inside(&main, &path) || extra.iter().any(|folder| folder_inside(folder, &path)) {
                continue;
            }
            extra.retain(|folder| !folder_inside(&path, folder));
            if extra.len() < project_limits::FOLDERS {
                extra.push(path);
            }
        }
        let now = js::iso(js::now_ms());
        let reply_rule = match input.get("replyRule").and_then(Value::as_str) {
            Some(rule) if !js::trim(rule).is_empty() => json!(rule),
            _ => Value::Null,
        };
        let record = json!({
            "id": format!("project-{}", uuid::Uuid::new_v4()),
            "name": name,
            "color": input.get("color").cloned().unwrap_or(Value::Null),
            "mainFolder": main,
            "additionalFolders": extra,
            "accessLevel": input.get("accessLevel").cloned().unwrap_or_else(|| json!(DEFAULT_PROJECT_ACCESS_LEVEL)),
            "defaultRuntime": input.get("defaultRuntime").cloned().unwrap_or(Value::Null),
            "replyRule": reply_rule,
            "instructions": input.get("instructions").cloned().unwrap_or_else(|| json!("")),
            "agentIds": [],
            "ownerId": owner_id,
            "createdAt": now,
            "updatedAt": now,
            "archivedAt": null,
        });
        Ok((record, agent_inputs))
    }

    fn discard(&mut self, project: &Value) {
        self.remove_project(id_of(project));
        if let Err(error) = self.store.delete(id_of(project)) {
            tracing::warn!(message = %error.message, "a project that failed to start could not be removed");
        }
        for agent_id in strings(&project["agentIds"]) {
            let _ = self.delete_agent_on_host(&agent_id);
        }
    }

    /// `#addAgent(project, input)`.
    fn add_agent_record(&mut self, project: &Value, input: &AgentInput, owner_id: Option<&str>) -> Outcome<Value> {
        let ids = strings(&project["agentIds"]);
        if ids.len() >= project_limits::AGENTS {
            return Err(limit_failure("error.project.agentLimit", project_limits::AGENTS));
        }
        let runtime = if input.runtime.is_null() { project["defaultRuntime"].clone() } else { input.runtime.clone() };
        let mut create = json!({
            "projectId": project["id"],
            "name": js::trim(&input.name),
            "role": js::trim(&input.role),
            "avatarSeed": uuid::Uuid::new_v4().to_string(),
        });
        if runtime.is_object() {
            create["provider"] = runtime["provider"].clone();
            create["model"] = runtime["model"].clone();
            create["reasoningEffort"] = runtime["reasoningEffort"].clone();
            if let Some(account) = runtime.get("providerAccountId") {
                create["providerAccountId"] = account.clone();
            }
        }
        if let Some(owner_id) = owner_id {
            create["ownerId"] = json!(owner_id);
        }
        let created = self.agents.create_project_agent(&create);
        self.drain_notices();
        let agent = created?;
        let mut next_ids = ids.clone();
        next_ids.push(id_of(&agent).to_owned());
        let next = self.update_record(id_of(project), change(vec![("agentIds", json!(next_ids))]), false)?;
        let rest = (|| -> Outcome<()> {
            let access = json!({ "agentId": agent["id"], "access": access_for(str_of(project, "accessLevel")) });
            self.update_agent_on_host(&access)?;
            if let Some(text) = input.instructions.as_deref().filter(|t| !js::trim(t).is_empty()) {
                instructions::write(str_of(&agent, "workspacePath"), text)?;
            }
            Ok(())
        })();
        if let Err(error) = rest {
            let _ = self.delete_agent_on_host(id_of(&agent));
            self.update_record(id_of(project), change(vec![("agentIds", json!(ids))]), false)?;
            return Err(error);
        }
        Ok(next)
    }

    /// `update(input)`.
    pub fn update(&mut self, input: &Value) -> Outcome<Value> {
        let project = self.require_active(str_of(input, "projectId"))?;
        let mut fields = Map::new();
        if let Some(name) = input.get("name") {
            let name = js::trim(name.as_str().unwrap_or_default());
            if name.is_empty() {
                return refuse("error.project.nameRequired");
            }
            fields.insert("name".into(), json!(name));
        }
        for key in ["color", "defaultRuntime"] {
            if let Some(value) = input.get(key) {
                fields.insert(key.into(), value.clone());
            }
        }
        if let Some(rule) = input.get("replyRule") {
            let kept = rule.as_str().is_some_and(|r| !js::trim(r).is_empty());
            fields.insert("replyRule".into(), if kept { rule.clone() } else { Value::Null });
        }
        for key in ["instructions", "accessLevel"] {
            if let Some(value) = input.get(key) {
                fields.insert(key.into(), value.clone());
            }
        }
        if let Some(main) = input.get("mainFolder").and_then(Value::as_str)
            && main != str_of(&project, "mainFolder")
        {
            let path = self.checked_or_refused(main)?;
            let kept: Vec<String> =
                strings(&project["additionalFolders"]).into_iter().filter(|f| !folder_inside(&path, f)).collect();
            fields.insert("mainFolder".into(), json!(path));
            fields.insert("additionalFolders".into(), json!(kept));
        }
        let fields_main_folder = fields.get("mainFolder").and_then(Value::as_str).map(str::to_owned);
        let next = self.update_record(id_of(&project), fields, true)?;
        if let Some(level) = input.get("accessLevel").and_then(Value::as_str)
            && level != str_of(&project, "accessLevel")
        {
            for agent_id in strings(&next["agentIds"]) {
                self.update_agent_on_host(&json!({ "agentId": agent_id, "access": access_for(str_of(&next, "accessLevel")) }))?;
            }
        }
        self.changed(Some(next.clone()), None);
        if let Some(main) = fields_main_folder {
            scaffold_folders(vec![main]);
        }
        self.detail(&next)
    }

    /// `archive(projectId)` and `restore(projectId)`.
    pub fn set_archived(&mut self, project_id: &str, archive: bool) -> Outcome<Value> {
        let project = self.require(project_id)?;
        if !project["archivedAt"].is_null() == archive {
            self.sync_providers_on();
            return Ok(project);
        }
        let archived_at = if archive { json!(js::iso(js::now_ms())) } else { Value::Null };
        let next = self.update_record(project_id, change(vec![("archivedAt", archived_at)]), false)?;
        self.changed(Some(next.clone()), Some(Vec::new()));
        let out = self.with_provider_use(&next);
        self.sync_providers_on();
        Ok(out)
    }

    /// `delete(projectId)`.
    pub fn delete(&mut self, project_id: &str) -> Outcome<()> {
        let Some(project) = self.project(project_id).cloned() else {
            self.sync_providers_on();
            return Ok(());
        };
        let agent_ids = strings(&project["agentIds"]);
        let thread_ids = self.queries.thread_ids(&agent_ids)?;
        let created: HashSet<String> = self
            .agents
            .list_agents()
            .iter()
            .filter(|a| a.get("projectId").and_then(Value::as_str) == Some(project_id))
            .map(|a| id_of(a).to_owned())
            .collect();
        self.remove_project(project_id);
        self.store.delete(project_id)?;
        for agent_id in &agent_ids {
            if created.contains(agent_id) {
                self.delete_agent_on_host(agent_id)?;
            } else {
                let _ = self.update_agent_on_host(&json!({ "agentId": agent_id, "access": "workspace" }));
            }
        }
        self.store.forget_chats(&thread_ids)?;
        for thread_id in &thread_ids {
            self.delete_unseen(thread_id);
        }
        let ids: Vec<&str> = agent_ids.iter().map(String::as_str).collect();
        self.open.retain(|(_, chat)| !ids.contains(&chat.agent_id.as_str()));
        let kept: Vec<String> = agent_ids.iter().filter(|id| !created.contains(*id)).cloned().collect();
        self.changed(None, Some(kept));
        let removed = self.shared.write().unwrap_or_else(PoisonError::into_inner).provider_use.set(project_id, None);
        if let Err(error) = removed {
            tracing::warn!(message = %error.message, "the provider settings of a deleted project stay in the file");
        }
        self.sync_providers_on();
        Ok(())
    }

    fn folder_change(&self, outcome: &str, path: &str, extra: Option<(&str, Value)>, project: &Value) -> Outcome<Value> {
        let mut out = Map::new();
        out.insert("outcome".into(), json!(outcome));
        out.insert("path".into(), json!(path));
        if let Some((key, value)) = extra {
            out.insert(key.into(), value);
        }
        out.insert("detail".into(), self.detail(project)?);
        Ok(Value::Object(out))
    }

    /// `addFolder(input)`.
    pub fn add_folder(&mut self, input: &Value) -> Outcome<Value> {
        let project = self.require_active(str_of(input, "projectId"))?;
        let current = |this: &Self| this.project(id_of(&project)).cloned().unwrap_or_else(|| project.clone());
        let path = match self.checked_folder(str_of(input, "path")) {
            Checked::Chosen(path) => path,
            Checked::Refused { path, refusal } => {
                return self.folder_change("refused", &path, Some(("refusal", json!(refusal))), &current(self));
            }
        };
        if let Some(covering) = project_folders(&project).into_iter().find(|folder| folder_inside(folder, &path)) {
            return self.folder_change("covered", &path, Some(("folder", json!(covering))), &current(self));
        }
        if folder_inside(&path, str_of(&project, "mainFolder")) {
            return self.folder_change("refused", &path, Some(("refusal", json!("contains-main"))), &current(self));
        }
        let additional = strings(&project["additionalFolders"]);
        let kept: Vec<String> = additional.iter().filter(|f| !folder_inside(&path, f)).cloned().collect();
        if kept.len() >= project_limits::FOLDERS {
            return self.folder_change("refused", &path, Some(("refusal", json!("limit"))), &current(self));
        }
        let replaced: Vec<String> = additional.iter().filter(|f| !kept.contains(f)).cloned().collect();
        let mut next_folders = kept;
        next_folders.push(path.clone());
        let next = self.update_record(id_of(&project), change(vec![("additionalFolders", json!(next_folders))]), true)?;
        self.changed(Some(next.clone()), None);
        scaffold_folders(vec![path.clone()]);
        self.folder_change("added", &path, Some(("replaced", json!(replaced))), &next)
    }

    /// `removeFolder(input)`.
    pub fn remove_folder(&mut self, input: &Value) -> Outcome<Value> {
        let project = self.require(str_of(input, "projectId"))?;
        let path = str_of(input, "path");
        if path == str_of(&project, "mainFolder") {
            return self.folder_change("refused", path, Some(("refusal", json!("main"))), &project);
        }
        let additional = strings(&project["additionalFolders"]);
        if !additional.iter().any(|f| f == path) {
            return self.folder_change("removed", path, None, &project);
        }
        let kept: Vec<String> = additional.into_iter().filter(|f| f != path).collect();
        let next = self.update_record(id_of(&project), change(vec![("additionalFolders", json!(kept))]), true)?;
        self.changed(Some(next.clone()), None);
        self.folder_change("removed", path, None, &next)
    }

    /// `createAgent(input)`.
    pub fn create_agent(&mut self, input: &Value, owner_id: Option<&str>) -> Outcome<Value> {
        let project = self.require_active(str_of(input, "projectId"))?;
        if js::trim(str_of(input, "name")).is_empty() {
            return refuse("error.project.agentNameRequired");
        }
        let next = self.add_agent_record(&project, &AgentInput::from_json(input), owner_id)?;
        self.changed(Some(next.clone()), None);
        self.detail(&next)
    }

    /// `addAgent(ref)`: puts an existing agent in the project (it leaves its other project).
    pub fn add_agent(&mut self, input: &Value) -> Outcome<Value> {
        let project = self.require_active(str_of(input, "projectId"))?;
        let agent_id = str_of(input, "agentId");
        let Some(agent) = self.agents.list_agents().into_iter().find(|a| id_of(a) == agent_id) else {
            return refuse("error.agent.selectedGone");
        };
        let agent_id = id_of(&agent).to_owned();
        let ids = strings(&project["agentIds"]);
        if ids.contains(&agent_id) {
            return self.detail(&project);
        }
        if ids.len() >= project_limits::AGENTS {
            return Err(limit_failure("error.project.agentLimit", project_limits::AGENTS));
        }
        let source = self.project_of_agent(&agent_id).cloned();
        if let Some(source) = &source
            && strings(&source["agentIds"]).len() <= 1
        {
            return refuse("error.project.agentRequired");
        }
        let moved = self.open_task_ids_of(&[agent_id.as_str()]);
        let mut next_ids = ids.clone();
        next_ids.push(agent_id.clone());
        let next = self.update_record(id_of(&project), change(vec![("agentIds", json!(next_ids))]), false)?;
        if let Some(source) = &source {
            let left: Vec<String> = strings(&source["agentIds"]).into_iter().filter(|id| *id != agent_id).collect();
            let source_change =
                change(vec![("agentIds", json!(left)), ("agentWorkspaces", without_workspace(source, &agent_id))]);
            if let Err(error) = self.update_record(id_of(source), source_change, false) {
                self.update_record(id_of(&project), change(vec![("agentIds", json!(ids))]), false)?;
                return Err(error);
            }
        }
        self.update_agent_on_host(&json!({ "agentId": agent_id, "access": access_for(str_of(&next, "accessLevel")) }))?;
        self.changed(Some(next.clone()), Some(vec![agent_id.clone()]));
        if let Some(source) = &source {
            self.emit_removed(id_of(source), &moved);
        }
        let tasks = self.agents.list_tasks(&agent_id);
        self.tasks_changed(&agent_id, &tasks)?;
        self.detail(&next)
    }

    fn require_agent(&self, project_id: &str, agent_id: &str) -> Outcome<(Value, Value)> {
        let project = self.require(project_id)?;
        let agent = self.agents.list_agents().into_iter().find(|a| id_of(a) == agent_id);
        match agent {
            Some(agent) if has_agent(&project, agent_id) => Ok((project, agent)),
            _ => refuse("error.project.agentNotFound"),
        }
    }

    /// `setAgentWorkspace(input)`.
    pub fn set_agent_workspace(&mut self, input: &Value) -> Outcome<Value> {
        self.require_active(str_of(input, "projectId"))?;
        let (project, agent) = self.require_agent(str_of(input, "projectId"), str_of(input, "agentId"))?;
        let mut chosen = None;
        if let Some(path) = input["path"].as_str() {
            let path = self.checked_or_refused(path)?;
            if !inside_project_folders(&project, &path) {
                return refuse("error.project.workspaceOutside");
            }
            if path != str_of(&project, "mainFolder") {
                chosen = Some(path);
            }
        }
        let mut workspaces = without_workspace(&project, id_of(&agent));
        if let (Some(path), Some(map)) = (chosen, workspaces.as_object_mut()) {
            map.insert(id_of(&agent).to_owned(), json!(path));
        }
        let next = self.update_record(id_of(&project), change(vec![("agentWorkspaces", workspaces)]), false)?;
        self.changed(Some(next.clone()), Some(vec![id_of(&agent).to_owned()]));
        self.detail(&next)
    }

    /// `updateAgent(input)`.
    pub fn update_agent(&mut self, input: &Value) -> Outcome<Value> {
        let (project, agent) = self.require_agent(str_of(input, "projectId"), str_of(input, "agentId"))?;
        if let Some(name) = input.get("name")
            && js::trim(name.as_str().unwrap_or_default()).is_empty()
        {
            return refuse("error.project.agentNameRequired");
        }
        let mut update = Map::new();
        update.insert("agentId".into(), agent["id"].clone());
        if let Some(name) = input.get("name").and_then(Value::as_str) {
            update.insert("name".into(), json!(js::trim(name)));
        }
        if let Some(role) = input.get("role").and_then(Value::as_str) {
            update.insert("title".into(), json!(js::trim(role)));
        }
        if let Some(runtime) = input.get("runtime").filter(|r| r.is_object()) {
            update.insert("provider".into(), runtime["provider"].clone());
            update.insert("model".into(), runtime["model"].clone());
            update.insert("reasoningEffort".into(), runtime["reasoningEffort"].clone());
            if let Some(account) = runtime.get("providerAccountId") {
                update.insert("providerAccountId".into(), account.clone());
            }
        }
        if update.len() > 1 {
            self.update_agent_on_host(&Value::Object(update))?;
        }
        if let Some(text) = input.get("instructions").and_then(Value::as_str) {
            instructions::write(str_of(&agent, "workspacePath"), text)?;
        }
        let next = self.update_record(id_of(&project), Map::new(), false)?;
        self.changed(Some(next.clone()), Some(vec![id_of(&agent).to_owned()]));
        self.detail(&next)
    }

    /// `removeAgent(ref)`.
    pub fn remove_agent(&mut self, input: &Value) -> Outcome<Value> {
        let (project, agent) = self.require_agent(str_of(input, "projectId"), str_of(input, "agentId"))?;
        let agent_id = id_of(&agent).to_owned();
        let created_here = agent.get("projectId").and_then(Value::as_str) == Some(id_of(&project));
        let ids = strings(&project["agentIds"]);
        if ids.len() <= 1 {
            return refuse("error.project.agentRequired");
        }
        let thread_ids = self.queries.thread_ids(std::slice::from_ref(&agent_id))?;
        let task_ids = self.open_task_ids_of(&[agent_id.as_str()]);
        let left: Vec<String> = ids.into_iter().filter(|id| *id != agent_id).collect();
        let next = self.update_record(
            id_of(&project),
            change(vec![("agentIds", json!(left)), ("agentWorkspaces", without_workspace(&project, &agent_id))]),
            false,
        )?;
        if created_here {
            self.delete_agent_on_host(&agent_id)?;
        } else {
            self.update_agent_on_host(&json!({ "agentId": agent_id, "access": "workspace" }))?;
        }
        self.store.forget_chats(&thread_ids)?;
        for thread_id in &thread_ids {
            self.delete_unseen(thread_id);
        }
        self.open.retain(|(id, _)| !task_ids.contains(id));
        let mut notify = strings(&next["agentIds"]);
        if !created_here {
            notify.push(agent_id);
        }
        self.changed(Some(next.clone()), Some(notify));
        self.emit_removed(id_of(&project), &task_ids);
        self.detail(&next)
    }

    /// `listChats(input)`.
    pub fn list_chats(&self, input: &Value) -> Outcome<Value> {
        let project = self.require(str_of(input, "projectId"))?;
        let limit = input["limit"].as_u64().map_or(DEFAULT_PAGE, |l| l as usize).min(project_limits::CHATS_PAGE);
        let page = self.queries.page(
            &strings(&project["agentIds"]),
            input["archived"].as_str().unwrap_or("exclude"),
            input["cursor"].as_str(),
            limit,
        )?;
        Ok(json!({ "chats": self.chat_views(&page.rows)?, "nextCursor": page.next_cursor }))
    }

    /// `listChats(input, readable)`: only the chats that `readable` accepts, filtered before the page is cut.
    pub fn list_chats_readable(&self, input: &Value, readable: &dyn Fn(&str, &str) -> bool) -> Outcome<Value> {
        let project = self.require(str_of(input, "projectId"))?;
        let limit = input["limit"].as_u64().map_or(DEFAULT_PAGE, |l| l as usize).min(project_limits::CHATS_PAGE);
        let page = self.queries.page_readable(
            &strings(&project["agentIds"]),
            input["archived"].as_str().unwrap_or("exclude"),
            input["cursor"].as_str(),
            limit,
            &|row| readable(&row.agent_id, &row.task_id),
        )?;
        Ok(json!({ "chats": self.chat_views(&page.rows)?, "nextCursor": page.next_cursor }))
    }

    /// `chatRefs(projectId)`: every chat of the project, as the list of chats shows them (routine chats are left out).
    pub fn chat_refs(&self, project_id: &str) -> Outcome<Vec<Value>> {
        let project = self.require(project_id)?;
        let agent_ids = strings(&project["agentIds"]);
        let mut origins: HashMap<String, String> = HashMap::new();
        for agent_id in &agent_ids {
            for task in self.agents.list_tasks(agent_id) {
                origins.insert(str_of(&task, "threadId").to_owned(), str_of(&task, "origin").to_owned());
            }
        }
        Ok(self
            .queries
            .all_rows(&agent_ids)?
            .into_iter()
            .map(|row| {
                let origin = if origins.get(&row.thread_id).map(String::as_str) == Some("agent") { "agent" } else { "user" };
                json!({
                    "agentId": row.agent_id,
                    "taskId": row.task_id,
                    "title": row.title,
                    "updatedAt": row.updated_at,
                    "archived": row.settings.archived || row.closed_at.is_some(),
                    "origin": origin,
                })
            })
            .collect())
    }

    fn require_chat_row(&self, agent_id: &str, task_id: &str) -> Outcome<(Value, ChatRow)> {
        let Some(project) = self.project_of_agent(agent_id).cloned() else { return refuse("error.project.chatNotFound") };
        match self.queries.chat(agent_id, task_id)? {
            Some(row) => Ok((project, row)),
            None => refuse("error.project.chatNotFound"),
        }
    }

    /// `getChat(input)`.
    pub fn get_chat(&self, input: &Value) -> Outcome<Value> {
        let (_, row) = self.require_chat_row(str_of(input, "agentId"), str_of(input, "taskId"))?;
        match self.chat_views(std::slice::from_ref(&row))?.into_iter().next() {
            Some(chat) => Ok(chat),
            None => refuse("error.project.chatNotFound"),
        }
    }

    /// `searchChats(input)`.
    pub fn search_chats(&self, input: &Value) -> Outcome<Value> {
        self.search_chats_with(input, None)
    }

    /// `searchChats(input, readable)`: only the hits in chats that `readable` accepts, filtered before the page is cut.
    pub fn search_chats_readable(&self, input: &Value, readable: &dyn Fn(&str, &str) -> bool) -> Outcome<Value> {
        self.search_chats_with(input, Some(readable))
    }

    fn search_chats_with(&self, input: &Value, readable: Option<&dyn Fn(&str, &str) -> bool>) -> Outcome<Value> {
        let projects: Vec<Value> = match input.get("projectId").and_then(Value::as_str) {
            None => self.projects.clone(),
            Some(project_id) => vec![self.require(project_id)?],
        };
        let agent_ids: Vec<String> = projects.iter().flat_map(|p| strings(&p["agentIds"])).collect();
        let limit = input["limit"].as_u64().map_or(DEFAULT_PAGE, |l| l as usize).min(project_limits::CHATS_PAGE);
        let query = str_of(input, "query");
        let page = match readable {
            Some(readable) => self.queries.search_readable(&agent_ids, query, input["cursor"].as_str(), limit, &|row| {
                readable(&row.agent_id, &row.task_id)
            })?,
            None => self.queries.search(&agent_ids, query, input["cursor"].as_str(), limit)?,
        };
        let rows: Vec<ChatRow> = page.matches.iter().map(|m| m.row.clone()).collect();
        let views: HashMap<String, Value> =
            self.chat_views(&rows)?.into_iter().map(|chat| (str_of(&chat, "threadId").to_owned(), chat)).collect();
        let matches: Vec<Value> = page
            .matches
            .iter()
            .filter_map(|found| {
                let chat = views.get(&found.row.thread_id)?;
                Some(json!({
                    "chat": chat,
                    "kind": found.kind,
                    "messageId": found.message_id,
                    "excerpt": search_excerpt(&found.text, query),
                    "createdAt": found.at,
                }))
            })
            .collect();
        Ok(json!({ "matches": matches, "nextCursor": page.next_cursor }))
    }

    fn require_same_provider(agent: &Value, runtime: &Value) -> Outcome<()> {
        if runtime.is_object() && runtime["provider"] != agent["provider"] {
            return refuse("error.project.runtimeProviderMismatch");
        }
        Ok(())
    }

    /// `startChat(input, sender)`.
    pub fn start_chat(&mut self, input: &Value) -> Outcome<Value> {
        let sender = self.agents.sender();
        self.start_chat_as(input, sender)
    }

    /// `startChat(input, sender)`: the chat starts with `sender` as the sender of the first message (a team member).
    pub fn start_chat_as(&mut self, input: &Value, sender: Option<Value>) -> Outcome<Value> {
        let project = self.require_active(str_of(input, "projectId"))?;
        let (_, agent) = self.require_agent(id_of(&project), str_of(input, "agentId"))?;
        let runtime = input.get("runtime").cloned().unwrap_or(Value::Null);
        if runtime.is_object() {
            Self::require_same_provider(&agent, &runtime)?;
        }
        let main = str_of(&project, "mainFolder");
        if !std::fs::metadata(main).is_ok_and(|m| m.is_dir()) {
            return Err(Failure::text(text_with("error.project.mainFolderMissing", &[("path", main)])));
        }
        let mut start = json!({ "agentId": input["agentId"], "text": input["text"] });
        if let Some(drafts) = input.get("attachmentDraftIds") {
            start["attachmentDraftIds"] = drafts.clone();
        }
        if let Some(client) = input.get("clientMessageId").filter(|c| c.as_str().is_some_and(|c| !c.is_empty())) {
            start["clientMessageId"] = client.clone();
        }
        let started = self.agents.start_task(&start, sender.as_ref());
        self.drain_notices();
        let task = started?;
        if runtime.is_object() {
            self.store.set_chat(str_of(&task, "threadId"), &ChatChange::runtime(runtime))?;
        }
        self.get_chat(&json!({ "agentId": task["agentId"], "taskId": task["id"] }))
    }

    /// `setChatRuntime(input)`.
    pub fn set_chat_runtime(&mut self, input: &Value) -> Outcome<Value> {
        let (project, row) = self.require_chat_row(str_of(input, "agentId"), str_of(input, "taskId"))?;
        let (_, agent) = self.require_agent(id_of(&project), str_of(input, "agentId"))?;
        Self::require_same_provider(&agent, &input["runtime"])?;
        self.set_chat(&row, &ChatChange::runtime(input["runtime"].clone()))?;
        self.emit_chat(&project, &row.thread_id)?;
        self.get_chat(input)
    }

    /// `setChatArchived(input)`.
    pub fn set_chat_archived(&mut self, input: &Value) -> Outcome<Value> {
        let (agent_id, task_id) = (str_of(input, "agentId"), str_of(input, "taskId"));
        let (project, row) = self.require_chat_row(agent_id, task_id)?;
        if input["archived"].as_bool() == Some(true) {
            if row.closed_at.is_none() {
                let closed = self.agents.close_task(agent_id, task_id);
                self.drain_notices();
                closed?;
            }
            self.set_chat(&row, &ChatChange::archived(true))?;
        } else {
            self.set_chat(&row, &ChatChange::archived(false))?;
            if row.closed_at.is_some() {
                let reopened = self.agents.reopen_task(agent_id, task_id);
                self.drain_notices();
                reopened?;
            }
        }
        self.emit_chat(&project, &row.thread_id)?;
        self.get_chat(input)
    }

    /// `setChatPinned(input)`.
    pub fn set_chat_pinned(&mut self, input: &Value) -> Outcome<Value> {
        let (project, row) = self.require_chat_row(str_of(input, "agentId"), str_of(input, "taskId"))?;
        self.set_chat(&row, &ChatChange::pinned(input["pinned"].as_bool().unwrap_or(false)))?;
        self.emit_chat(&project, &row.thread_id)?;
        self.get_chat(input)
    }

    /// `ProjectService` as the agent service reads it: the runtime chosen for a chat (`setChatRuntimeSource`).
    pub fn chat_runtime(&self, agent_id: &str, task_id: &str) -> Value {
        self.queries.chat(agent_id, task_id).ok().flatten().map_or(Value::Null, |row| row.settings.runtime)
    }
}

/// `normalizedProviderUse`: the off accounts sorted, without repeats, and without empty lists.
fn normalized_provider_use(use_: &Value) -> Value {
    let off: Map<String, Value> = use_["offAccounts"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(provider, accounts)| {
            let mut list: Vec<String> = strings(accounts);
            if list.is_empty() {
                return None;
            }
            list.sort();
            list.dedup();
            Some((provider.clone(), json!(list)))
        })
        .collect();
    json!({ "providers": use_["providers"].clone(), "offAccounts": off })
}
