//! `agentFolders` (`IPC_ENDPOINTS.agentFolders`): the extra folders of an agent and the folders it must not change.
//! The service is `createAgentFolders` of `src/main/agent-folders.ts`; the channels are `agent-folder-handlers.ts`.
//! The same service answers the team API of this computer for other computers (`list`, `add`, `remove`, `exclude`,
//! `include`, `browse`).
//!
//! The agents come from the agent service (`AppServices::agents`: `listAgents`, `updateAgent`, `sharedRoot`); a
//! change of an agent's folders is an `updateAgent`, which saves it and tells the app. A scoped channel for another
//! server goes to that server (`remote`).
use crate::collate::FolderOrder;
use crate::folders::{
    CreateRefusal, agent_folder_coverage, coverage, create_subfolder, folder_inside, home_dir, is_directory, is_protected_folder, real_folder,
    subfolders, unix_volumes, user_name, volume_holders, windows_volumes,
};
use crate::inputs::{self, AgentFolderInput, ChooseAgentFolder};
use crate::ports::{FolderPicker, MemberFolders, ProjectContexts, folder_dialog, no_member_folders};
use crate::remote::{self, AGENT_FOLDER_LIMIT, BROWSE_LIMIT};
use crate::serial::OneAtATime;
use crate::{blocking, node_path, spawned, texts};
use codebot_app_services::{AppServices, Decoder, ServiceError};
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const LIST: &str = "agent:folders:list";
pub const CHOOSE: &str = "agent:folders:choose";
pub const ADD: &str = "agent:folders:add";
pub const REMOVE: &str = "agent:folders:remove";
pub const CHOOSE_EXCLUSION: &str = "agent:folders:exclusions:choose";
pub const ADD_EXCLUSION: &str = "agent:folders:exclusions:add";
pub const REMOVE_EXCLUSION: &str = "agent:folders:exclusions:remove";
pub const BROWSE: &str = "agent:folders:browse";
pub const CREATE: &str = "agent:folders:create";

/// The request channels, in the order of the contract.
pub const METHODS: [&str; 9] =
    [LIST, CHOOSE, ADD, REMOVE, CHOOSE_EXCLUSION, ADD_EXCLUSION, REMOVE_EXCLUSION, BROWSE, CREATE];
/// The scoped channels; each answers for another server itself.
pub const SCOPED: [&str; 7] = [LIST, ADD, REMOVE, ADD_EXCLUSION, REMOVE_EXCLUSION, BROWSE, CREATE];

/// The references of the errors of `create_folder`: a name that exists, and a refused name or place.
pub const FOLDER_NAME_TAKEN_CODE: &str = "code/folder-name-taken";
pub const FOLDER_REFUSED_CODE: &str = "code/folder-refused";

/// `VOLUMES_TTL_MS`.
const VOLUMES_TTL: Duration = Duration::from_millis(30_000);

/// `LOCAL_SERVER_ID`.
pub const LOCAL_SERVER_ID: &str = "local";

/// The volumes of the folder browser (`volumes()`); tests give their own. Blocks.
pub type VolumeSource = Arc<dyn Fn(&FolderOrder) -> Vec<Value> + Send + Sync>;

/// `volumes()` of this system.
pub fn system_volumes() -> VolumeSource {
    Arc::new(|order| {
        if cfg!(windows) {
            windows_volumes()
        } else {
            unix_volumes(&volume_holders(cfg!(target_os = "macos"), &user_name()), order)
        }
    })
}

pub struct AgentFoldersConfig {
    pub services: AppServices,
    /// The app data folder (`userDataPath`).
    pub user_data: String,
    /// The home folder of the browser; `None`: `os.homedir()` at each call.
    pub home: Option<String>,
    pub member_folders: MemberFolders,
    pub projects: Arc<ProjectContexts>,
    pub picker: Arc<FolderPicker>,
    /// The locale of the browser's order (`localeCompare` with the default locale); `None`: the root order.
    pub collation_locale: Option<String>,
    pub volumes: VolumeSource,
}

