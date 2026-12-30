//! The renderer's app channels that the core answers in an app without a TypeScript main process (the Tauri shell):
//! one module per contract group (`IPC_ENDPOINTS.<group>` of `packages/contracts/src/ipc-endpoints.ts`), each owned by
//! one worker. How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
//!
//! A group module has one `pub const GROUP: Group` and its `register` function; nothing else in the core changes when a
//! channel is added. The names in `GROUP` are the allow-list of the Tauri shell ([`renderer_may_call`],
//! [`renderer_may_receive`], [`routes_remote`]) and the rows that `crates/tauri-shell/tools/ipc-coverage.ts` marks
//! TAURI. The tests check that every name is a channel of the group's contract, that no name is also an internal
//! method or in two groups, and that `register` answers every request.
//!
//! The shared services that many groups call (the agent service, the account, the host, the remote servers) are in
//! [`Context::services`] (`codebot_app_services`): a group never keeps its own copy of them.
//!
//! Only the app registers the groups (an app data folder in [`crate::ServicesConfig`]); the Electron app answers these
//! channels in TypeScript. Older modules that answer app channels and are listed in
//! `domain_endpoints::RENDERER_METHODS` (`app_prefs`, `agent_groups`, `prefs`, the explorer and Velm) work as before.
use crate::Background;
use crate::app_prefs::AppPreferences;
use codebot_app_services::AppServices;
use codebot_bridge::server::Registry;
use codebot_db::endpoints::MainDb;
use codebot_os::safe_storage::{HostState, Platform};
use codebot_services::secret_cipher::{AppCipher, KeySource, StorageParams, set_key_source};
use serde_json::Value;
use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub mod acp_registry;
pub mod agent;
pub mod agent_admin;
pub mod agent_attachments;
pub mod agent_folders;
pub mod agent_import;
pub mod agent_instructions;
pub mod agent_memories;
pub mod agent_routines;
pub mod agent_templates;
pub mod app;
pub mod attachment_imports;
pub mod auth;
pub mod background_processes;
pub mod bitwarden_connector;
pub mod browser;
pub mod browser_input;
pub mod channel_folders;
pub mod channel_memories;
pub mod channel_routines;
pub mod chat_invitations;
pub mod cloud_sync;
pub mod claude_settings;
pub mod computer_use;
pub mod crm;
pub mod custom_agents;
pub mod custom_providers;
pub mod dev_servers;
pub mod events;
pub mod github_connector;
pub mod hidden_reload;
pub mod host;
pub mod host_admin;
pub mod host_borrow;
pub mod instance_transfer;
pub mod leftover;
pub mod live_page_shares;
pub mod live_pages;
pub mod local_model_servers;
pub mod local_servers;
pub mod mac_automation;
pub mod maintenance;
pub mod memory_usage;
pub mod marketplace_agents;
pub mod mcp_servers;
pub mod messaging;
pub mod one_password_connector;
pub mod password_managers;
pub mod project_scripts;
pub mod projects;
pub mod provider_admin;
pub mod provider_detection;
pub mod provider_runtimes;
pub mod providers;
pub mod remote_desktop;
pub mod remote_tools;
pub mod replies;
pub mod routine_feed;
pub mod routine_results;
pub mod servers;
pub mod shared_tables;
pub mod skills;
pub mod slash_commands;
pub mod storage;
pub mod vault;
pub mod voice;
pub mod workflows;

/// The channels of one contract group that the core answers.
pub struct Group {
    /// The contract group: `IPC_ENDPOINTS.<name>`.
    pub name: &'static str,
    /// The request channels that `register` answers. Literal names: the coverage tool reads them from the source.
    pub requests: &'static [&'static str],
    /// The scoped requests of `requests` whose handlers route a call for another server themselves (through
    /// `context.services.servers()`); the shell refuses every other scoped call that is not for the local server.
    pub remote: &'static [&'static str],
    /// The events that the group sends to the renderer ([`Context::emit`], or `call.events` in a handler).
    pub events: &'static [&'static str],
    /// Registers the handlers of `requests` (and internal helpers, whose names are not contract channels).
    pub register: fn(&mut Registry, &Context),
}

