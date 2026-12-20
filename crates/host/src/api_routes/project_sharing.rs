//! Project sharing on the Rust host (`src/main/project-share-access.ts`, `ProjectSharingHost`): the share store, the
//! project index, the level and the chat scope of a member, the project permissions, and the four sharing routes.
//!
//! The rule table is `codebot_host_admin::project_shares::effective_access` (the same 25920 cases as the TypeScript
//! host). What needs the app (the chats of a project, the lock of an agent, the settings) comes in through
//! [`ProjectSharingBackend`].
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use base64::Engine;
use codebot_host_admin::access::{AgentAccessStore, Levels, ServerAuditStore, audit_name, level as agent_level};
use codebot_host_admin::project_shares::{
    self as shares, Chat, Effective, EffectiveInput, Invalid, ProjectAccess, ProjectIndex, ProjectLevel, ProjectShareStore, Record,
    RecordView, Scope, ServerState, ShareFailure, View, World, WorldProject, deciding_entry,
};
use codebot_team::auth::{TeamRole, can_administer_server};
use codebot_team::store::{MemberSummary, SharedTeamStore};
use serde_json::{Value, json};

use super::ServiceFailure;
use crate::ports::BoxFuture;
use crate::texts::{Param, text, text_with};

/// `PROJECT_SHARING_CAPABILITY`.
pub const CAPABILITY: &str = "project-sharing-v1";

/// Whether the member may read the chat of an agent: `(agentId, taskId)`.
pub type Readable = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// One chat of a project, as the project service lists it (`ProjectChatRefRow`).
#[derive(Clone, Debug)]
pub struct ChatRef {
    pub agent_id: String,
    pub task_id: String,
    pub title: String,
    pub updated_at: String,
    pub archived: bool,
    pub origin: String,
}

impl ChatRef {
    pub fn of(value: &Value) -> Option<Self> {
        let field = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            agent_id: field("agentId")?,
            task_id: field("taskId")?,
            title: field("title").unwrap_or_default(),
            updated_at: field("updatedAt").unwrap_or_default(),
            archived: value.get("archived").and_then(Value::as_bool).unwrap_or(false),
            origin: field("origin").unwrap_or_else(|| "user".into()),
        })
    }
}

/// What project sharing needs from the app.
pub trait ProjectSharingBackend: Send + Sync {
    /// `projects.chatRefs(projectId)`.
    fn chat_refs<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Result<Vec<ChatRef>, ServiceFailure>>;
    /// `projects:list-chats` or `projects:search-chats`, with only the chats that `readable` accepts.
    fn read_chats<'a>(&'a self, channel: &'a str, payload: Value, readable: Readable) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// `lockEnforced(agent)` of the agent in this project.
    fn lock_enforced(&self, agent_id: &str, project: &Value) -> bool;
    /// `approvalAutomation.autoApproves(agentId)`.
    fn auto_approves(&self, agent_id: &str) -> bool;
    /// The server setting `remoteControlAccess` is `members`.
    fn remote_screen_all_members(&self) -> bool;
}

/// The person who acts.
#[derive(Clone, Debug)]
pub struct Actor {
    pub id: String,
    pub role: TeamRole,
}

impl Actor {
    pub fn of(member: &MemberSummary) -> Self {
        Self { id: member.id.clone(), role: member.role }
    }

    /// An actor known by the admin flag only (the event targets).
    pub fn plain(id: &str, admin: bool) -> Self {
        Self { id: id.to_owned(), role: if admin { TeamRole::Admin } else { TeamRole::Member } }
    }

    pub fn admin(&self) -> bool {
        can_administer_server(Some(self.role))
    }

    fn role_name(&self) -> &'static str {
        match self.role {
            TeamRole::Owner => "owner",
            TeamRole::Admin => "admin",
            TeamRole::Member => "member",
        }
    }
}

/// What the routes need to answer with an HTTP status and a text key.
#[derive(Debug, Clone)]
pub struct ShareError {
    pub status: u16,
    pub message: String,
}

impl ShareError {
    fn key(status: u16, key: &str) -> Self {
        let message = match shares::key_limit(key) {
            Some(limit) => text_with(key, &[("limit", Param::Number(limit as f64))]),
            None => text(key),
        };
        Self { status, message }
    }

    fn invalid(invalid: Invalid) -> Self {
        match invalid {
            Invalid::Message(message) => Self { status: 400, message },
            Invalid::Key(key) => Self::key(400, key),
        }
    }
}

/// A change of the shares of a project. `audience`: who saw the project before or sees it after (`None`: everyone who
/// sees it now).
#[derive(Clone, Debug)]
pub struct ShareEvent {
    pub project_id: String,
    pub audience: Option<HashSet<String>>,
}

type Listener = Box<dyn Fn(&ShareEvent) + Send + Sync>;

#[derive(Default)]
struct Cache {
    projects: Option<Arc<Vec<Value>>>,
    index: Option<Arc<ProjectIndex>>,
    /// The ticket of the list that the index was made from.
    ticket: u64,
}

