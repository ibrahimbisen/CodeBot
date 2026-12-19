//! The app channels of projects, workflows, routine results and the routine feed for an app without a TypeScript main
//! process (the Tauri shell): the local branch of `project-handlers.ts`, `workflow-handlers.ts`,
//! `routine-result-handlers.ts` and `routine-feed-handlers.ts`, with Electron's results, error texts and references,
//! events and their order, and stored data.
//!
//! The core makes one [`WorkflowApp`] when it knows the app data folder and calls [`register`]. Each channel module
//! exports `METHODS` (the renderer channels it answers) and `EVENTS`; [`renderer_may_call`] and
//! [`renderer_may_receive`] are their union. Internal methods (for the shell's dialogs) start with `workflows:app.`.
//!
//! The other services (agent service, host) come from `codebot_app_services::AppServices` at each call.
pub mod agents;
pub mod contracts;
pub mod db;
pub mod fail;
pub mod files;
pub mod js;
pub mod projects;
pub mod routine_feed;
pub mod routine_results;
pub mod text;
pub mod workflows;

use agents::ServiceAgents;
use codebot_app_services::AppServices;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, CallResult, EventSink, Registry};
use codebot_db::endpoints::MainDb;
use db::Database;
use fail::{Failure, Outcome};
use projects::service::{ProjectService, SharedProjects};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};

const MODULES: &[&[&str]] =
    &[
    projects::METHODS,
    projects::SHARING_METHODS,
    projects::SHELL_METHODS,
    routine_results::METHODS,
    routine_feed::METHODS,
];
const EVENT_MODULES: &[&[&str]] = &[projects::EVENTS, routine_results::EVENTS, routine_feed::EVENTS];
const INTERNAL: &[&str] = &[projects::FOLDER_DIALOG, projects::CHECK_FOLDER];

/// Every app channel of this crate.
pub fn renderer_methods() -> impl Iterator<Item = &'static str> {
    MODULES.iter().flat_map(|methods| methods.iter().copied())
}

/// Every app event of this crate.
pub fn renderer_events() -> impl Iterator<Item = &'static str> {
    EVENT_MODULES.iter().flat_map(|events| events.iter().copied())
}

/// True when this crate answers the app channel `method` (the Tauri shell's allow-list).
pub fn renderer_may_call(method: &str) -> bool {
    renderer_methods().any(|name| name == method)
}

/// True when `event` is an app event of this crate.
pub fn renderer_may_receive(event: &str) -> bool {
    renderer_events().any(|name| name == event)
}

pub struct WorkflowAppConfig {
    /// The app data folder (`app.getPath("userData")`).
    pub user_data: PathBuf,
    /// The app version, for the first open of `codebot.db`.
    pub app_version: Option<String>,
    /// The one database of the process.
    pub db: Arc<MainDb>,
    pub services: AppServices,
    /// Sends an app event to the app windows outside of a call (Electron's `sendToRenderer`): the events of agent
    /// events and of `#settle`.
    pub emit: Emit,
}