/// Every group with a module, in the order of the contract. The groups of the shell (`dynamicIsland`, `agentDock`,
/// `browserDock`: `overlays/`; the SHELL-FEAT groups) and the done groups of `RENDERER_METHODS` (`explorer`, `velm`)
/// have none.
pub const GROUPS: &[&Group] = &[
    &app::GROUP,
    &maintenance::GROUP,
    &providers::GROUP,
    &provider_runtimes::GROUP,
    &voice::GROUP,
    &hidden_reload::GROUP,
    &computer_use::GROUP,
    &mac_automation::GROUP,
    &background_processes::GROUP,
    &slash_commands::GROUP,
    &skills::GROUP,
    &custom_providers::GROUP,
    &provider_detection::GROUP,
    &local_model_servers::GROUP,
    &acp_registry::GROUP,
    &custom_agents::GROUP,
    &provider_admin::GROUP,
    &messaging::GROUP,
    &host_admin::GROUP,
    &cloud_sync::GROUP,
    &live_pages::GROUP,
    &live_page_shares::GROUP,
    &github_connector::GROUP,
    &bitwarden_connector::GROUP,
    &password_managers::GROUP,
    &vault::GROUP,
    &one_password_connector::GROUP,
    &routine_feed::GROUP,
    &local_servers::GROUP,
    &marketplace_agents::GROUP,
    &agent_templates::GROUP,
    &auth::GROUP,
    &agent::GROUP,
    // After `agent`: its first check reads the usage from the agent service, which `agent` installs.
    &leftover::GROUP,
    &agent_memories::GROUP,
    &shared_tables::GROUP,
    &agent_routines::GROUP,
    &channel_memories::GROUP,
    &channel_folders::GROUP,
    &channel_routines::GROUP,
    &workflows::GROUP,
    &crm::GROUP,
    &projects::GROUP,
    &routine_results::GROUP,
    &agent_attachments::GROUP,
    &agent_folders::GROUP,
    &agent_instructions::GROUP,
    &attachment_imports::GROUP,
    &browser::GROUP,
    &browser_input::GROUP,
    &servers::GROUP,
    &agent_admin::GROUP,
    &mcp_servers::GROUP,
    &storage::GROUP,
    &agent_import::GROUP,
    &instance_transfer::GROUP,
    &host::GROUP,
    &events::GROUP,
    &remote_desktop::GROUP,
    &replies::GROUP,
    &dev_servers::GROUP,
    &project_scripts::GROUP,
    &remote_tools::GROUP,
    &claude_settings::GROUP,
    &host_borrow::GROUP,
    &chat_invitations::GROUP,
    &memory_usage::GROUP,
];

/// Sends an app event to the renderer windows (the Tauri shell's `codebot://ipc` event).
pub type Emit = Arc<dyn Fn(String, Value) + Send + Sync>;

/// What the host says about the app ([`crate::ServicesConfig`]).
#[derive(Clone, Debug, Default)]
pub struct App {
    /// The app data folder (Electron's `userData`).
    pub user_data: PathBuf,
    /// The app's version (`package.json`), when the host gave it.
    pub app_version: Option<String>,
    /// `app.isPackaged`.
    pub packaged: bool,
    /// The app's resource folder, when the host gave it.
    pub resources: Option<PathBuf>,
    /// The app's secret cipher uses the system key store ([`use_system_keys`]); else test keys ([`use_test_keys`]).
    pub system_key_store: bool,
    /// The settings of a local server child ([`Context::local_server_child`]).
    pub local_server_child: Option<codebot_app_services::LocalServerChild>,
}

/// Where the app events of the groups go outside of a call (the Tauri shell sets both; `ServicesConfig::app_events`,
/// `ServicesConfig::main_window_events`).
#[derive(Clone, Default)]
pub struct Renderer {
    /// The app windows (the main window and the chat windows): Electron's `sendToRenderer`.
    pub app_windows: Option<Emit>,
    /// The main window only: Electron's `mainWindow.webContents.send` (for example `remote-desktop:event`).
    pub main_window: Option<Emit>,
}

