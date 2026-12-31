//! Registers the service crates into the sidecar's endpoint registry.
//!
//! - `explorer:*`, `workspace:*` -> codebot-workspace (files, git, watching, file map, local servers)
//! - `catalog:*` -> codebot-catalog (`codebot_catalog::endpoints::register`: the sync functions on a blocking
//!   thread, plus `catalog:password.opRun` and `catalog:password.protonRun`, which run the password CLIs with cancel;
//!   `protonRun` streams `catalog:password.output` events)
//! - `os:<method>` -> codebot-os host methods (secrets, notify, idle, launcher, machine load, resource). Launcher output
//!   arrives as the event `os:launcher`.
//! - `db:*`, `runtime:*`, `workflows:*` (+ the routine scheduler), `services:*` (+ the Bitwarden host
//!   `services:bw.host.*` with its `services:bw.*` events), `team:*` (+ the egress links, `egress_endpoints`),
//!   `messaging:*`: see `db_endpoints`, `domain_endpoints`, `routine_scheduler`, `messaging_endpoints`.
//! - `whatsapp:*` -> codebot-whatsapp (`codebot_whatsapp::host`: the Rust WhatsApp connector of the TypeScript
//!   messaging service; idle until `whatsapp:init`, main process only).
//! - `app:*` (the app's preference files, the setup state, the renderer timing) -> `app_prefs`, only with an app data
//!   folder in the config (the Tauri shell; the Electron app serves these channels itself).
//! - the renderer's agent data channels (`agentMemories`, `channelMemories`, `sharedTables`) -> `agent_groups`, also
//!   only with an app data folder: the core then opens `codebot.db` of that folder (every area) at the start.
//! - `velm:*` -> codebot-velm-host (Velm's board server `velmd` as a supervised child; off unless `CODEBOT_VELM=1`,
//!   macOS and Windows only); `velm:tools.*` -> codebot-velm-tools (the agents' board tools, main process only).
//!
//! Each group is only used by the TypeScript side when its flag names it (see src/main/rust-bridge/flags.ts);
//! registering an endpoint costs nothing while nobody calls it.
use codebot_bridge::protocol::{RpcError, code};
use codebot_bridge::server::{EventSink, Registry};
use codebot_messaging::host::MessagingHost;
use codebot_velm_host::VelmHost;
use codebot_whatsapp::host::WhatsAppHost;
use codebot_workspace::handlers::{Workspace, WorkspaceConfig};

mod agent_certificates;
pub mod agent_groups;
// The app's values behind the agent host's thread options (reply rule, working style).
pub mod agent_features;
pub mod agent_feedback;
pub mod agent_vault;
pub mod agent_wiring;
pub mod app_config;
pub mod app_prefs;
pub mod appearance;
pub mod channels;
pub mod computer_usage;
// M2: the start, life and stop of the app's background services, in Electron main's order (CORE3-C).
pub mod lifecycle;
pub mod member_rules;
#[cfg(all(test, unix))]
#[path = "../../bridge/tests/support/executable.rs"]
mod test_executable;
pub mod memory_usage;
pub mod db_endpoints;
pub mod domain_endpoints;
pub mod egress_endpoints;
pub mod messaging_endpoints;
pub mod prefs;
pub mod routine_consumer;
pub mod routine_scheduler;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