impl AgentFoldersConfig {
    pub fn new(services: AppServices, user_data: impl Into<String>) -> Self {
        Self {
            services,
            user_data: user_data.into(),
            home: None,
            member_folders: no_member_folders(),
            projects: Arc::default(),
            picker: Arc::default(),
            collation_locale: None,
            volumes: system_volumes(),
        }
    }
}

pub struct AgentFolders {
    services: AppServices,
    user_data: String,
    home: Option<String>,
    member_folders: MemberFolders,
    projects: Arc<ProjectContexts>,
    picker: Arc<FolderPicker>,
    order: Arc<FolderOrder>,
    volumes: VolumeSource,
    disks: tokio::sync::Mutex<Option<(Instant, Vec<Value>)>>,
    serial: OneAtATime,
}

fn text_of(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// A list of paths (`agent.additionalFolders ?? []`).
fn strings_of(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// `lockEnforced(agent)`: the level of the agent's project when it names one, else `access === "workspace"`.
pub fn lock_enforced(agent: &Value, project: Option<&Value>) -> bool {
    const LEVELS: [&str; 4] = ["strict", "normal", "edit", "open"];
    let level = project.and_then(|project| project.get("accessLevel")).and_then(Value::as_str);
    match level.filter(|level| LEVELS.contains(level)) {
        Some(level) => level != "open",
        None => agent.get("access").and_then(Value::as_str) == Some("workspace"),
    }
}

fn refused(path: &str, refusal: &str, list: Value) -> Value {
    json!({ "outcome": "refused", "path": path, "refusal": refusal, "list": list })
}

impl AgentFolders {
    pub fn new(config: AgentFoldersConfig) -> Arc<Self> {
        Arc::new(Self::build(config))
    }

    /// The service itself (for `Context::shared`, which keeps it in an `Arc`).
    pub fn build(config: AgentFoldersConfig) -> Self {
        Self {
            services: config.services,
            user_data: config.user_data,
            home: config.home,
            member_folders: config.member_folders,
            projects: config.projects,
            picker: config.picker,
            order: Arc::new(FolderOrder::new(config.collation_locale.as_deref())),
            volumes: config.volumes,
            disks: tokio::sync::Mutex::new(None),
            serial: OneAtATime::default(),
        }
    }

    /// `requireAgent(agentId)`: the agent's `AgentSummary`, or "Unknown agent.".
    pub async fn require_agent(&self, agent_id: &str) -> Result<Value, ServiceError> {
        let agents = self.services.agents().list_agents().await?;
        agents
            .into_iter()
            .find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id))
            .ok_or_else(|| ServiceError::new(texts::UNKNOWN_AGENT))
    }

    /// `listAgents()`.
    pub async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        self.services.agents().list_agents().await
    }

    async fn shared_root(&self) -> Result<String, ServiceError> {
        Ok(self.services.agents().shared_root().await?.to_string_lossy().into_owned())
    }

    /// `list(agent)`: `{ workspace, shared, folders: [{ path, found }], excluded }`.
    async fn list_of(&self, agent: &Value) -> Result<Value, ServiceError> {
        let shared_root = self.shared_root().await?;
        let folders = agent.get("additionalFolders").and_then(Value::as_array).cloned().unwrap_or_default();
        let workspace = text_of(agent, "workspacePath");
        let excluded =
            agent.get("excludedFolders").filter(|value| !value.is_null()).cloned().unwrap_or_else(|| json!([]));
        Ok(blocking(move || {
            let folders: Vec<Value> = folders
                .into_iter()
                .map(|path| {
                    let found = path.as_str().is_some_and(is_directory);
                    json!({ "path": path, "found": found })
                })
                .collect();
            json!({ "workspace": real_folder(&workspace), "shared": real_folder(&shared_root), "folders": folders, "excluded": excluded })
        })
        .await)
    }

    /// `list(agentId)`.
    pub async fn list(&self, agent_id: &str) -> Result<Value, ServiceError> {
        let agent = self.require_agent(agent_id).await?;
        self.list_of(&agent).await
    }

    /// `save` and `saveExcluded`: `updateAgent({ agentId, <field>: folders })`, then the list of the saved agent.
    async fn save(&self, agent_id: &str, field: &str, folders: Vec<String>) -> Result<Value, ServiceError> {
        let mut input = serde_json::Map::new();
        input.insert("agentId".into(), Value::from(agent_id));
        input.insert(field.into(), Value::from(folders));
        let updated = self.services.agents().update_agent(Value::Object(input), None, false).await?;
        self.list_of(&updated).await
    }

    async fn add_now(&self, agent_id: &str, picked: &str, replace: Option<&str>) -> Result<Value, ServiceError> {
        let agent = self.require_agent(agent_id).await?;
        let current = strings_of(&agent, "additionalFolders");
        let others: Vec<String> = current.iter().filter(|folder| Some(folder.as_str()) != replace).cloned().collect();
        let probe = picked.to_owned();
        if !blocking(move || is_directory(&probe)).await {
            return Ok(refused(picked, "missing", self.list_of(&agent).await?));
        }
        let shared_root = self.shared_root().await?;
        let project = self.projects.context_of(&text_of(&agent, "id"));
        let enforced = lock_enforced(&agent, project.as_ref());
        let (picked_path, workspace_path, user_data) =
            (picked.to_owned(), text_of(&agent, "workspacePath"), self.user_data.clone());
        let candidates = others.clone();
        let (path, verdict) = blocking(move || {
            let path = real_folder(&picked_path);
            let workspace = real_folder(&workspace_path);
            let shared = real_folder(&shared_root);
            let project_folders: Vec<String> = project
                .as_ref()
                .map(|project| strings_of(project, "folders").iter().map(|folder| real_folder(folder)).collect())
                .unwrap_or_default();
            let covering_workspace = match &project {
                Some(project) => real_folder(&text_of(project, "workspace")),
                None => workspace.clone(),
            };
            let shared_reach = if project.is_some() && enforced { None } else { Some(shared.as_str()) };
            let reached: Vec<String> = project_folders.into_iter().chain(candidates).collect();
            if let Some(coverage) = agent_folder_coverage(&path, &covering_workspace, shared_reach, &reached) {
                return (path, Err(coverage));
            }
            let protected = is_protected_folder(&path, &[workspace, shared], &shared_root, &user_data);
            (path, Ok(protected))
        })
        .await;
        match verdict {
            Err(coverage) => {
                let list = self.list_of(&agent).await?;
                return Ok(json!({ "outcome": "covered", "path": path, "coverage": coverage, "list": list }));
            }
            Ok(true) => return Ok(refused(&path, "protected", self.list_of(&agent).await?)),
            Ok(false) => {}
        }
        let kept: Vec<String> = others.iter().filter(|folder| !folder_inside(&path, folder)).cloned().collect();
        if kept.len() >= AGENT_FOLDER_LIMIT {
            return Ok(refused(&path, "limit", self.list_of(&agent).await?));
        }
        let replacing = replace.is_some_and(|replace| current.iter().any(|folder| folder == replace));
        let next: Vec<String> = if replacing {
            current
                .iter()
                .filter_map(|folder| match Some(folder.as_str()) == replace {
                    true => Some(path.clone()),
                    false => kept.contains(folder).then(|| folder.clone()),
                })
                .collect()
        } else {
            kept.iter().cloned().chain([path.clone()]).collect()
        };
        let list = self.save(agent_id, "additionalFolders", next).await?;
        if replacing {
            return Ok(json!({ "outcome": "replaced", "path": path, "list": list }));
        }
        let replaced: Vec<String> = others.into_iter().filter(|folder| !kept.contains(folder)).collect();
        Ok(json!({ "outcome": "added", "path": path, "replaced": replaced, "list": list }))
    }

    /// `effectiveAgentFolders(agent)`: the project's folders, the agent's own and those of its channels, each once.
    async fn effective_folders(&self, agent: &Value) -> Result<Vec<String>, ServiceError> {
        let id = text_of(agent, "id");
        let project = self.projects.context_of(&id).map(|project| strings_of(&project, "folders")).unwrap_or_default();
        let member_folders = Arc::clone(&self.member_folders);
        let channels = blocking(move || member_folders(&id)).await?;
        let mut folders: Vec<String> = Vec::new();
        for folder in project.into_iter().chain(strings_of(agent, "additionalFolders")).chain(channels) {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
        Ok(folders)
    }

    async fn exclude_now(&self, agent_id: &str, picked: &str) -> Result<Value, ServiceError> {
        let agent = self.require_agent(agent_id).await?;
        let probe = picked.to_owned();
        if !blocking(move || is_directory(&probe)).await {
            return Ok(refused(picked, "missing", self.list_of(&agent).await?));
        }
        let picked_path = picked.to_owned();
        let path = blocking(move || real_folder(&picked_path)).await;
        let current = self.list_of(&agent).await?;
        let mut roots = vec![text_of(&current, "workspace"), text_of(&current, "shared")];
        roots.extend(self.effective_folders(&agent).await?);
        if roots.contains(&path) {
            return Ok(refused(&path, "root", current));
        }
        if !roots.iter().filter(|root| !root.is_empty()).any(|root| folder_inside(root, &path)) {
            return Ok(refused(&path, "outside", current));
        }
        let excluded = strings_of(&current, "excluded");
        if let Some(folder) = coverage(&path, &excluded) {
            return Ok(json!({ "outcome": "covered", "path": path, "folder": folder, "list": current }));
        }
        let kept: Vec<String> = excluded.iter().filter(|folder| !folder_inside(&path, folder)).cloned().collect();
        if kept.len() >= AGENT_FOLDER_LIMIT {
            return Ok(refused(&path, "limit", current));
        }
        let replaced: Vec<String> = excluded.iter().filter(|folder| !kept.contains(folder)).cloned().collect();
        let list = self.save(agent_id, "excludedFolders", kept.into_iter().chain([path.clone()]).collect()).await?;
        Ok(json!({ "outcome": "excluded", "path": path, "replaced": replaced, "list": list }))
    }

    /// W-17: the check of a renderer call (the registered channel), before [`Self::call`]; the parity replays of the
    /// Electron services call [`Self::call`] itself.
    pub async fn gate(&self, method: &str, params: &Value) -> Result<(), ServiceError> {
        if method != ADD {
            return Ok(());
        }
        let Ok((server_id, payload)) = inputs::agent_request(params) else { return Ok(()) };
        let Ok(input) = inputs::add_agent_folder(payload) else { return Ok(()) };
        if server_id != LOCAL_SERVER_ID {
            return Ok(());
        }
        self.require_granted(&input.agent_id, &input.path).await
    }

    /// W-17: a folder that the renderer adds must be one that the main side handed out (a file id of a drop, approved
    /// by the shell) or one inside what the agent already reaches: its workspace, its folders, the folders of its
    /// project and of its channels.
    async fn require_granted(&self, agent_id: &str, path: &str) -> Result<(), ServiceError> {
        if codebot_app_services::path_grants::take_approval(std::path::Path::new(path)) {
            return Ok(());
        }
        let agent = self.require_agent(agent_id).await?;
        let mut roots = self.effective_folders(&agent).await?;
        roots.push(text_of(&agent, "workspacePath"));
        let path = path.to_owned();
        let inside = blocking(move || {
            let real = real_folder(&path);
            roots.iter().filter(|root| !root.is_empty()).any(|root| folder_inside(&real_folder(root), &real))
        })
        .await;
        if inside { Ok(()) } else { Err(ServiceError::new(texts::NOT_GRANTED)) }
    }

    /// `add(agentId, picked, replace?)`, one change of an agent at a time.
    pub async fn add(
        self: &Arc<Self>,
        agent_id: &str,
        picked: &str,
        replace: Option<&str>,
    ) -> Result<Value, ServiceError> {
        let (this, id, picked, replace) =
            (Arc::clone(self), agent_id.to_owned(), picked.to_owned(), replace.map(str::to_owned));
        self.serial.run(agent_id, async move { this.add_now(&id, &picked, replace.as_deref()).await }).await
    }

    /// `remove(agentId, path)`.
    pub async fn remove(self: &Arc<Self>, agent_id: &str, path: &str) -> Result<Value, ServiceError> {
        self.drop_from(agent_id, path, "additionalFolders", "removed").await
    }

    /// `exclude(agentId, picked)`.
    pub async fn exclude(self: &Arc<Self>, agent_id: &str, picked: &str) -> Result<Value, ServiceError> {
        let (this, id, picked) = (Arc::clone(self), agent_id.to_owned(), picked.to_owned());
        self.serial.run(agent_id, async move { this.exclude_now(&id, &picked).await }).await
    }

    /// `include(agentId, path)`.
    pub async fn include(self: &Arc<Self>, agent_id: &str, path: &str) -> Result<Value, ServiceError> {
        self.drop_from(agent_id, path, "excludedFolders", "included").await
    }

    /// `remove` and `include`: the path leaves the list (when it is there).
    async fn drop_from(
        self: &Arc<Self>,
        agent_id: &str,
        path: &str,
        field: &'static str,
        outcome: &'static str,
    ) -> Result<Value, ServiceError> {
        let (this, id, path) = (Arc::clone(self), agent_id.to_owned(), path.to_owned());
        self.serial
            .run(agent_id, async move {
                let agent = this.require_agent(&id).await?;
                let folders = strings_of(&agent, field);
                let list = if folders.contains(&path) {
                    this.save(&id, field, folders.into_iter().filter(|folder| *folder != path).collect()).await?
                } else {
                    this.list_of(&agent).await?
                };
                Ok(json!({ "outcome": outcome, "path": path, "list": list }))
            })
            .await
    }

    async fn current_volumes(&self) -> Vec<Value> {
        let mut disks = self.disks.lock().await;
        if let Some((at, list)) = disks.as_ref()
            && at.elapsed() <= VOLUMES_TTL
        {
            return list.clone();
        }
        let at = Instant::now();
        let (volumes, order) = (Arc::clone(&self.volumes), Arc::clone(&self.order));
        let list = blocking(move || volumes(&order)).await;
        *disks = Some((at, list.clone()));
        list
    }

    /// `browse(path)`: the subfolders of a folder of this computer (`null`: the home folder) for another computer's
    /// folder browser, or `None` when the folder cannot be read.
    pub async fn browse(&self, path: Option<&str>) -> Option<Value> {
        let home = self.home.clone().unwrap_or_else(home_dir);
        let (start, order) = (path.map_or_else(|| home.clone(), str::to_owned), Arc::clone(&self.order));
        let listed = blocking(move || {
            let folder = real_folder(&start);
            subfolders(&folder, &order).map(|names| (folder, names, real_folder(&home)))
        })
        .await;
        let (folder, names, home) = listed?;
        let parent = node_path::dirname(&folder);
        let entries: Vec<Value> = names
            .iter()
            .take(BROWSE_LIMIT)
            .map(|name| json!({ "name": name, "path": node_path::join(&[&folder, name]) }))
            .collect();
        let parent_path = if parent == folder { Value::Null } else { Value::from(parent) };
        Some(json!({
            "path": folder,
            "parentPath": parent_path,
            "entries": entries,
            "truncated": names.len() > BROWSE_LIMIT,
            "home": home,
            "volumes": self.current_volumes().await,
        }))
    }

    /// Makes the empty folder `name` in `parent` for another computer's folder browser and returns its listing. The
    /// app's data and the agents' folder take no new folder.
    pub async fn create_folder(&self, parent: &str, name: &str) -> Result<Value, ServiceError> {
        let closed = vec![node_path::dirname(&self.shared_root().await?), self.user_data.clone()];
        let (parent, name) = (parent.to_owned(), name.to_owned());
        let refused = || ServiceError::with_reference(texts::FOLDER_CREATE_REFUSED, FOLDER_REFUSED_CODE);
        let path = blocking(move || create_subfolder(&parent, &name, &closed)).await.map_err(|refusal| match refusal {
            CreateRefusal::Name => ServiceError::with_reference(texts::FOLDER_NAME_INVALID, FOLDER_REFUSED_CODE),
            CreateRefusal::Taken => ServiceError::with_reference(texts::FOLDER_NAME_TAKEN, FOLDER_NAME_TAKEN_CODE),
            CreateRefusal::Place => refused(),
        })?;
        self.browse(Some(&path)).await.ok_or_else(refused)
    }

    async fn choose(self: &Arc<Self>, input: ChooseAgentFolder) -> Result<Value, ServiceError> {
        let agent = self.require_agent(&input.agent_id).await?;
        let title = texts::interpolate(texts::DIALOG_CHOOSE_AGENT_FOLDER, &[("agent", &text_of(&agent, "name"))]);
        let default_path = input.replace.as_deref().map(|replace| node_path::join(&[replace, ".."]));
        let options = folder_dialog(&title, true, default_path.as_deref());
        match self.picker.pick(self.services.shell(), options).await? {
            None => Ok(json!({ "outcome": "cancelled", "list": self.list(&input.agent_id).await? })),
            Some(picked) => self.add(&input.agent_id, &picked, input.replace.as_deref()).await,
        }
    }

    async fn choose_exclusion(self: &Arc<Self>, agent_id: &str) -> Result<Value, ServiceError> {
        let agent = self.require_agent(agent_id).await?;
        let title = texts::interpolate(texts::DIALOG_CHOOSE_AGENT_EXCLUSION, &[("agent", &text_of(&agent, "name"))]);
        // `agent.additionalFolders?.[0] ?? agent.workspacePath`.
        let first = agent.get("additionalFolders").and_then(|folders| folders.get(0)).filter(|first| !first.is_null());
        let default_path = first.or_else(|| agent.get("workspacePath")).and_then(Value::as_str);
        let options = folder_dialog(&title, false, default_path);
        match self.picker.pick(self.services.shell(), options).await? {
            None => Ok(json!({ "outcome": "cancelled", "list": self.list(agent_id).await? })),
            Some(picked) => self.exclude(agent_id, &picked).await,
        }
    }

    async fn remote(&self, server_id: &str, route: &str, body: Value, decode: Decoder) -> Result<Value, ServiceError> {
        let unsupported = texts::AGENT_FOLDERS_UNSUPPORTED;
        remote::request(&self.services, server_id, remote::AGENT_FOLDERS_CAPABILITY, unsupported, route, body, decode)
            .await
    }

    /// `remove`, `exclude` and `include` with an `AgentFolderInput`: here, or on the other server.
    async fn folder_change(
        self: &Arc<Self>,
        server_id: &str,
        method: &str,
        input: AgentFolderInput,
    ) -> Result<Value, ServiceError> {
        let local = server_id == LOCAL_SERVER_ID;
        match method {
            REMOVE if local => self.remove(&input.agent_id, &input.path).await,
            REMOVE => {
                self.remote(
                    server_id,
                    remote::AGENT_FOLDERS_REMOVE,
                    input.to_value(),
                    remote::decode_agent_folder_change,
                )
                .await
            }
            ADD_EXCLUSION if local => self.exclude(&input.agent_id, &input.path).await,
            ADD_EXCLUSION => {
                self.remote(
                    server_id,
                    remote::AGENT_FOLDERS_EXCLUDE,
                    input.to_value(),
                    remote::decode_agent_exclusion_change,
                )
                .await
            }
            _ if local => self.include(&input.agent_id, &input.path).await,
            _ => {
                self.remote(
                    server_id,
                    remote::AGENT_FOLDERS_INCLUDE,
                    input.to_value(),
                    remote::decode_agent_exclusion_change,
                )
                .await
            }
        }
    }

    /// One call of a channel of the group, with the renderer's argument as `params`.
    pub async fn call(self: &Arc<Self>, method: &str, params: &Value) -> Result<Value, ServiceError> {
        match method {
            CHOOSE => self.choose(inputs::choose_agent_folder(Some(params))?).await,
            CHOOSE_EXCLUSION => self.choose_exclusion(&inputs::agent_id(Some(params))?).await,
            LIST | ADD | REMOVE | ADD_EXCLUSION | REMOVE_EXCLUSION | BROWSE | CREATE => {
                let (server_id, payload) = inputs::agent_request(params)?;
                let local = server_id == LOCAL_SERVER_ID;
                match method {
                    LIST => {
                        let agent_id = inputs::agent_id(payload)?;
                        if local {
                            return self.list(&agent_id).await;
                        }
                        let body = json!({ "agentId": agent_id });
                        self.remote(&server_id, remote::AGENT_FOLDERS_READ, body, remote::decode_agent_folder_list)
                            .await
                    }
                    ADD => {
                        let input = inputs::add_agent_folder(payload)?;
                        if local {
                            return self.add(&input.agent_id, &input.path, input.replace.as_deref()).await;
                        }
                        self.remote(
                            &server_id,
                            remote::AGENT_FOLDERS_ADD,
                            input.to_value(),
                            remote::decode_agent_folder_change,
                        )
                        .await
                    }
                    BROWSE => {
                        let input = inputs::browse_agent_folders(payload)?;
                        if local {
                            return Err(ServiceError::new(texts::FOLDER_UNAVAILABLE));
                        }
                        let body = json!({ "agentId": input.id, "path": input.path });
                        self.remote(&server_id, remote::AGENT_FOLDERS_BROWSE, body, remote::decode_agent_folder_browse)
                            .await
                    }
                    CREATE => {
                        let input = inputs::create_host_folder(payload)?;
                        if local {
                            return Err(ServiceError::new(texts::FOLDER_UNAVAILABLE));
                        }
                        remote::request(
                            &self.services,
                            &server_id,
                            remote::AGENT_FOLDER_CREATE_CAPABILITY,
                            texts::FOLDER_CREATE_UNSUPPORTED,
                            remote::AGENT_FOLDER_CREATE,
                            json!({ "agentId": input.agent_id, "path": input.path, "name": input.name }),
                            remote::decode_agent_folder_browse,
                        )
                        .await
                    }
                    _ => self.folder_change(&server_id, method, inputs::agent_folder(payload)?).await,
                }
            }
            other => Err(ServiceError::new(format!("No handler for {other}."))),
        }
    }
}