/// The visible product name. Do not use it for a storage name: see [`KEY_STORE_APP_NAME`].
pub const APP_DISPLAY_NAME: &str = "CodeBot";
/// `app.getName()` of the Electron app (`app.setName("OpenBot Code")`): the name of the system key store entry
/// ("OpenBot Code Safe Storage" in the macOS Keychain). It is the product name from before the rename to CodeBot and
/// must not change, or the app cannot read the saved secrets.
pub const KEY_STORE_APP_NAME: &str = "OpenBot Code";
/// `SECRET_STORAGE_KEY_FILE` (`src/main/secret-storage-cipher.ts`): the app's own key file in the data folder.
pub const SECRET_STORAGE_KEY_FILE: &str = "secret-storage.key";
/// `error.app.secretStorageUnavailable` (English): the text of [`Context::cipher`] for most stores.
pub const SECRET_STORAGE_UNAVAILABLE: &str = "System secret storage is unavailable.";
/// `error.app.macSecureStorageUnavailable` (English): the account's cipher text (`account-service-access.ts`).
pub const MAC_SECURE_STORAGE_UNAVAILABLE: &str = "macOS secure storage is unavailable.";
/// The password of the test keys when `CODEBOT_SAFE_STORAGE_TEST_PASSWORD` is not set (as `codebot_connectors` and
/// `codebot_app_catalog` choose it).
pub const TEST_KEYS_PASSWORD: &str = "codebot-shell-test";

/// Test keys for the app's secret cipher ([`Context::cipher`]): fixed keys made from `password`
/// (`CODEBOT_SAFE_STORAGE_TEST_PASSWORD` in the shell's test mode; empty or `None`: [`TEST_KEYS_PASSWORD`]). The cipher
/// then never opens the system key store, so a test never shows a Keychain prompt and never reads the user's keys. A
/// core without [`crate::ServicesConfig::with_system_key_store`] (every test) chooses them itself; the shell's test mode
/// calls this before the core starts, for its password. The key source is one for the process: false when one was
/// chosen already.
pub fn use_test_keys(password: Option<String>) -> bool {
    let password = password.filter(|password| !password.is_empty()).unwrap_or_else(|| TEST_KEYS_PASSWORD.to_owned());
    set_key_source(KeySource::Test(Some(password)))
}

/// The system key store ("OpenBot Code Safe Storage") for the app's secret cipher, and the permission of the process
/// for the other key store calls (`codebot_os::system_key_store`: the OS secrets, the direct messaging tokens). Only
/// the entry points of the app call it: the Tauri shell's `main` outside its test mode, and the `codebot-core`
/// sidecar that the Electron app starts with `--system-key-store` (review W-11). False when a key source was chosen
/// already; the permission then opens only when that source is the system key store.
pub fn use_system_keys() -> bool {
    let chosen = set_key_source(KeySource::System);
    if matches!(codebot_services::secret_cipher::chosen_key_source(), Some(KeySource::System)) {
        codebot_os::system_key_store::allow_system_key_store();
    }
    chosen
}

/// The app's secret cipher of the data folder `user_data` ([`Context::cipher`]).
pub fn app_cipher(user_data: &Path, unavailable_message: &str) -> AppCipher {
    AppCipher::open(&StorageParams {
        platform: Platform::current(),
        app_name: KEY_STORE_APP_NAME.to_owned(),
        user_data: user_data.to_path_buf(),
        key_path: user_data.join(SECRET_STORAGE_KEY_FILE),
        // Chromium's choice of the Linux key store, with Electron's `configureLinuxPasswordStore`.
        linux_backend: None,
        // The app itself (not hosted by Electron): ready, and a key is made when the system has none.
        host: HostState { ready: true, available: None },
        unavailable_message: unavailable_message.to_owned(),
    })
}