/// What differs between hosts. Everything else (which services, which method names) is the same.
pub struct ServicesConfig {
    pub workspace: WorkspaceConfig,
    /// The app data folder of an app that has no TypeScript main process (the Tauri shell): the core then serves the
    /// app's preference files itself (`app_prefs`). `None` for the sidecar of the Electron app.
    pub user_data: Option<PathBuf>,
    /// The app's version (`package.json`), for the name of the backup made before a database upgrade
    /// (`codebot.db.before-update-<version>`). `None`: the version of this crate.
    pub app_version: Option<String>,
    /// Where the app events of the channel groups go outside of a call (`channels::Context::emit`): the Tauri shell's
    /// renderer windows. `None`: they are dropped.
    pub app_events: Option<channels::Emit>,
    /// The same for the events to the main window only (`channels::Context::emit_to_main_window`). `None`: dropped.
    pub main_window_events: Option<channels::Emit>,
    /// `app.isPackaged`: a release build of the app (the shell: `!tauri::is_dev()`). False for development runs, tests
    /// and the sidecar.
    pub packaged: bool,
    /// The app's resource folder (`channels::Context::resources`): packaged, the bundle's resources
    /// (`process.resourcesPath`); a development run, `<repository>/.codebot-build` (what `scripts/prepare-*.ts`
    /// make). `None`: not known.
    pub resources: Option<PathBuf>,
    /// The app's secret cipher (`channels::Context::cipher`) uses the system key store ("OpenBot Code Safe Storage").
    /// Only the app itself sets it, outside its test mode; every other core (every test) uses test keys and never
    /// opens the user's key store (review W-11).
    pub system_key_store: bool,
    /// The settings of a local server child (`localServerChild` of `src/main/index.ts`: the agent root, the server
    /// name, the runtimes folder; owner HEADLESS), given to the groups as `channels::Context::local_server_child`.
    /// `None` in the app itself.
    pub local_server_child: Option<codebot_app_services::LocalServerChild>,
}

impl ServicesConfig {
    /// Every agent scope resolves to the same folders (a test setting).
    pub fn with_shared_folders(folders: Vec<String>) -> Self {
        let source: codebot_workspace::handlers::FolderSource = Arc::new(move |_agent, _fresh| Some(folders.clone()));
        Self {
            workspace: WorkspaceConfig { folders: Some(source), ..WorkspaceConfig::default() },
            user_data: None,
            app_version: None,
            app_events: None,
            main_window_events: None,
            packaged: false,
            resources: None,
            system_key_store: false,
            local_server_child: None,
        }
    }

    /// The same with the app data folder (see [`ServicesConfig::user_data`]). The folders of the agents come from it
    /// too, unless the config has a source for them: a new server starts before its database is made.
    pub fn with_user_data(mut self, folder: PathBuf) -> Self {
        self.workspace.folders.get_or_insert_with(|| app_config::folder_source(folder.clone()));
        self.user_data = Some(folder);
        self
    }

    /// The app's version (see [`ServicesConfig::app_version`]).
    pub fn with_app_version(mut self, version: impl Into<String>) -> Self {
        self.app_version = Some(version.into());
        self
    }

    /// Where the app events of the channel groups go (see [`ServicesConfig::app_events`]).
    pub fn with_app_events(mut self, emit: channels::Emit) -> Self {
        self.app_events = Some(emit);
        self
    }

    /// Where the main-window events of the channel groups go (see [`ServicesConfig::main_window_events`]).
    pub fn with_main_window_events(mut self, emit: channels::Emit) -> Self {
        self.main_window_events = Some(emit);
        self
    }

    /// A release build (see [`ServicesConfig::packaged`]).
    pub fn with_packaged(mut self, packaged: bool) -> Self {
        self.packaged = packaged;
        self
    }

    /// The app's resource folder (see [`ServicesConfig::resources`]).
    pub fn with_resources(mut self, folder: Option<PathBuf>) -> Self {
        self.resources = folder;
        self
    }

    /// This process is a local server child with these settings (see [`ServicesConfig::local_server_child`]).
    pub fn with_local_server_child(mut self, child: Option<codebot_app_services::LocalServerChild>) -> Self {
        self.local_server_child = child;
        self
    }

    /// The system key store for the app's secrets (see [`ServicesConfig::system_key_store`]): the app outside its test
    /// mode only.
    pub fn with_system_key_store(mut self, on: bool) -> Self {
        self.system_key_store = on;
        self
    }

    /// Folders for each agent come from the app data folder named by `CODEBOT_USER_DATA` (read only; use a copy).
    /// Without it the workspace service only answers requests that carry their own `folders` (the TypeScript app
    /// sends them).
    pub fn from_env() -> Self {
        let mut workspace = WorkspaceConfig::default();
        if let Some(dir) = app_config::user_data_from_env() {
            workspace.folders = Some(app_config::folder_source(dir));
        }
        Self {
            workspace,
            user_data: None,
            app_version: None,
            app_events: None,
            main_window_events: None,
            packaged: false,
            resources: None,
            system_key_store: false,
            local_server_child: None,
        }
    }
}