pub struct ProjectSharing {
    store: Arc<ProjectShareStore>,
    access: Arc<AgentAccessStore>,
    audit: Arc<ServerAuditStore>,
    team: SharedTeamStore,
    backend: Arc<dyn ProjectSharingBackend>,
    cache: RwLock<Cache>,
    listeners: Mutex<Vec<Listener>>,
    issued: std::sync::atomic::AtomicU64,
    index_ready: tokio::sync::Notify,
    were_limited: Mutex<HashSet<String>>,
    /// How long a request waits for the first project list, in milliseconds.
    index_wait_ms: std::sync::atomic::AtomicU64,
}

fn str_of<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

fn strings(value: &Value, field: &str) -> Vec<String> {
    value.get(field).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn failure_of(failure: ServiceFailure) -> ShareError {
    match failure {
        ServiceFailure::Input(message) | ServiceFailure::Failed(message) | ServiceFailure::Conflict(message) => {
            ShareError { status: 400, message }
        }
    }
}

fn refusal(failure: ShareFailure) -> ShareError {
    match failure {
        ShareFailure::Stale => ShareError::key(409, "error.project.sharingStale"),
        ShareFailure::Refused(key) => ShareError::key(400, key),
        ShareFailure::Damaged | ShareFailure::Write(_) => {
            tracing::warn!(target: "project-sharing", "The project shares did not save.");
            ShareError::key(500, "error.project.remoteFailed")
        }
    }
}

impl ProjectSharing {
    pub fn new(
        store: Arc<ProjectShareStore>,
        access: Arc<AgentAccessStore>,
        audit: Arc<ServerAuditStore>,
        team: SharedTeamStore,
        backend: Arc<dyn ProjectSharingBackend>,
    ) -> Arc<Self> {
        let this = Arc::new(Self { store, access, audit, team, backend, cache: RwLock::default(), listeners: Mutex::default(), issued: Default::default(), index_ready: Default::default(), were_limited: Mutex::default(), index_wait_ms: std::sync::atomic::AtomicU64::new(3_000) });
        let weak = Arc::downgrade(&this);
        this.store.subscribe(Box::new(move |_, project_id| {
            if let (Some(this), Some(project_id)) = (weak.upgrade(), project_id) {
                this.emit(&ShareEvent { project_id: project_id.to_owned(), audience: None });
            }
        }));
        this
    }

    pub fn store(&self) -> &Arc<ProjectShareStore> {
        &self.store
    }

    /// `subscribe(listener)`.
    pub fn subscribe(&self, listener: Listener) {
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner).push(listener);
    }

    fn emit(&self, event: &ShareEvent) {
        for listener in self.listeners.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            listener(event);
        }
    }

    // ----------------------------------------------------------------------------------------------- the index

    /// The number of a project list that is about to be read. Take it before the read: an older list never replaces a
    /// newer one.
    pub fn list_ticket(&self) -> u64 {
        self.issued.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
    }

    /// The complete project list of the app (the index is built from it), read after `ticket` was taken. A list with a
    /// lower number than the one in use is dropped (`false`).
    pub fn set_projects_at(&self, ticket: u64, projects: &[Value]) -> bool {
        let index = ProjectIndex::new(projects.iter().filter_map(|project| {
            Some((
                str_of(project, "id")?.to_owned(),
                str_of(project, "ownerId").map(str::to_owned),
                project.get("archivedAt").is_some_and(|archived| !archived.is_null()),
                strings(project, "agentIds"),
            ))
        }));
        {
            let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
            if ticket <= cache.ticket {
                return false;
            }
            cache.ticket = ticket;
            cache.projects = Some(Arc::new(projects.to_vec()));
            cache.index = Some(Arc::new(index));
        }
        self.index_ready.notify_waiters();
        true
    }

    /// A project list that was read just now.
    pub fn set_projects(&self, projects: &[Value]) {
        let ticket = self.list_ticket();
        self.set_projects_at(ticket, projects);
    }

    /// How long a request waits for the first project list.
    pub fn index_wait(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.index_wait_ms.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn set_index_wait(&self, wait: std::time::Duration) {
        self.index_wait_ms.store(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX), std::sync::atomic::Ordering::Relaxed);
    }

    /// Waits until the app told its project list, at most `limit`.
    pub async fn wait_for_index(&self, limit: std::time::Duration) {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let ready = self.index_ready.notified();
            tokio::pin!(ready);
            ready.as_mut().enable();
            if self.has_index() || tokio::time::timeout_at(deadline, ready).await.is_err() {
                return;
            }
        }
    }

    /// True once the app told its project list: before that the host has no project index (row 3 of the rule table).
    pub fn has_index(&self) -> bool {
        self.cache.read().unwrap_or_else(PoisonError::into_inner).index.is_some()
    }

    fn index(&self) -> Option<Arc<ProjectIndex>> {
        self.cache.read().unwrap_or_else(PoisonError::into_inner).index.clone()
    }

    fn projects(&self) -> Arc<Vec<Value>> {
        self.cache.read().unwrap_or_else(PoisonError::into_inner).projects.clone().unwrap_or_default()
    }

    fn find(&self, project_id: &str) -> Option<Value> {
        self.projects().iter().find(|project| str_of(project, "id") == Some(project_id)).cloned()
    }

    /// The agent ids of the projects that the host knows (`agentId -> projectId`).
    pub fn project_of_agent(&self, agent_id: &str) -> Option<String> {
        self.index()?.project_of_agent(agent_id).map(str::to_owned)
    }

    pub fn server_id(&self) -> Option<String> {
        self.team.lock().identity().map(|identity| identity.server_id)
    }

    /// Whether any project of this server has a share or a started chat.
    pub fn has_shares(&self) -> bool {
        let Some(server_id) = self.server_id() else { return false };
        match self.store.view(&server_id) {
            View::Damaged => true,
            View::State(state) => !state.projects.is_empty(),
        }
    }

    fn view(&self) -> View {
        match self.server_id() {
            Some(server_id) => self.store.view(&server_id),
            None => View::Damaged,
        }
    }

    // ----------------------------------------------------------------------------------------- level and scope

    /// The level and the chat scope of a member on an agent (`effective`).
    pub fn effective(&self, member: &Actor, agent_id: &str, capability: bool) -> Effective {
        let server_id = self.server_id();
        let known = self.team.lock().member(&member.id);
        let disabled = known.is_some_and(|known| known.disabled);
        let index = if server_id.is_some() { self.index() } else { None };
        let shares = self.view();
        let levels = std::cell::OnceCell::new();
        let access = || {
            let levels = levels.get_or_init(|| match &server_id {
                Some(server_id) => self.access.levels(server_id),
                None => Levels::Closed,
            });
            agent_level(levels, &member.id, member.role_name(), agent_id)
        };
        shares::effective_access(&EffectiveInput {
            member: (!disabled).then(|| (member.id.as_str(), member.role_name())),
            agent_id,
            index: index.as_deref(),
            shares: &shares,
            agent_access: &access,
            capability,
        })
    }

    /// The access of a member to a project.
    pub fn access(&self, member: &Actor, project_id: &str, capability: bool) -> ProjectAccess {
        let index = self.index();
        let entry = index.as_ref().and_then(|index| index.project(project_id));
        match (entry, self.server_id()) {
            (Some(entry), Some(_)) => {
                shares::project_access((member.id.as_str(), member.role_name()), entry, project_id, &self.view(), capability)
            }
            _ => ProjectAccess { level: member.admin().then_some(ProjectLevel::Owner), all_chats: true },
        }
    }

    /// The chat scope of a member on one agent of a project.
    pub fn scope_of(&self, member: &Actor, agent_id: &str, capability: bool) -> Scope {
        self.effective(member, agent_id, capability).scope
    }

    // ------------------------------------------------------------------------------- the audience of the agent's tools

    fn plain_members(&self) -> Vec<MemberSummary> {
        self.team
            .lock()
            .list_members()
            .unwrap_or_default()
            .into_iter()
            .filter(|member| member.role == TeamRole::Member && !member.disabled)
            .collect()
    }

    fn scoped_of(&self, member: &MemberSummary, agent_id: &str) -> Option<Scope> {
        let scope = self.scope_of(&Actor::of(member), agent_id, true);
        scope.is_scoped().then_some(scope)
    }

    /// `limitedMembers(agentId)`: the plain members whose scope on the agent is `scoped`.
    pub fn limited_members(&self, agent_id: &str) -> Vec<String> {
        if self.project_of_agent(agent_id).is_none() {
            return Vec::new();
        }
        self.plain_members().into_iter().filter(|member| self.scoped_of(member, agent_id).is_some()).map(|member| member.id).collect()
    }

    /// `readersOf(agentId, chat)`: the plain members whose scope on the agent is `scoped` and holds the chat.
    pub fn readers_of(&self, agent_id: &str, chat: &Chat<'_>) -> Vec<String> {
        if self.project_of_agent(agent_id).is_none() {
            return Vec::new();
        }
        self.plain_members()
            .into_iter()
            .filter(|member| self.scoped_of(member, agent_id).is_some_and(|scope| scope.can_read(chat)))
            .map(|member| member.id)
            .collect()
    }

    /// `canRead(memberId, agentId, chat)`. An owner or an admin reads all, and so does the person of this computer. A
    /// plain member reads what the scope holds. A member who is disabled, or who is not on the server any more, reads
    /// nothing.
    pub fn can_read_chat(&self, member_id: &str, agent_id: &str, chat: &Chat<'_>) -> bool {
        let known = self.team.lock().member(member_id);
        match known {
            Some(member) if member.disabled => false,
            Some(member) if member.role == TeamRole::Member => self.scope_of(&Actor::of(&member), agent_id, true).can_read(chat),
            Some(_) => true,
            None => member_id == "local" || member_id.starts_with("local-user:"),
        }
    }

    pub fn limited_person(&self, member_id: &str, agent_id: &str) -> bool {
        let Some(member) = self.team.lock().member(member_id).filter(|member| !member.disabled) else { return true };
        if member.role != TeamRole::Member {
            return false;
        }
        let picks = self.state().is_none_or(|state| {
            state.projects.iter().any(|(_, record)| deciding_entry(Some(record), member_id).is_some_and(|entry| !entry.chats.all))
        });
        let mut were_limited = self.were_limited.lock().unwrap_or_else(PoisonError::into_inner);
        if picks {
            were_limited.insert(member_id.to_owned());
            return true;
        }
        were_limited.contains(member_id) && !self.scope_of(&Actor::of(&member), agent_id, true).can_read(&Chat::Main)
    }

    /// `addStarted(agentId, memberIds, taskId)`: only members whose scope on the agent is `scoped` get the record.
    pub fn add_started_chat(&self, agent_id: &str, member_ids: &[String], task_id: &str) {
        let (Some(project_id), Some(server_id)) = (self.project_of_agent(agent_id), self.server_id()) else { return };
        let limited: Vec<String> = self
            .plain_members()
            .into_iter()
            .filter(|member| member_ids.contains(&member.id) && self.scoped_of(member, agent_id).is_some())
            .map(|member| member.id)
            .collect();
        if limited.is_empty() {
            return;
        }
        if self.store.add_started(&server_id, &project_id, &limited, task_id).is_err() {
            tracing::warn!(target: "project-sharing", "A chat that an agent started was not recorded for its member.");
        }
    }

    /// The member sees the project: the owner always, a sharee only with the capability.
    pub fn sees(&self, member: &Actor, project_id: &str, capability: bool) -> bool {
        let access = self.access(member, project_id, capability);
        access.level == Some(ProjectLevel::Owner) || (access.level.is_some() && capability)
    }

    /// The member may do `need` on the project. A sharee needs the capability.
    pub fn can(&self, member: &Actor, project_id: &str, need: ProjectLevel, capability: bool) -> bool {
        let access = self.access(member, project_id, capability);
        (access.level == Some(ProjectLevel::Owner) || capability) && shares::satisfies(access, need)
    }

    /// The member may do `need` on the project that holds this agent.
    pub fn can_on_agent_project(&self, member: &Actor, agent_id: &str, need: ProjectLevel, capability: bool) -> bool {
        match self.project_of_agent(agent_id) {
            Some(project_id) => self.can(member, &project_id, need, capability),
            None => false,
        }
    }

    /// A chat filter: the member sees the project of the agent and reads the chat.
    pub fn readable_chats(self: &Arc<Self>, member: &Actor, capability: bool) -> Readable {
        let this = Arc::clone(self);
        let member = member.clone();
        let scopes: Mutex<HashMap<String, Scope>> = Mutex::default();
        Arc::new(move |agent_id: &str, task_id: &str| {
            let mut scopes = scopes.lock().unwrap_or_else(PoisonError::into_inner);
            let scope = scopes.entry(agent_id.to_owned()).or_insert_with(|| match this.project_of_agent(agent_id) {
                Some(project_id) if this.sees(&member, &project_id, capability) => this.scope_of(&member, agent_id, capability),
                _ => Scope::None,
            });
            scope.can_read(&Chat::Task(task_id))
        })
    }

    /// The chats of one project that a member can read: `All`, or the ids of the readable tasks.
    pub fn readable_tasks(&self, member: &Actor, project_id: &str, capability: bool) -> Option<ReadableTasks> {
        let access = self.access(member, project_id, capability);
        access.level?;
        if access.all_chats {
            return Some(ReadableTasks::All);
        }
        let mut tasks = HashSet::new();
        if let Some(project) = self.find(project_id) {
            for agent_id in strings(&project, "agentIds") {
                if let Scope::Scoped { tasks: own, .. } = self.scope_of(member, &agent_id, capability) {
                    tasks.extend(own);
                }
            }
        }
        Some(ReadableTasks::Some(tasks))
    }

    fn name_of(&self, member_id: &str) -> Option<String> {
        let member = self.team.lock().member(member_id)?;
        Some(member.name.filter(|name| !name.is_empty()).unwrap_or(member.username))
    }

    /// The projects that a member sees, each with the `sharing` part, for a client that sent the capability.
    pub fn list_for(&self, member: &Actor, capability: bool) -> Vec<Value> {
        let view = self.view();
        let index = self.index();
        self.projects()
            .iter()
            .filter_map(|project| {
                let id = str_of(project, "id")?;
                let entry = index.as_ref().and_then(|index| index.project(id))?;
                let access = shares::project_access((member.id.as_str(), member.role_name()), entry, id, &view, capability);
                let level = access.level?;
                if level != ProjectLevel::Owner && !capability {
                    return None;
                }
                if !capability {
                    return Some(project.clone());
                }
                let shared = match &view {
                    View::Damaged => false,
                    View::State(state) => state.projects.get(id).is_some_and(|record| record.everyone.is_some() || !record.members.is_empty()),
                };
                let owner_name = str_of(project, "ownerId").and_then(|owner| self.name_of(owner));
                let mut out = project.clone();
                out["sharing"] = json!({
                    "myLevel": level.as_str(),
                    "shared": shared,
                    "chats": if access.all_chats { "all" } else { "picked" },
                    "ownerName": owner_name,
                });
                if level != ProjectLevel::Owner && !member.admin() {
                    let own_entry = match &view {
                        View::Damaged => false,
                        View::State(state) => state.projects.get(id).is_some_and(|record| record.members.contains(&member.id)),
                    };
                    out["sharing"]["canLeave"] = json!(own_entry);
                }
                Some(out)
            })
            .collect()
    }

    /// What one member may be told of a project event. `None`: nothing.
    pub fn project_event_for(self: &Arc<Self>, event: &Value, member: &Actor, capability: bool) -> Option<Value> {
        match str_of(event, "type")? {
            "projects-changed" => {
                let mut out = event.clone();
                out["projects"] = Value::Array(self.list_for(member, capability));
                Some(out)
            }
            "project-chats-changed" => {
                let project_id = str_of(event, "projectId")?;
                if !self.sees(member, project_id, capability) {
                    return None;
                }
                match self.readable_tasks(member, project_id, capability)? {
                    ReadableTasks::All => Some(event.clone()),
                    ReadableTasks::Some(readable) => {
                        let open = self.readable_chats(member, capability);
                        let chats: Vec<Value> = event["chats"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|chat| open(str_of(chat, "agentId").unwrap_or_default(), str_of(chat, "taskId").unwrap_or_default()))
                            .cloned()
                            .collect();
                        let removed: Vec<Value> = event["removedTaskIds"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|id| id.as_str().is_some_and(|id| readable.contains(id)))
                            .cloned()
                            .collect();
                        if chats.len() + removed.len() == 0 {
                            return None;
                        }
                        let mut out = event.clone();
                        out["chats"] = Value::Array(chats);
                        out["removedTaskIds"] = Value::Array(removed);
                        Some(out)
                    }
                }
            }
            _ => {
                let activity: Vec<Value> = event["activity"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|entry| {
                        let project_id = str_of(entry, "projectId").unwrap_or_default();
                        self.sees(member, project_id, capability)
                            && matches!(self.readable_tasks(member, project_id, capability), Some(ReadableTasks::All))
                    })
                    .cloned()
                    .collect();
                let mut out = event.clone();
                out["activity"] = Value::Array(activity);
                Some(out)
            }
        }
    }

    /// The members who see a project, as the shares say now. Owner and admins are not listed.
    pub fn viewers_of(&self, project_id: &str) -> HashSet<String> {
        let mut viewers = HashSet::new();
        let owner = self.index().and_then(|index| index.project(project_id).and_then(|entry| entry.owner_id.map(str::to_owned)));
        viewers.extend(owner);
        let Some(server_id) = self.server_id() else { return viewers };
        let RecordView::Record(record) = self.store.record(&server_id, project_id) else { return viewers };
        for member in self.team.lock().list_members().unwrap_or_default() {
            if member.role == TeamRole::Member && !member.disabled && deciding_entry(Some(&record), &member.id).is_some() {
                viewers.insert(member.id);
            }
        }
        viewers
    }

    // --------------------------------------------------------------------------------------------------- upkeep

    /// What exists on the host, for the store.
    pub async fn world(&self) -> Result<World, ShareError> {
        let mut projects = HashMap::new();
        for project in self.projects().iter() {
            let Some(id) = str_of(project, "id") else { continue };
            let refs = self.backend.chat_refs(id).await.map_err(failure_of)?;
            projects.insert(
                id.to_owned(),
                WorldProject { agent_ids: strings(project, "agentIds").into_iter().collect(), task_ids: refs.into_iter().map(|chat| chat.task_id).collect() },
            );
        }
        let member_ids = self
            .team
            .lock()
            .list_members()
            .unwrap_or_default()
            .into_iter()
            .filter(|member| member.role == TeamRole::Member)
            .map(|member| member.id)
            .collect();
        Ok(World { member_ids, projects })
    }

    /// Drops what no longer exists. Runs at start-up and when members or projects go.
    pub async fn prune(&self) {
        let Some(server_id) = self.server_id() else { return };
        match self.world().await {
            Ok(world) => {
                if self.store.prune(&server_id, &world).is_err() {
                    tracing::warn!(target: "project-sharing", "The project shares did not clean up.");
                }
            }
            Err(_) => tracing::warn!(target: "project-sharing", "The project shares did not clean up."),
        }
    }

    pub fn remove_member(&self, member_id: &str) {
        let Some(server_id) = self.server_id() else { return };
        if self.store.remove_member(&server_id, member_id).is_err() {
            tracing::warn!(target: "project-sharing", "The shares of a removed member did not clean up.");
        }
    }

    pub fn remove_project(&self, project_id: &str) {
        let Some(server_id) = self.server_id() else { return };
        if self.store.remove_project(&server_id, project_id).is_err() {
            tracing::warn!(target: "project-sharing", "The shares of a deleted project did not clean up.");
        }
    }

    // ------------------------------------------------------------------------------------------------- routes

    fn require_owner(&self, actor: &Actor, project_id: &str) -> Result<Value, ShareError> {
        let project = self.find(project_id);
        if !actor.admin() && project.as_ref().is_none_or(|project| str_of(project, "ownerId") != Some(actor.id.as_str())) {
            return Err(ShareError::key(403, "error.project.sharingOwnerOnly"));
        }
        project.ok_or_else(|| ShareError::key(400, "error.project.notFound"))
    }

    fn exposure(&self, project: &Value) -> Value {
        let agent_ids = strings(project, "agentIds");
        let server_id = self.server_id();
        let levels = server_id.as_deref().map(|id| self.access.levels(id));
        let mut other = Vec::new();
        let mut tally = |member_id: Option<&str>, level_of: &dyn Fn(&str) -> &'static str| {
            let (mut count, mut highest) = (0, "none");
            for agent_id in &agent_ids {
                let level = level_of(agent_id);
                if level == "none" {
                    continue;
                }
                count += 1;
                if codebot_host_admin::access::rank(level) > codebot_host_admin::access::rank(highest) {
                    highest = level;
                }
            }
            if count > 0 && highest != "none" {
                other.push(json!({ "memberId": member_id, "agents": count, "highest": highest }));
            }
        };
        if let Some(Levels::Open(state)) = &levels {
            tally(None, &|agent_id| {
                let known = state.everyone.get(agent_id).and_then(Value::as_str).unwrap_or("none");
                codebot_host_admin::access::AGENT_ACCESS_LEVELS.iter().copied().find(|level| *level == known).unwrap_or("none")
            });
        }
        if let Some(levels) = &levels {
            let owner = str_of(project, "ownerId");
            for member in self.team.lock().list_members().unwrap_or_default() {
                if member.role == TeamRole::Member && owner != Some(member.id.as_str()) {
                    tally(Some(&member.id), &|agent_id| agent_level(levels, &member.id, "member", agent_id));
                }
            }
        }
        let unlocked = agent_ids.iter().filter(|agent_id| !self.backend.lock_enforced(agent_id, project)).count();
        let auto = agent_ids.iter().filter(|agent_id| self.backend.auto_approves(agent_id)).count();
        let lock = str_of(project, "accessLevel").unwrap_or("strict");
        json!({
            "folderLock": lock,
            "unlockedAgents": unlocked,
            "autoApproveAgents": auto,
            "needsTrust": lock == "open" || unlocked > 0,
            "remoteScreenAllMembers": self.backend.remote_screen_all_members(),
            "otherAccess": other,
        })
    }

    fn sharing_view(&self, project: &Value) -> Value {
        let project_id = str_of(project, "id").unwrap_or_default();
        let exposure = self.exposure(project);
        let server_id = self.server_id();
        let state = match (&server_id, self.view()) {
            (Some(_), View::State(state)) => Some(state),
            _ => None,
        };
        let Some(state) = state else {
            return json!({
                "projectId": project_id,
                "revision": 0,
                "damaged": true,
                "everyone": null,
                "members": [],
                "started": [],
                "trustedFullAccess": false,
                "exposure": exposure,
            });
        };
        let record = state.projects.get(project_id).cloned().unwrap_or_default();
        json!({
            "projectId": project_id,
            "revision": state.revision,
            "everyone": record.everyone.as_ref().map_or(Value::Null, shares::Entry::value),
            "members": record.members.iter().map(|(id, entry)| entry.member_value(id)).collect::<Vec<_>>(),
            "started": record.started.iter().map(|(id, row)| json!({ "memberId": id, "tasks": row.tasks, "hidden": row.hidden })).collect::<Vec<_>>(),
            "trustedFullAccess": record.trusted_full_access,
            "exposure": exposure,
        })
    }

    /// `sharing/get`.
    pub fn get_sharing(&self, actor: &Actor, project_id: &str) -> Result<Value, ShareError> {
        let project = self.require_owner(actor, project_id)?;
        Ok(self.sharing_view(&project))
    }

    /// `sharing/set`.
    pub async fn set_sharing(&self, actor: &Actor, input: &Value) -> Result<Value, ShareError> {
        let input = shares::parse_set_input(input).map_err(ShareError::invalid)?;
        let project = self.require_owner(actor, &input.project_id)?;
        let Some(server_id) = self.server_id() else { return Err(ShareError::key(400, "error.project.notFound")) };
        let exposure = self.exposure(&project);
        let risky = input.everyone.iter().chain(input.members.iter().map(|(_, entry)| entry)).any(|entry| entry.level != shares::Level::View);
        let before = self.store.get(&server_id).projects.get(&input.project_id).cloned().unwrap_or_default();
        let confirmed = input.trust_full_access == Some(true);
        let needs_trust = exposure["needsTrust"].as_bool().unwrap_or(false);
        if risky && needs_trust && !confirmed && !before.trusted_full_access {
            return Err(ShareError::key(400, "error.project.sharingNeedsTrust"));
        }
        let trusted = risky && needs_trust && (confirmed || before.trusted_full_access);
        let mut audience = self.viewers_of(&input.project_id);
        let world = self.world().await?;
        self.store.set(&server_id, &input, &world, trusted).map_err(refusal)?;
        audience.extend(self.viewers_of(&input.project_id));
        self.emit(&ShareEvent { project_id: input.project_id.clone(), audience: Some(audience) });
        self.record_set_audit(&server_id, actor, &project, &before, trusted);
        Ok(self.sharing_view(&project))
    }

    fn audit_person(&self, member_id: Option<&str>) -> Value {
        match member_id {
            None => Value::Null,
            Some(id) => audit_name(id, &self.name_of(id).unwrap_or_else(|| id.to_owned())),
        }
    }

    fn record_set_audit(&self, server_id: &str, actor: &Actor, project: &Value, before: &Record, trusted: bool) {
        let after = self.store.get(server_id).projects.get(str_of(project, "id").unwrap_or_default()).cloned().unwrap_or_default();
        let project_name = audit_name(str_of(project, "id").unwrap_or_default(), str_of(project, "name").unwrap_or_default());
        let kind = |entry: &shares::Entry| if entry.chats.all { "all" } else { "picked" };
        let mut rows: Vec<(Option<String>, Option<shares::Entry>, Option<shares::Entry>)> =
            vec![(None, before.everyone.clone(), after.everyone.clone())];
        let mut ids: Vec<String> = before.members.iter().map(|(id, _)| id.clone()).collect();
        for (id, _) in after.members.iter() {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        for id in ids {
            rows.push((Some(id.clone()), before.members.get(&id).cloned(), after.members.get(&id).cloned()));
        }
        let mut changes: Vec<(Value, Option<String>)> = Vec::new();
        for (member_id, was, now) in rows {
            let member = self.audit_person(member_id.as_deref());
            match (was, now) {
                (None, Some(now)) => changes.push((
                    json!({ "kind": "project-shared", "project": project_name, "member": member, "level": now.level.as_str(), "chats": kind(&now) }),
                    None,
                )),
                (Some(_), None) => changes.push((json!({ "kind": "project-unshared", "project": project_name, "member": member }), None)),
                (Some(was), Some(now)) => {
                    if was.level != now.level {
                        changes.push((
                            json!({ "kind": "project-share-level", "project": project_name, "member": member, "from": was.level.as_str(), "to": now.level.as_str() }),
                            None,
                        ));
                    }
                    let chats_of = |entry: &shares::Entry| -> HashSet<String> {
                        if entry.chats.all { HashSet::new() } else { entry.chats.main.iter().chain(entry.chats.tasks.iter()).cloned().collect() }
                    };
                    let (was_chats, now_chats) = (chats_of(&was), chats_of(&now));
                    let added = now_chats.difference(&was_chats).count();
                    let removed = was_chats.difference(&now_chats).count();
                    if was.chats.all != now.chats.all || added > 0 || removed > 0 {
                        changes.push((
                            json!({ "kind": "project-share-chats", "project": project_name, "member": member, "chats": kind(&now), "added": added, "removed": removed }),
                            None,
                        ));
                    }
                }
                (None, None) => {}
            }
        }
        if trusted && !before.trusted_full_access {
            changes.push((json!({ "kind": "project-trust", "project": project_name }), None));
        }
        let person = audit_name(&actor.id, &self.name_of(&actor.id).unwrap_or_else(|| actor.id.clone()));
        self.audit.record(server_id, &person, changes);
    }

    /// `sharing/chats`.
    pub async fn list_share_chats(&self, actor: &Actor, input: &Value) -> Result<Value, ShareError> {
        let project_id = parse_id(input.get("projectId"), "projectId").map_err(ShareError::invalid)?;
        let cursor = match input.get("cursor") {
            None | Some(Value::Null) => None,
            Some(value) => Some(parse_cursor(value).map_err(ShareError::invalid)?),
        };
        let project = self.require_owner(actor, &project_id)?;
        let started = match self.server_id().map(|server_id| self.store.record(&server_id, &project_id)) {
            Some(RecordView::Record(record)) => record.started,
            _ => Default::default(),
        };
        let refs = self.backend.chat_refs(&project_id).await.map_err(failure_of)?;
        let mut rows: Vec<Value> = Vec::new();
        for agent_id in strings(&project, "agentIds") {
            rows.push(json!({ "agentId": agent_id, "taskId": null, "title": "", "updatedAt": null, "archived": false, "origin": "main", "startedBy": [] }));
            let mut threads: Vec<&ChatRef> = refs.iter().filter(|chat| chat.agent_id == agent_id).collect();
            threads.sort_by(|left, right| left.archived.cmp(&right.archived).then_with(|| right.updated_at.cmp(&left.updated_at)));
            for chat in threads {
                let by: Vec<&String> = started.iter().filter(|(_, row)| row.tasks.contains(&chat.task_id)).map(|(id, _)| id).collect();
                rows.push(json!({
                    "agentId": agent_id,
                    "taskId": chat.task_id,
                    "title": chat.title,
                    "updatedAt": chat.updated_at,
                    "archived": chat.archived,
                    "origin": chat.origin,
                    "startedBy": by,
                }));
            }
        }
        let offset = match cursor {
            None => 0,
            Some(cursor) => decode_offset(&cursor)?,
        };
        let page: Vec<Value> = rows.iter().skip(offset).take(shares::limits::CHATS_PAGE).cloned().collect();
        let next = offset + page.len();
        let next_cursor = (next < rows.len())
            .then(|| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(codebot_team::js::stringify(&json!({ "offset": next }))));
        Ok(json!({ "chats": page, "nextCursor": next_cursor, "total": rows.len() }))
    }

    /// `sharing/leave`.
    pub async fn leave(&self, actor: &Actor, project_id: &str) -> Result<(), ShareError> {
        let project = self.find(project_id);
        let (Some(server_id), Some(project)) = (self.server_id(), project) else {
            return Err(ShareError::key(400, "error.project.sharingNotShared"));
        };
        let audience = self.viewers_of(project_id);
        let world = self.world().await?;
        self.store.leave(&server_id, project_id, &actor.id, &world).map_err(refusal)?;
        self.emit(&ShareEvent { project_id: project_id.to_owned(), audience: Some(audience) });
        let name = self.name_of(&actor.id).unwrap_or_else(|| actor.id.clone());
        let person = audit_name(&actor.id, &name);
        let change = json!({
            "kind": "project-left",
            "project": audit_name(project_id, str_of(&project, "name").unwrap_or_default()),
            "member": person,
        });
        self.audit.record(&server_id, &person, vec![(change, None)]);
        Ok(())
    }

    /// Refuses at once when the person already started too many chats. Call it before the thread is made.
    pub fn require_room_to_start(&self, member: &Actor, project_id: &str, capability: bool) -> Result<(), ShareError> {
        let Some(server_id) = self.server_id() else { return Ok(()) };
        let RecordView::Record(record) = self.store.record(&server_id, project_id) else { return Ok(()) };
        let count = record.started.get(&member.id).map_or(0, |row| row.tasks.len());
        if count >= shares::limits::STARTED_PER_MEMBER && !self.access(member, project_id, capability).all_chats {
            return Err(ShareError::key(400, "error.project.sharingChatLimit"));
        }
        Ok(())
    }

    /// Records a chat that a sharee started, when a picked entry limits that person. It changes no entry.
    pub fn record_started(&self, member: &Actor, project_id: &str, task_id: &str) {
        let Some(server_id) = self.server_id() else { return };
        if member.admin() {
            return;
        }
        if self.store.add_started(&server_id, project_id, std::slice::from_ref(&member.id), task_id).is_err() {
            tracing::warn!(target: "project-sharing", "A started chat did not save.");
        }
    }

    /// The pages of `projects:list-chats` and `projects:search-chats` for a member who reads some chats.
    pub async fn read_chats(&self, channel: &str, payload: Value, readable: Readable) -> Result<Value, ServiceFailure> {
        self.backend.read_chats(channel, payload, readable).await
    }

    /// The chats of a project (for the counts of `projects/get`).
    pub async fn chat_refs(&self, project_id: &str) -> Result<Vec<ChatRef>, ServiceFailure> {
        self.backend.chat_refs(project_id).await
    }

    /// The state of the store for tests and the exposure.
    pub fn state(&self) -> Option<Arc<ServerState>> {
        match self.view() {
            View::State(state) => Some(state),
            View::Damaged => None,
        }
    }
}