type Stop = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// The stop steps of the groups, run at the shutdown of the core in the order of their number (`TEARDOWN_ORDER` of
/// `src/main/application-services.ts`; equal numbers in the order they were added), one after the other, each with a
/// time limit of [`Teardown::STEP_LIMIT`].
#[derive(Clone, Default)]
pub struct Teardown(Arc<Mutex<Vec<(f64, &'static str, Stop)>>>);

impl Teardown {
    pub const STEP_LIMIT: Duration = Duration::from_secs(5);

    pub fn add(&self, order: f64, name: &'static str, stop: Stop) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push((order, name, stop));
    }

    /// Runs the steps once (later calls find none).
    pub async fn run(&self) {
        let mut steps = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        steps.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (order, name, stop) in steps {
            if tokio::time::timeout(Self::STEP_LIMIT, stop()).await.is_err() {
                tracing::warn!(order, name, "a stop step of the app channels took too long; the shutdown goes on");
            }
        }
    }

    pub fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What a group's `register` gets. Cheap to clone; keep a clone in the handlers that need it.
#[derive(Clone)]
pub struct Context {
    /// The app data folder (Electron's `userData`).
    pub user_data: PathBuf,
    /// The app's version (`package.json`), when the host gave it.
    pub app_version: Option<String>,
    /// `app.isPackaged`: a release build of the app (the Tauri shell's `!tauri::is_dev()`). False in development runs
    /// and tests.
    pub packaged: bool,
    /// The app's resource folder: packaged, the bundle's resources (Electron's `process.resourcesPath`); a development
    /// run, `<repository>/.codebot-build` (what `scripts/prepare-*.ts` make, as Electron's `resolve(".codebot-build/...")`).
    /// For example the voice runtime is `resources.join("voice")`. `None`: the host did not say.
    pub resources: Option<PathBuf>,
    /// The settings of this process when it is a local server child (Electron's `localServerChild`: the agent root,
    /// the server name, the runtimes folder; owner HEADLESS), for the groups' child branches. `None` in the app itself.
    pub local_server_child: Option<codebot_app_services::LocalServerChild>,
    /// The shared services: agent service, account, host, remote servers (`codebot_app_services`; not ready until
    /// their owners install them, so read them at each call).
    pub services: AppServices,
    /// The app's main database (`codebot.db` in the data folder; every area). `MainDb::call("db:...", ...)` in process.
    pub db: Arc<MainDb>,
    /// The app's preference files (`app_prefs`).
    pub preferences: Arc<AppPreferences>,
    /// The other services of the core: workspace, routine scheduler, messaging, WhatsApp, egress links, Velm.
    pub core: Background,
    emit: Emit,
    emit_main: Option<Emit>,
    teardown: Teardown,
    shared: Arc<Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>>,
    /// The runtime of the core: a shared service can be made by a thread that has none ([`Context::enter_runtime`]).
    runtime: Option<tokio::runtime::Handle>,
}

impl Context {
    pub fn new(
        app: App,
        db: Arc<MainDb>,
        preferences: Arc<AppPreferences>,
        core: Background,
        renderer: Renderer,
    ) -> Self {
        // Only the app itself (outside its test mode) opens the system key store; every other core, the unit and
        // integration tests too, takes the test keys (review W-11). The first choice of the process stays.
        if app.system_key_store {
            use_system_keys();
        } else {
            use_test_keys(None);
        }
        let services = core.services.clone();
        let teardown = core.teardown.clone();
        let emit = renderer
            .app_windows
            .unwrap_or_else(|| Arc::new(|event, _| tracing::debug!(event, "no renderer for this app event")));
        let App { user_data, app_version, packaged, resources, system_key_store: _, local_server_child } = app;
        Self {
            user_data,
            app_version,
            packaged,
            resources,
            local_server_child,
            services,
            db,
            preferences,
            core,
            emit,
            emit_main: renderer.main_window,
            teardown,
            shared: Arc::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }

    /// Sends an app event to the renderer windows, outside of a call (a handler can also use `call.events`). Only
    /// events of a group's `events` (or of `RENDERER_EVENTS`) reach the renderer; another name is dropped with a
    /// warning.
    pub fn emit(&self, event: &str, payload: Value) {
        if crate::domain_endpoints::renderer_may_receive(event) {
            (self.emit)(event.to_owned(), payload);
        } else {
            tracing::warn!(event, "an app event that no group declares was not sent to the renderer");
        }
    }

    /// Sends an app event to the main window only, as Electron's `mainWindow.webContents.send` (the chat windows do
    /// not get it). The same allow-list as [`Context::emit`]. Without a main window (no shell) the event is dropped.
    pub fn emit_to_main_window(&self, event: &str, payload: Value) {
        if !crate::domain_endpoints::renderer_may_receive(event) {
            tracing::warn!(event, "an app event that no group declares was not sent to the main window");
        } else if let Some(emit) = &self.emit_main {
            emit(event.to_owned(), payload);
        } else {
            tracing::debug!(event, "no main window for this app event");
        }
    }

    /// The app's secret cipher: Electron's `safeStorageCipher(unavailableKey)` (`account-service-access.ts`), the
    /// system key store ("OpenBot Code Safe Storage") with the `secret-storage.key` file of the data folder, as
    /// `src/main/secret-storage-cipher.ts` keeps them. Every cipher of the process shares one key store (one per key
    /// file, `codebot_services::secret_cipher`), so all groups seal with the same keys as the Electron app. Use
    /// [`SECRET_STORAGE_UNAVAILABLE`] (most stores) or [`MAC_SECURE_STORAGE_UNAVAILABLE`] (the account), the text that
    /// a write throws when no secret can be kept. In the shell's test mode the keys are test keys ([`use_test_keys`]).
    pub fn cipher(&self, unavailable_message: &str) -> AppCipher {
        app_cipher(&self.user_data, unavailable_message)
    }

    /// Makes the core's runtime the current one until the guard drops: for code that starts tasks and can run on a
    /// thread of its own, which has no runtime (`tokio::spawn` panics there).
    pub fn enter_runtime(&self) -> Option<tokio::runtime::EnterGuard<'_>> {
        self.runtime.as_ref().map(tokio::runtime::Handle::enter)
    }

    /// One instance per app of a service that several groups share (one `Connectors` for the five connector groups,
    /// one agent host for `agent` and `backgroundProcesses`): the first call makes it with `make`, every later call,
    /// from any group, gets the same `Arc`. Keyed by the type `T`, so use your own service type.
    pub fn shared<T: Send + Sync + 'static>(&self, make: impl FnOnce(&Context) -> T) -> Arc<T> {
        let key = TypeId::of::<T>();
        let found = self.shared.lock().unwrap_or_else(PoisonError::into_inner).get(&key).cloned();
        let value = match found {
            Some(value) => value,
            None => {
                // Made outside the lock: `make` may ask for another shared service. It may start tasks, also when a
                // thread without a runtime asks first.
                let _runtime = tokio::runtime::Handle::try_current().is_err().then(|| self.enter_runtime());
                let made: Arc<dyn Any + Send + Sync> = Arc::new(make(self));
                Arc::clone(self.shared.lock().unwrap_or_else(PoisonError::into_inner).entry(key).or_insert(made))
            }
        };
        value.downcast::<T>().unwrap_or_else(|_| unreachable!("the value of a type's key has that type"))
    }

    /// Adds a stop step for the shutdown of the core. `order`: the group's number in `TEARDOWN_ORDER` of
    /// `src/main/application-services.ts` (for example `remoteServers: 60`, `host: 90`, `centralAuth: 115`).
    pub fn on_shutdown<F, Fut>(&self, order: f64, name: &'static str, stop: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.teardown.add(order, name, Box::new(move || Box::pin(stop())));
    }
}

/// Registers every group (the app only). A group whose request has the name of a method that is already registered
/// is skipped with an error in the log (a test fails first); a declared request that `register` did not register is
/// logged too.
pub fn register(registry: &mut Registry, context: &Context) {
    let mut registered: HashSet<String> = registry.methods().into_iter().collect();
    for group in GROUPS {
        if let Some(clash) = group.requests.iter().find(|channel| registered.contains(**channel)) {
            tracing::error!(
                group = group.name,
                channel = clash,
                "app channel group skipped: a method of this name exists"
            );
            continue;
        }
        (group.register)(registry, context);
        registered = registry.methods().into_iter().collect();
        for channel in group.requests.iter().filter(|channel| !registered.contains(**channel)) {
            tracing::error!(group = group.name, channel, "an app channel of the group's list was not registered");
        }
    }
}

/// True when a group answers the request channel `method` (the shell passes it to the core).
pub fn renderer_may_call(method: &str) -> bool {
    GROUPS.iter().any(|group| group.requests.contains(&method))
}

/// True when a group sends the event to the renderer.
pub fn renderer_may_receive(event: &str) -> bool {
    GROUPS.iter().any(|group| group.events.contains(&event))
}

/// True when the handler of the scoped channel routes a call for another server itself ([`Group::remote`]). The
/// explorer has no group module: its 15 scoped channels go to the other server's team API
/// (`codebot_workspace_app::explorer_remote`, installed by `agent_folders`; WS, RP-013).
pub fn routes_remote(channel: &str) -> bool {
    GROUPS.iter().any(|group| group.remote.contains(&channel))
        || codebot_workspace::handlers::SCOPED_EXPLORER.contains(&channel)
}

/// The group of a channel name, by the module lists.
pub fn group_of(channel: &str) -> Option<&'static Group> {
    GROUPS.iter().copied().find(|group| group.requests.contains(&channel) || group.events.contains(&channel))
}

#[cfg(test)]
mod tests;