pub struct Services {
    pub registry: Registry,
    /// What runs in the background; [`Background::shutdown`] stops it at exit.
    pub background: Background,
    /// The context of the channel groups (an app with a data folder, [`ServicesConfig::user_data`]; else `None`). The
    /// Tauri shell reaches the groups' shared state through it (`channels::Context::shared`: for example the preview
    /// pages of `codebot-visual://`, the workflow notices for desktop notifications).
    pub context: Option<channels::Context>,
}

/// The stateful services of the registry. Each is idle until a call starts it.
#[derive(Clone)]
pub struct Background {
    pub workspace: Arc<Workspace>,
    /// The routine scheduler. Idle until the host calls `workflows:scheduler.start`.
    pub routines: Arc<routine_scheduler::RoutineScheduler>,
    /// The direct-mode messaging host (`messaging:direct.*`, `messaging:conn.*`).
    pub messaging: Arc<MessagingHost>,
    /// The WhatsApp host (`whatsapp:*`): device stores, sessions and connections. Idle until `whatsapp:init`.
    pub whatsapp: Arc<WhatsAppHost>,
    /// The browser egress links (`team:egress.*`), one per attached data channel.
    pub egress: Arc<egress_endpoints::EgressChannels>,
    /// The Velm host (`velm:*`): it supervises velmd. The Tauri shell also gives it the app's folders
    /// ([`VelmHost::configure`]); the Electron app does that with `velm:configure`.
    pub velm: Arc<VelmHost>,
    /// The app's preference files (`app:*`), when the core knows the app data folder ([`ServicesConfig::user_data`]).
    /// The palette folder of the appearance preference is followed until the shutdown.
    pub app: Option<Arc<app_prefs::AppPreferences>>,
    /// The shared services of the app (agent service, account, host, remote servers; `codebot_app_services`). Not
    /// ready until their owners install them (`channels`).
    pub services: codebot_app_services::AppServices,
    /// The stop steps of the channel groups (`channels::Context::on_shutdown`), run first at the shutdown.
    pub teardown: channels::Teardown,
    pub database: Arc<codebot_db::endpoints::MainDb>,
}

impl Background {
    pub fn close_database(&self, limit: std::time::Duration) -> bool {
        self.database.close(limit)
    }

    /// Stops what runs in the background: the routine timer, the direct-mode messaging connections and the WhatsApp
    /// sessions (side by side), the egress links and their sockets, the workspace (watchers, local servers), and velmd.
    /// Each part has its own time limits.
    ///
    /// velmd stops at the same time as the other parts, not after them: its ordered stop can take some seconds, and
    /// the sidecar has a short cleanup time. If the process ends first, velmd still stops by itself (its stdin closes,
    /// and it watches the parent process). The app normally stopped it before, with `velm:stop` (the page pushes its
    /// edits first); then this returns at once.
    pub async fn shutdown(self) {
        let Self { workspace, routines, messaging, whatsapp, egress, velm, app, services: _, teardown, database: _ } = self;
        teardown.run().await;
        if let Some(app) = app {
            app.stop();
        }
        let others = async move {
            routines.stop().await;
            egress.close_all();
            tokio::join!(messaging.shutdown(), whatsapp.shutdown());
            workspace.close().await;
        };
        tokio::join!(velm.shutdown(), others);
    }
}

impl Services {
    /// Must be called inside a tokio runtime.
    pub fn register() -> Self {
        Self::register_with(ServicesConfig::from_env())
    }