/// The readable chats of one project.
pub enum ReadableTasks {
    All,
    Some(HashSet<String>),
}

fn parse_id(value: Option<&Value>, field: &str) -> Result<String, Invalid> {
    match value.and_then(Value::as_str) {
        Some(text) if !text.trim().is_empty() => {
            if text.encode_utf16().count() > shares::limits::IDENTIFIER { Err(format!("{field} is too long.").into()) } else { Ok(text.to_owned()) }
        }
        _ => Err(format!("{field} is required.").into()),
    }
}

fn parse_cursor(value: &Value) -> Result<String, Invalid> {
    let cursor = parse_id(Some(value), "cursor")?;
    if cursor.encode_utf16().count() > shares::limits::CURSOR {
        return Err("cursor is too long.".into());
    }
    Ok(cursor)
}

fn decode_offset(cursor: &str) -> Result<usize, ShareError> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(cursor.trim_end_matches('=')).ok();
    let parsed: Option<Value> = bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok());
    match parsed.as_ref().and_then(|value| value.get("offset")).and_then(Value::as_u64) {
        Some(offset) => Ok(offset as usize),
        None => Err(ShareError::key(400, "error.project.cursorInvalid")),
    }
}

/// The `{ projectId }` of `sharing/get` and `sharing/leave`; the older project routes send the id alone. Both are read.
pub fn sharing_project_id(input: &Value) -> Result<String, ShareError> {
    let value = if input.is_object() { input.get("projectId") } else { Some(input) };
    parse_id(value, "projectId").map_err(ShareError::invalid)
}