/// Sends one app event (name, payload) to the app windows.
pub type Emit = Arc<dyn Fn(&'static str, Value) + Send + Sync>;

pub struct WorkflowApp {
    db: Database,
    services: AppServices,
    agents: Arc<ServiceAgents>,
    shared: Arc<RwLock<SharedProjects>>,
    projects: Mutex<Option<ProjectService>>,
    emit: Emit,
    runtime: tokio::runtime::Handle,
    /// One call or wake at a time, with its events: the order of a single-threaded main process.
    turn: tokio::sync::Mutex<()>,
    wake_pending: AtomicBool,
    manual_wakes: AtomicBool,
    stopped: AtomicBool,
    /// A folder dialog is open (`picking` of folder-dialog.ts).
    picking: Arc<AtomicBool>,
    /// The app's one folder dialog (`pickFolder`), when the core shares it with other groups.
    picker: RwLock<Option<PickFolder>>,
    /// [`WorkflowApp::set_observer`].
    observer: RwLock<Option<Emit>>,
    /// [`WorkflowApp::set_local_sharing`].
    sharing: RwLock<Option<LocalSharing>>,
}

/// The sharing requests of the local server (`ProjectSharingOperations`): the channel and its checked payload, for
/// the person at this computer (the server owner). The core gives it; without it the request fails with
/// `error.project.serverTooOld`.
pub type LocalSharing = Arc<
    dyn Fn(&'static str, Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Outcome<Value>> + Send>>
        + Send
        + Sync,
>;

/// `pickFolder(mainWindow, options)` of the app: the chosen folder, or `None` when the user cancelled or another folder
/// dialog of the app is open. The core gives the one picker of the app (`codebot_workspace_app::ports::FolderPicker`).
pub type PickFolder = Arc<dyn Fn(Value) -> PickFuture + Send + Sync>;
/// The answer of a [`PickFolder`].
pub type PickFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<String>, codebot_app_services::ServiceError>> + Send>>;

/// Ends a folder dialog when its call ends, also when the call stops before the answer.
struct Picking(Arc<AtomicBool>);

impl Drop for Picking {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// What other services read from the projects without waiting for a project call (`project-context.ts`).
#[derive(Clone)]
pub struct ProjectContexts {
    shared: Arc<RwLock<SharedProjects>>,
    db: Database,
}

impl ProjectContexts {
    fn read<T>(&self, work: impl FnOnce(&SharedProjects) -> T) -> T {
        work(&self.shared.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// `agentProjectContext(agentId)`: `{ projectId, projectName, mainFolder, workspace, folders, accessLevel,
    /// replyRule, instructions }` of the agent's project, or none.
    pub fn agent_project_context(&self, agent_id: &str) -> Option<Value> {
        self.read(|shared| shared.context_of(agent_id))
    }

    /// `chatRuntime(agentId, taskId)`: the runtime chosen for a project chat, or `null`.
    pub fn chat_runtime(&self, agent_id: &str, task_id: &str) -> Value {
        let queries = projects::queries::ProjectChatQueries::new(self.db.clone());
        queries.chat(agent_id, task_id).ok().flatten().map_or(Value::Null, |row| row.settings.runtime)
    }

    /// `projectProviderUse.block(agentId, provider, accountId)`: the refusal text when the agent's project turns the
    /// provider or the account off. `globally_on` is `providerGloballyOn(provider)` of the caller.
    pub fn provider_block(&self, agent_id: &str, provider: &str, account_id: Option<&str>, globally_on: bool) -> Option<String> {
        self.read(|shared| shared.provider_block(agent_id, provider, account_id, globally_on))
    }

    /// `projectProviderUse.forcesOn(agentId, provider)`.
    pub fn forces_on(&self, agent_id: &str, provider: &str) -> bool {
        self.read(|shared| shared.forces_on(agent_id, provider))
    }

    /// `projectProviderUse.accountOn(agentId, provider, accountId)`.
    pub fn account_on(&self, agent_id: &str, provider: &str, account_id: Option<&str>) -> bool {
        self.read(|shared| shared.account_on(agent_id, provider, account_id))
    }
}

/// Events to send, in order: `(event name, payload)`.
pub type Emitted = Vec<(&'static str, Value)>;

impl WorkflowApp {
    /// Must be called inside a tokio runtime. Nothing opens before the first call.
    pub fn new(config: WorkflowAppConfig) -> Arc<Self> {
        let db = Database::new(config.db, config.user_data.clone(), config.app_version);
        let app = Arc::new(Self {
            shared: ProjectService::shared_state(&config.user_data),
            db,
            agents: Arc::new(ServiceAgents::new(config.services.clone())),
            services: config.services,
            projects: Mutex::new(None),
            emit: config.emit,
            runtime: tokio::runtime::Handle::current(),
            turn: tokio::sync::Mutex::new(()),
            wake_pending: AtomicBool::new(false),
            manual_wakes: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            picking: Arc::new(AtomicBool::new(false)),
            picker: RwLock::new(None),
            observer: RwLock::new(None),
            sharing: RwLock::new(None),
        });
        let weak = Arc::downgrade(&app);
        app.agents.set_wake(Arc::new(move || {
            if let Some(app) = weak.upgrade() {
                app.schedule_wake();
            }
        }));
        app
    }

    /// Uses the app's one folder dialog for `projects:choose-folder` (one folder dialog of the app at a time).
    pub fn set_folder_picker(&self, picker: PickFolder) {
        *self.picker.write().unwrap_or_else(PoisonError::into_inner) = Some(picker);
    }

    /// Answers the sharing requests of the local server.
    pub fn set_local_sharing(&self, sharing: LocalSharing) {
        *self.sharing.write().unwrap_or_else(PoisonError::into_inner) = Some(sharing);
    }

    pub fn project_contexts(&self) -> ProjectContexts {
        ProjectContexts { shared: Arc::clone(&self.shared), db: self.db.clone() }
    }

    /// `projects.stop()` (teardown): no more agent events are handled.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    /// Runs `work` on the project service (made and started at the first call). Blocks: call it on a blocking thread.
    fn with_projects<T>(&self, work: impl FnOnce(&mut ProjectService) -> Outcome<T>) -> (Outcome<T>, Emitted, bool) {
        let mut slot = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            let made = self.db.open().and_then(|()| {
                ProjectService::new(self.db.clone(), Arc::clone(&self.agents) as _, Arc::clone(&self.shared))
            });
            match made {
                Ok(service) => *slot = Some(service),
                Err(error) => return (Err(error), Vec::new(), false),
            }
        }
        let Some(service) = slot.as_mut() else {
            return (Err(Failure::text(text::text("error.app.notReady"))), Vec::new(), false);
        };
        let result = service.ensure_started().and_then(|()| work(service));
        let settle = service.has_settles();
        (result, service.take_events(), settle)
    }

    /// For tests: agent events and settles wait for [`WorkflowApp::handle_pending`].
    #[doc(hidden)]
    pub fn hold_wakes(&self) {
        self.manual_wakes.store(true, Ordering::SeqCst);
    }

    fn schedule_wake(self: &Arc<Self>) {
        if self.stopped.load(Ordering::SeqCst)
            || self.manual_wakes.load(Ordering::SeqCst)
            || self.wake_pending.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let weak: Weak<Self> = Arc::downgrade(self);
        self.runtime.spawn(async move {
            let Some(app) = weak.upgrade() else { return };
            let _turn = app.turn.lock().await;
            for (name, payload) in app.pending_in_turn().await {
                app.observe(name, &payload);
                (app.emit)(name, payload);
            }
        });
    }

    /// Makes and starts the project service now (Electron starts it with the app), and gives the events of the
    /// start. Without this the first call does it.
    pub async fn start(self: &Arc<Self>) -> Outcome<Emitted> {
        let _turn = self.turn.lock().await;
        let worker = Arc::clone(self);
        let (result, events, settle) = tokio::task::spawn_blocking(move || worker.with_projects(|_| Ok(())))
            .await
            .map_err(|error| Failure::text(error.to_string()))?;
        if settle {
            self.schedule_wake();
        }
        result.map(|()| events)
    }

    /// Answers one request as the registered channel does, and gives its events instead of sending them.
    pub async fn answer(self: &Arc<Self>, channel: &str, params: &Value) -> (Outcome<Value>, Emitted) {
        let parsed = match projects::check(channel, params) {
            Ok(parsed) => parsed,
            Err(failure) => return (Err(failure), Vec::new()),
        };
        if let Err(failure) = require_granted_folder(channel, &parsed) {
            return (Err(failure), Vec::new());
        }
        let _turn = self.turn.lock().await;
        self.answer_in_turn(channel, parsed).await
    }

    /// A project request of a team member (the Team API of this host): `payload` is the IPC payload, `owner_id` the
    /// owner of a new project and `sender` the sender of a new chat. The events go to the app windows and the
    /// observer. No folder grant is asked: the Team API route checks the folders of a member.
    pub async fn answer_as(
        self: &Arc<Self>,
        channel: &str,
        payload: &Value,
        owner_id: Option<String>,
        sender: Option<Value>,
    ) -> Outcome<Value> {
        let params = serde_json::json!({ "serverId": projects::LOCAL_SERVER_ID, "payload": payload });
        let parsed = projects::check(channel, &params)?;
        let _turn = self.turn.lock().await;
        let worker = Arc::clone(self);
        let channel = channel.to_owned();
        let ran = tokio::task::spawn_blocking(move || {
            worker.with_projects(|service| projects::run_as(service, &channel, parsed, owner_id.as_deref(), sender))
        })
        .await;
        let (result, events, settle) = ran.map_err(|error| Failure::text(error.to_string()))?;
        if settle {
            self.schedule_wake();
        }
        for (name, payload) in events {
            self.observe(name, &payload);
            (self.emit)(name, payload);
        }
        result
    }

    /// `projects:list-chats` or `projects:search-chats` for a team member who reads only some chats: the page holds the
    /// chats that `readable(agentId, taskId)` accepts, and the cursor shows nothing of the others.
    pub async fn answer_readable(
        self: &Arc<Self>,
        channel: &str,
        payload: &Value,
        readable: Arc<dyn Fn(&str, &str) -> bool + Send + Sync>,
    ) -> Outcome<Value> {
        let params = serde_json::json!({ "serverId": projects::LOCAL_SERVER_ID, "payload": payload });
        let parsed = projects::check(channel, &params)?;
        let projects::Parsed::Input(input) = parsed else { return Err(Failure::text("Invalid project request.")) };
        let _turn = self.turn.lock().await;
        let worker = Arc::clone(self);
        let channel = channel.to_owned();
        let ran = tokio::task::spawn_blocking(move || {
            worker.with_projects(|service| match channel.as_str() {
                "projects:list-chats" => service.list_chats_readable(&input, &*readable),
                "projects:search-chats" => service.search_chats_readable(&input, &*readable),
                other => Err(Failure::text(format!("Unknown project channel {other}"))),
            })
        })
        .await;
        let (result, events, settle) = ran.map_err(|error| Failure::text(error.to_string()))?;
        if settle {
            self.schedule_wake();
        }
        for (name, payload) in events {
            self.observe(name, &payload);
            (self.emit)(name, payload);
        }
        result
    }

    /// Every chat of a project: `{ agentId, taskId, title, updatedAt, archived, origin }` (`chatRefs`).
    pub async fn chat_refs(self: &Arc<Self>, project_id: &str) -> Outcome<Vec<Value>> {
        let _turn = self.turn.lock().await;
        let worker = Arc::clone(self);
        let project_id = project_id.to_owned();
        let ran = tokio::task::spawn_blocking(move || worker.with_projects(|service| service.chat_refs(&project_id))).await;
        let (result, events, _) = ran.map_err(|error| Failure::text(error.to_string()))?;
        for (name, payload) in events {
            self.observe(name, &payload);
            (self.emit)(name, payload);
        }
        result
    }

    /// The listener of every project event (`projects.subscribe(listener)`): the Team API of this host.
    pub fn set_observer(&self, observer: Emit) {
        *self.observer.write().unwrap_or_else(PoisonError::into_inner) = Some(observer);
    }

    fn observe(&self, name: &'static str, payload: &Value) {
        let observer = self.observer.read().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(observer) = observer {
            observer(name, payload.clone());
        }
    }

    async fn answer_in_turn(self: &Arc<Self>, channel: &str, parsed: projects::Parsed) -> (Outcome<Value>, Emitted) {
        let worker = Arc::clone(self);
        let channel = channel.to_owned();
        let ran = tokio::task::spawn_blocking(move || {
            worker.with_projects(|service| projects::run(service, &channel, parsed))
        })
        .await;
        match ran {
            Ok((result, events, settle)) => {
                if settle {
                    self.schedule_wake();
                }
                (result, events)
            }
            Err(error) => (Err(Failure::text(error.to_string())), Vec::new()),
        }
    }

    /// Handles the queued agent events and the waiting settles now, and gives their events instead of sending them.
    /// The app does this by itself after each agent event; tests call it to wait for that work.
    pub async fn handle_pending(self: &Arc<Self>) -> Emitted {
        let _turn = self.turn.lock().await;
        self.pending_in_turn().await
    }

    async fn pending_in_turn(self: &Arc<Self>) -> Emitted {
        self.wake_pending.store(false, Ordering::SeqCst);
        if self.stopped.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let worker = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let mut slot = worker.projects.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(service) = slot.as_mut() else { return Vec::new() };
            if let Err(error) = service.ensure_started() {
                tracing::warn!(message = %error.message, "the projects did not start again");
            }
            service.wake();
            service.take_events()
        })
        .await
        .unwrap_or_default()
    }

}

/// Registers the project channels and the internal methods of the shell (the routine results and the routine feed
/// register with their own services: [`routine_results::register`], [`routine_feed::register`]).
pub fn register(registry: &mut Registry, app: &Arc<WorkflowApp>) {
    for method in projects::METHODS.iter().chain(projects::SHARING_METHODS).chain(projects::SHELL_METHODS).chain(INTERNAL) {
        let app = Arc::clone(app);
        registry.register(method, move |call: Call| {
            let app = Arc::clone(&app);
            async move {
                if call.method == projects::CHOOSE_FOLDER {
                    return app.choose_folder(&call).await;
                }
                app.project_call(&call.method, &call.params, &call.events).await
            }
        });
    }
}

impl WorkflowApp {
    /// One project request: for the local server in its turn (its events go to the caller's sink), for another
    /// server through the remote servers (`routeToServer`).
    async fn project_call(self: &Arc<Self>, channel: &str, params: &Value, events: &EventSink) -> CallResult {
        let (server_id, parsed) = projects::route(channel, params).map_err(RpcError::from)?;
        if let Some(server_id) = server_id {
            let servers = self.services.servers();
            return projects::remote::call(&*servers, &server_id, channel, &parsed).await.map_err(RpcError::from);
        }
        if let Some(sharing) = projects::SHARING_METHODS.iter().copied().find(|name| *name == channel) {
            let port = self.sharing.read().unwrap_or_else(PoisonError::into_inner).clone();
            let Some(port) = port else { return Err(RpcError::from(Failure::text(text::text("error.project.serverTooOld")))) };
            let payload = match parsed {
                projects::Parsed::Nothing => Value::Null,
                projects::Parsed::Id(id) => Value::String(id),
                projects::Parsed::Input(input) => input,
            };
            return port(sharing, payload).await.map_err(RpcError::from);
        }
        if let Err(failure) = require_granted_folder(channel, &parsed) {
            return Err(RpcError::from(failure));
        }
        let _turn = self.turn.lock().await;
        let (result, emitted) = self.answer_in_turn(channel, parsed).await;
        for (name, payload) in emitted {
            self.observe(name, &payload);
            events.emit(name, payload).await;
        }
        drop(_turn);
        let answer = result.map_err(RpcError::from)?;
        Ok(if channel == "projects:list" { self.with_owner_sharing(answer).await } else { answer })
    }

    /// The `sharing` part of each project of the local server for its owner (`myLevel: "owner"`), as the host gives it
    /// to a joined person. A project that the share store does not know stays without it.
    async fn with_owner_sharing(&self, mut projects: Value) -> Value {
        let port = self.sharing.read().unwrap_or_else(PoisonError::into_inner).clone();
        let (Some(port), Some(list)) = (port, projects.as_array_mut()) else { return projects };
        for project in list {
            let Some(id) = project["id"].as_str().map(str::to_owned) else { continue };
            let Ok(current) = port("projects:get-sharing", Value::String(id)).await else { continue };
            let shared = !current["everyone"].is_null() || current["members"].as_array().is_some_and(|members| !members.is_empty());
            project["sharing"] = serde_json::json!({ "myLevel": "owner", "shared": shared, "chats": "all", "ownerName": null });
        }
        projects
    }

    /// `projects:choose-folder`: the dialog options of the project, the system folder dialog of the main window (one
    /// at a time; `cancelled` while another is open), then `checkFolder` of the chosen folder.
    async fn choose_folder(self: &Arc<Self>, call: &Call) -> CallResult {
        let options = self.project_call(projects::FOLDER_DIALOG, &call.params, &call.events).await?;
        let mut dialog = serde_json::json!({
            "title": options["title"],
            "properties": ["openDirectory", "createDirectory"],
        });
        if !options["defaultPath"].is_null() {
            dialog["defaultPath"] = options["defaultPath"].clone();
        }
        let picker = self.picker.read().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(pick) = picker {
            let picked = pick(dialog).await.map_err(|error| RpcError::from(Failure::from(error)))?;
            let Some(path) = picked else { return Ok(serde_json::json!({ "outcome": "cancelled" })) };
            return self.checked_folder(&path, &call.events).await;
        }
        if self.picking.swap(true, Ordering::SeqCst) {
            return Ok(serde_json::json!({ "outcome": "cancelled" }));
        }
        let picking = Picking(Arc::clone(&self.picking));
        let shell = self.services.shell();
        let answer = shell.show_open_dialog(dialog).await;
        drop(picking);
        let answer = answer.map_err(|error| RpcError::from(Failure::from(error)))?;
        let picked = if answer["canceled"] == true { None } else { answer["filePaths"].get(0).and_then(Value::as_str) };
        let Some(path) = picked else { return Ok(serde_json::json!({ "outcome": "cancelled" })) };
        self.checked_folder(path, &call.events).await
    }

    /// `checkFolder` of a folder that the dialog returned; the renderer may then add it (W-17).
    async fn checked_folder(self: &Arc<Self>, path: &str, events: &EventSink) -> CallResult {
        let result = self.project_call(projects::CHECK_FOLDER, &serde_json::json!({ "path": path }), events).await?;
        codebot_app_services::path_grants::note_chosen_folder(path);
        if let Some(checked) = result["path"].as_str() {
            codebot_app_services::path_grants::note_chosen_folder(checked);
        }
        Ok(result)
    }
}

/// W-17: a folder that the renderer adds to a project must come from the project folder dialog or from a drop that the
/// main side handed out.
fn require_granted_folder(channel: &str, parsed: &projects::Parsed) -> Outcome<()> {
    if channel == "projects:add-folder"
        && let projects::Parsed::Input(input) = parsed
        && !input["path"].as_str().is_some_and(codebot_app_services::path_grants::is_granted_folder)
    {
        return Err(Failure::text(NOT_GRANTED));
    }
    Ok(())
}

/// The refusal of a folder or file that the main side did not hand out (W-17).
pub const NOT_GRANTED: &str = "File not granted. Drop or choose the file again.";

#[cfg(test)]
mod w17_tests {
    use super::*;
    use codebot_app_services::path_grants::{approve, note_chosen_folder};

    #[test]
    fn a_raw_project_folder_is_refused_and_a_dialog_or_drop_folder_passes() {
        let parsed = |path: &str| projects::Parsed::Input(serde_json::json!({ "projectId": "p", "path": path }));
        let refusal = require_granted_folder("projects:add-folder", &parsed("/Users/me/.ssh")).unwrap_err();
        assert_eq!(refusal.message, NOT_GRANTED);
        note_chosen_folder("/tmp/w17-chosen");
        assert!(require_granted_folder("projects:add-folder", &parsed("/tmp/w17-chosen")).is_ok());
        approve(std::path::Path::new("/tmp/w17-dropped"));
        assert!(require_granted_folder("projects:add-folder", &parsed("/tmp/w17-dropped")).is_ok());
        assert!(require_granted_folder("projects:add-folder", &parsed("/tmp/w17-dropped")).is_err());
        assert!(require_granted_folder("projects:list", &parsed("/anything")).is_ok());
    }
}