    /// The one setup used by the sidecar and the Tauri shell. Must be called inside a tokio runtime.
    pub fn register_with(config: ServicesConfig) -> Self {
        let mut registry = Registry::with_builtin();
        let workspace = Workspace::new(config.workspace);
        codebot_workspace::handlers::register(&mut registry, workspace.clone());
        codebot_catalog::endpoints::register(&mut registry);
        register_os(&mut registry);
        // With an app data folder (the Tauri shell) the one database of the process has every area; the sidecar of the
        // Electron app keeps the `CODEBOT_RUST_DB_*` switches.
        let main_db = match &config.user_data {
            Some(folder) => {
                let db = Arc::new(codebot_db::endpoints::MainDb::new(Some(folder.clone())));
                // Electron main opens `codebot.db` at its start, before any service reads it (`startRustMainDb({
                // userData, appVersion })` of application-services.ts), so the backup before an upgrade has the app's
                // version. Here too, before a group can call `db:init` without a version; their calls find it open.
                agent_groups::open_db(&db, config.app_version.as_deref());
                db
            }
            None => db_endpoints::register_db(&mut registry),
        };
        if config.user_data.is_some() {
            db_endpoints::register_db_with(&mut registry, Arc::clone(&main_db), codebot_db::endpoints::Areas::from_env());
        }
        domain_endpoints::register_runtime(&mut registry, Arc::clone(&main_db));
        domain_endpoints::register_workflows(&mut registry);
        domain_endpoints::register_services(&mut registry);
        domain_endpoints::register_bitwarden(&mut registry);
        domain_endpoints::register_team(&mut registry);
        let egress = egress_endpoints::EgressChannels::new();
        egress_endpoints::register_egress(&mut registry, Arc::clone(&egress));
        messaging_endpoints::register_messaging(&mut registry);
        let history = messaging_endpoints::app_history(&main_db);
        let (messaging, messaging_events) = messaging_endpoints::app_messaging_host(history.clone());
        messaging_endpoints::register_messaging_host(&mut registry, Arc::clone(&messaging), messaging_events);
        let (whatsapp, whatsapp_events) = codebot_whatsapp::host::app_host(history);
        codebot_whatsapp::host::register(&mut registry, Arc::clone(&whatsapp), whatsapp_events);
        let routines = routine_scheduler::RoutineScheduler::new(Arc::clone(&main_db));
        routine_scheduler::register(&mut registry, Arc::clone(&routines));
        // Settings from the environment (`CODEBOT_VELM`, ...): off by default, and then every method answers
        // `VELM_DISABLED` and nothing starts.
        let velm = codebot_velm_host::rpc::register(&mut registry);
        // The agents' board tools (`velm:tools.list`, `velm:tools.call`; on the same switch) and the locator that gives
        // every tool call of this process, also the runtime's tool router, the velmd of this host.
        codebot_velm_tools::rpc::register(&mut registry, &velm);
        let prefs_folder = config.user_data.clone();
        // The project template and file map (`setProjectScaffoldSource` of `application-services.ts`): the settings file
        // of the data folder and the bundled template (packaged: `<resources>/project-template`; a development run:
        // the repository's `resources/project-template`).
        if let Some(folder) = &config.user_data {
            let bundled = if config.packaged {
                config.resources.as_deref().and_then(codebot_workflows::scaffold::bundled_template)
            } else {
                Some(std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../resources/project-template")))
                    .filter(|folder| folder.is_dir())
            };
            codebot_workflows::scaffold::set_source(folder.join(codebot_workflows::scaffold::PREFERENCE_FILE), bundled);
        }
        // The app's preference files, for an app without a TypeScript main process (the Tauri shell).
        let app = config.user_data.map(|folder| {
            let preferences = Arc::new(app_prefs::AppPreferences::new(folder));
            app_prefs::register(&mut registry, &preferences);
            preferences.start();
            preferences
        });
        let services = codebot_app_services::AppServices::not_ready();
        // The agent data channels (`agent_groups`) are the channel groups `agentMemories`, `channelMemories` and
        // `sharedTables` (`channels::agent_memories::agent_data` opens `codebot.db` at the start, as before).
        let teardown = channels::Teardown::default();
        let background = Background { workspace, routines, messaging, whatsapp, egress, velm, app, services, teardown, database: Arc::clone(&main_db) };
        save_turn_checkpoints(&background);
        // The renderer's app channels of the groups (`channels`, one module per contract group), for an app without a
        // TypeScript main process.
        if let (Some(folder), Some(preferences)) = (prefs_folder, background.app.clone()) {
            let app = channels::App {
                user_data: folder,
                app_version: config.app_version.clone(),
                packaged: config.packaged,
                resources: config.resources.clone(),
                system_key_store: config.system_key_store,
                local_server_child: config.local_server_child.clone(),
            };
            let context = channels::Context::new(
                app,
                Arc::clone(&main_db),
                preferences,
                background.clone(),
                channels::Renderer {
                    app_windows: config.app_events.clone(),
                    main_window: config.main_window_events.clone(),
                },
            );
            channels::register(&mut registry, &context);
            agent_wiring::keep_registry(&context, &registry);
            // The app's services start once the groups are registered; their stops are on `background.teardown`.
            lifecycle::start(&context);
            return Self { registry, background, context: Some(context) };
        }
        Self { registry, background, context: None }
    }
}

pub const OS_METHODS: &[&str] = &[
    "host.ping",
    "secrets.keyFile.encrypt",
    "secrets.keyFile.decrypt",
    "secrets.osCrypt.decrypt",
    "secrets.osCrypt.encrypt",
    "secrets.keyring.set",
    "secrets.keyring.get",
    "secrets.keyring.delete",
    "secrets.claudeCredentials.read",
    "notify.show",
    "notify.isSupported",
    "notify.permission",
    "notify.settingsUrl",
    "idle.seconds",
    "idle.state",
    "launcher.request",
    "machine.metrics",
    "machine.load",
    "resource.system",
    "resource.processes",
    "resource.parsePs",
    "resource.providerTrees",
    "resource.deviceClass",
];

fn register_os(registry: &mut Registry) {
    use codebot_os::host::Host;
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    let (events_tx, mut events_rx) = mpsc::channel(256);
    let host = Arc::new(Host::new(events_tx));
    // The newest caller's event sink receives the launcher output (the sidecar has one client).
    let sink: Arc<Mutex<Option<EventSink>>> = Arc::default();
    let forward = sink.clone();
    // Lives as long as the process; ends when the host (and its sender) is dropped at exit.
    tokio::spawn(async move {
        while let Some(event) = events_rx.recv().await {
            let target = forward.lock().unwrap().clone();
            if let Some(target) = target {
                target.emit("os:launcher", serde_json::to_value(&event).unwrap_or(Value::Null)).await;
            }
        }
    });
    for method in OS_METHODS {
        let host = host.clone();
        let sink = sink.clone();
        let local = (*method).to_owned();
        registry.register(&format!("os:{method}"), move |call| {
            let host = host.clone();
            let sink = sink.clone();
            let local = local.clone();
            async move {
                *sink.lock().unwrap() = Some(call.events.clone());
                host.call(&local, call.params).await.map_err(|e| {
                    let rpc = match e.code {
                        "INVALID_PARAMS" => code::INVALID_PARAMS,
                        "METHOD_NOT_FOUND" => code::METHOD_NOT_FOUND,
                        _ => code::INTERNAL,
                    };
                    let mut error = RpcError::new(rpc, e.message);
                    error.data = Some(serde_json::json!({ "reason": e.code }));
                    error
                })
            }
        });
    }
}

/// The kind of file checkpoint that an agent event starts: `turn-start` at `turn-started`, `turn-end` at a
/// `turn-completed` that does not continue (`captureTurnCheckpoint` of `explorer-checkpoints.ts`).
fn turn_checkpoint_kind(event: &Value) -> Option<&'static str> {
    match event.get("type").and_then(Value::as_str) {
        Some("turn-started") => Some("turn-start"),
        Some("turn-completed") if event.get("continues").and_then(Value::as_bool) != Some(true) => Some("turn-end"),
        _ => None,
    }
}

/// Saves a file checkpoint of the agent's project folder at each turn start and end. Only a core with its own folder
/// source saves them (the app without a TypeScript main process); the Electron main process saves its own.
fn save_turn_checkpoints(background: &Background) {
    let workspace = Arc::clone(&background.workspace);
    let runtime = tokio::runtime::Handle::current();
    background
        .services
        .agent_events()
        .subscribe(move |name, args| {
            if name != "event" {
                return;
            }
            let event = args.get(0).unwrap_or(&Value::Null);
            let Some(kind) = turn_checkpoint_kind(event) else { return };
            let Some(agent_id) = event.get("agentId").and_then(Value::as_str).map(str::to_owned) else { return };
            let text = |key: &str| event.get(key).and_then(Value::as_str).map(str::to_owned);
            let (turn_id, thread_id) = (text("turnId"), text("threadId"));
            let workspace = Arc::clone(&workspace);
            runtime.spawn(async move {
                if let Err(error) = workspace.capture_checkpoint(agent_id, kind, turn_id, thread_id).await {
                    tracing::warn!(error = %codebot_bridge::protocol::RpcError::from(error).message, "A file checkpoint was not saved.");
                }
            });
        })
        .keep();
}