/// Registers the channels of the group. Each call runs to its end even when its caller goes away (as an Electron
/// handler's promise).
pub fn register(registry: &mut Registry, folders: &Arc<AgentFolders>) {
    for method in METHODS {
        let folders = Arc::clone(folders);
        registry.register(method, move |call| {
            let folders = Arc::clone(&folders);
            spawned(async move {
                folders.gate(&call.method, &call.params).await?;
                folders.call(&call.method, &call.params).await
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_level_of_an_agent() {
        let open = json!({ "id": "a", "access": "full" });
        let locked = json!({ "id": "a", "access": "workspace" });
        assert!(!lock_enforced(&open, None));
        assert!(lock_enforced(&locked, None));
        assert!(lock_enforced(&open, Some(&json!({ "accessLevel": "edit" }))));
        assert!(!lock_enforced(&locked, Some(&json!({ "accessLevel": "open" }))));
        assert!(lock_enforced(&locked, Some(&json!({ "accessLevel": "unknown" }))));
    }

    #[test]
    fn the_channel_names_are_those_of_the_contract() {
        let contract = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/contracts/src/ipc-endpoints.ts"
        ))
        .unwrap();
        for method in METHODS {
            assert!(contract.contains(&format!("\"{method}\"")), "{method}");
        }
    }
}
