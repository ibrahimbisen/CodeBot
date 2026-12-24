//! The `hostAdmin` channels (`src/main/ipc/host-admin-handlers.ts`, 56 scoped requests) for an app without a
//! TypeScript main process (the Tauri shell): the host preference files of this computer and, for another server, the
//! admin routes of its team API.
//!
//! - [`HostAdmin`] keeps the host preference stores of one data folder ([`Stores`]; the same files, versions,
//!   defaults and damaged-file rules as Electron) and answers [`METHODS`] through [`register`].
//! - Every channel is scoped: the payload decoder runs first (`agentRequest`: `Invalid agent request.`,
//!   `serverId is required.`, then the channel's decoder), then `serverId === "local"` takes the local branch and every
//!   other server the remote branch (`routeToServer`).
//! - The remote branches check the server's capability and call its route through the shared remote servers
//!   (`codebot_app_services::RemoteServers`); the local branches call the shared host and agent service.
//! - The parts owned by other streams come in through [`ports`].
pub mod access;
pub mod browsing;
pub mod decoders;
pub mod fail;
pub mod files;
pub mod handlers;
pub mod identity;
pub mod machine_alerts;
pub mod models;
pub mod picker;
pub mod ports;
pub mod project_shares;
pub mod providers;
pub mod reference;
pub mod remote;
pub mod settings;
pub mod signal_home;
pub mod store;
pub mod texts;
pub mod values;
pub mod voice;

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use codebot_app_services::AppServices;
use codebot_bridge::server::{Call, Registry};

use crate::fail::Failure;
use crate::ports::{
    BrowserControl, CustomEndpoints, HostMemory, NoBrowser, NoCustomEndpoints, NoHostMemory, NoSecrets, ProviderSecrets,
    SharedPreference, UserBrowsing,
};
use crate::access::{AgentAccessStore, ServerAuditStore};
use crate::machine_alerts::MachineAlertMonitor;
use crate::models::{ModelNames, ModelVisibility};
use crate::picker::ReleaseCatalog;
use crate::providers::{ProviderEnvironment, ProviderInstances};
use crate::signal_home::{HttpFetch, SignalFetch, SignalHome};
use crate::store::Store;
use crate::voice::{NoVoice, VoiceModels};

/// `LOCAL_SERVER_ID`.
pub const LOCAL_SERVER_ID: &str = "local";

/// The renderer channels of the group (`IPC_ENDPOINTS.hostAdmin`).
pub const METHODS: &[&str] = &[
    "host-admin:update-identity",
    "host-admin:rotate-host-key",
    "host-admin:restart-host",
    "host-admin:get-release-status",
    "host-admin:check-release",
    "host-admin:get-update-status",
    "host-admin:check-for-update",
    "host-admin:start-update",
    "host-admin:cancel-update",
    "host-admin:set-update-settings",
    "host-admin:get-timezone",
    "host-admin:set-timezone",
    "host-admin:get-voice-model",
    "host-admin:change-voice-model",
    "host-admin:get-signal-home",
    "host-admin:set-signal-home",
    "host-admin:get-turn-limits",
    "host-admin:set-turn-limits",
    "host-admin:get-personality",
    "host-admin:set-personality",
    "host-admin:get-agent-memory-limit",
    "host-admin:set-agent-memory-limit",
    "host-admin:get-memory-review",
    "host-admin:set-memory-review",
    "host-admin:get-skill-learning",
    "host-admin:set-skill-learning",
    "host-admin:get-browsing-memory",
    "host-admin:set-browsing-memory",
    "host-admin:get-machine-alerts",
    "host-admin:set-machine-alerts",
    "host-admin:get-prompt-cache-ttl",
    "host-admin:set-prompt-cache-ttl",
    "host-admin:get-claude-user-setup",
    "host-admin:set-claude-user-setup",
    "host-admin:get-claude-chrome",
    "host-admin:set-claude-chrome",
    "host-admin:get-advanced-features",
    "host-admin:set-advanced-feature",
    "host-admin:get-browser-switch",
    "host-admin:set-browser-switch",
    "host-admin:get-browser-tab-limit",
    "host-admin:set-browser-tab-limit",
    "host-admin:get-cache-expiry-compaction",
    "host-admin:set-cache-expiry-compaction",
    "host-admin:get-project-scaffold",
    "host-admin:set-project-scaffold",
    "host-admin:get-claude-compact-window",
    "host-admin:set-claude-compact-window",
    "host-admin:get-provider-environment",
    "host-admin:set-provider-environment",
    "host-admin:get-provider-instance",
    "host-admin:set-provider-instance",
    "host-admin:get-model-visibility",
    "host-admin:set-model-visibility",
    "host-admin:set-model-name",
    "host-admin:get-agent-access",
    "host-admin:set-agent-access",
    "host-admin:get-audit-log",
];

/// The host preference stores of one data folder (application-services.ts creates one of each). Other Rust parts
/// that read these settings (the agent service, the team API routes) use these stores.
pub struct Stores {
    pub server_timezone: Arc<Store>,
    pub server_personality: Arc<Store>,
    pub host_turn_limits: Arc<Store>,
    pub memory_review: Arc<Store>,
    pub skill_learning: Arc<Store>,
    pub browsing_memory: Arc<Store>,
    pub prompt_cache_ttl: Arc<Store>,
    pub claude_user_setup: Arc<Store>,
    pub claude_chrome: Arc<Store>,
    pub cache_expiry_compaction: Arc<Store>,
    pub project_scaffold: Arc<Store>,
    pub claude_compact_window: Arc<Store>,
    pub advanced_features: Arc<Store>,
    pub browser_switch: Arc<Store>,
    pub browser_tab_limit: Arc<Store>,
    pub machine_alerts: Arc<Store>,
}

impl Stores {
    pub fn new(folder: &Path) -> Self {
        let store = |kind| Arc::new(Store::new(kind, folder));
        Self {
            server_timezone: store(&settings::SERVER_TIMEZONE),
            server_personality: store(&settings::SERVER_PERSONALITY),
            host_turn_limits: store(&settings::HOST_TURN_LIMITS),
            memory_review: store(&settings::MEMORY_REVIEW),
            skill_learning: store(&settings::SKILL_LEARNING),
            browsing_memory: store(&settings::BROWSING_MEMORY),
            prompt_cache_ttl: store(&settings::PROMPT_CACHE_TTL),
            claude_user_setup: store(&settings::CLAUDE_USER_SETUP),
            claude_chrome: store(&settings::CLAUDE_CHROME),
            cache_expiry_compaction: store(&settings::CACHE_EXPIRY_COMPACTION),
            project_scaffold: store(&settings::PROJECT_SCAFFOLD),
            claude_compact_window: store(&settings::CLAUDE_COMPACT_WINDOW),
            advanced_features: store(&settings::ADVANCED_FEATURES),
            browser_switch: store(&settings::BROWSER_SWITCH),
            browser_tab_limit: store(&settings::BROWSER_TAB_LIMIT),
            machine_alerts: store(&settings::MACHINE_ALERTS),
        }
    }
}

pub struct HostAdminConfig {
    /// The app data folder (`app.getPath("userData")`).
    pub user_data: PathBuf,
    pub services: AppServices,
    /// The agent memory limit store that `app:get-agent-memory-limit` reads too (Electron has one). `None`: a store of
    /// this crate on the same file.
    pub agent_memory_limit: Option<Arc<dyn SharedPreference>>,
    /// `systemTimezone` of the timezone store: `localTimezone` in the desktop app (`None`), the zone of the start in
    /// server mode (`applyServerTimezone`).
    pub system_timezone: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// Where an app event goes to every window (Electron's `sendToRenderer` for each `BrowserWindow`):
    /// `app:agent-memory-limit` after the agent memory limit is saved. `None`: no window.
    pub events: Option<Events>,
    /// The timed request of the signal home latency (`fetch` of `HostSignalHomeService`). `None`: the host's HTTP
    /// client.
    pub signal_fetch: Option<Arc<dyn SignalFetch>>,
    /// The release catalog of the model pickers (`ModelReleaseCatalog`). `None`: the catalog files of this process
    /// ([`ReleaseCatalog::of_process`]).
    pub release_catalog: Option<ReleaseCatalog>,
}

/// An app event for the windows: the channel and the value.
pub type Events = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

impl HostAdminConfig {
    pub fn new(user_data: impl Into<PathBuf>, services: AppServices) -> Self {
        Self { user_data: user_data.into(), services, agent_memory_limit: None, system_timezone: None, events: None, signal_fetch: None, release_catalog: None }
    }
}

struct Slots {
    voice: RwLock<Arc<dyn VoiceModels>>,
    secrets: RwLock<Arc<dyn ProviderSecrets>>,
    browser: RwLock<Arc<dyn BrowserControl>>,
    user_browsing: RwLock<Arc<dyn UserBrowsing>>,
    host_memory: RwLock<Arc<dyn HostMemory>>,
    custom_endpoints: RwLock<Arc<dyn CustomEndpoints>>,
}

pub struct HostAdmin {
    services: AppServices,
    stores: Stores,
    agent_memory_limit: Arc<dyn SharedPreference>,
    system_timezone: Arc<dyn Fn() -> String + Send + Sync>,
    events: Events,
    slots: Slots,
    signal_home: SignalHome,
    provider_environment: Arc<ProviderEnvironment>,
    provider_instances: ProviderInstances,
    models: Arc<ModelVisibility>,
    catalog: Arc<ReleaseCatalog>,
    machine_alerts: Arc<MachineAlertMonitor>,
    access: Arc<AgentAccessStore>,
    audit: Arc<ServerAuditStore>,
    project_shares: Arc<project_shares::ProjectShareStore>,
}

fn read<T: ?Sized>(slot: &RwLock<Arc<T>>) -> Arc<T> {
    Arc::clone(&slot.read().unwrap_or_else(PoisonError::into_inner))
}

fn write<T: ?Sized>(slot: &RwLock<Arc<T>>, value: Arc<T>) {
    *slot.write().unwrap_or_else(PoisonError::into_inner) = value;
}

impl HostAdmin {
    pub fn new(config: HostAdminConfig) -> Self {
        let folder = config.user_data;
        let agent_memory_limit = config
            .agent_memory_limit
            .unwrap_or_else(|| Arc::new(Store::new(&settings::AGENT_MEMORY_LIMIT, &folder)) as Arc<dyn SharedPreference>);
        let system_timezone = config.system_timezone.unwrap_or_else(|| Arc::new(settings::local_timezone));
        let fetch = config.signal_fetch.unwrap_or_else(|| Arc::new(HttpFetch));
        let signal_home = SignalHome::new(config.services.clone(), &folder, fetch);
        let events = config.events.unwrap_or_else(|| Arc::new(|_: &str, _| {}));
        let stores = Stores::new(&folder);
        let machine_alerts = Arc::new(MachineAlertMonitor::new(Arc::clone(&stores.machine_alerts), config.services.clone()));
        Self {
            services: config.services,
            stores,
            machine_alerts,
            agent_memory_limit,
            system_timezone,
            events,
            signal_home,
            provider_environment: Arc::new(ProviderEnvironment::new(&folder)),
            provider_instances: ProviderInstances::new(&folder),
            models: Arc::new(ModelVisibility::new(&folder, Arc::new(ModelNames::new(&folder)))),
            catalog: Arc::new(config.release_catalog.unwrap_or_else(ReleaseCatalog::of_process)),
            access: Arc::new(AgentAccessStore::new(&folder)),
            audit: Arc::new(ServerAuditStore::new(&folder)),
            project_shares: Arc::new(project_shares::ProjectShareStore::new(&folder)),
            slots: Slots {
                voice: RwLock::new(Arc::new(NoVoice)),
                secrets: RwLock::new(Arc::new(NoSecrets)),
                browser: RwLock::new(Arc::new(NoBrowser)),
                user_browsing: RwLock::new(Arc::new(browsing::BrowsingStepsFile::new(&folder))),
                host_memory: RwLock::new(Arc::new(NoHostMemory)),
                custom_endpoints: RwLock::new(Arc::new(NoCustomEndpoints)),
            },
        }
    }

    pub fn stores(&self) -> &Stores {
        &self.stores
    }

    pub fn services(&self) -> &AppServices {
        &self.services
    }

    pub fn agent_memory_limit(&self) -> &Arc<dyn SharedPreference> {
        &self.agent_memory_limit
    }

    /// `agentMemoryLimitSetting.set(preference)` (`reloadingAgentMemoryLimit`): the preference is saved, the agent
    /// service reloads the limit, then every window gets `app:agent-memory-limit` with the saved preference. The team
    /// API route of the host uses it too.
    pub async fn set_agent_memory_limit(&self, preference: serde_json::Value) -> fail::Outcome<serde_json::Value> {
        let shared = Arc::clone(&self.agent_memory_limit);
        let saved = handlers::blocking(move || shared.set(preference)).await?;
        self.services.agents().memory_limit_changed().await;
        (self.events)("app:agent-memory-limit", saved.clone());
        Ok(saved)
    }

    /// `serverTimezone.effective()`: the chosen zone, else the system zone (blocking: the first call reads the file).
    pub fn effective_timezone(&self) -> fail::Outcome<String> {
        let chosen = self.stores.server_timezone.get()?;
        Ok(chosen.get("timezone").and_then(|zone| zone.as_str()).map_or_else(|| (self.system_timezone)(), str::to_owned))
    }

    /// `serverTimezone.effective()` for the other services (workflow schedules, routines): as `effective_timezone`, and
    /// the system zone when the file cannot be read (Electron reads it once at start and stops when it cannot).
    pub fn timezone(&self) -> String {
        self.effective_timezone().unwrap_or_else(|_| (self.system_timezone)())
    }

    /// The signal home service of the host (`HostSignalHomeService`; the host reads `preferred()` when it connects).
    pub fn signal_home_service(&self) -> &SignalHome {
        &self.signal_home
    }

    /// The voice service of the app (owner VOICE): `get-voice-model` and `change-voice-model` use it.
    pub fn set_voice(&self, voice: Arc<dyn VoiceModels>) {
        write(&self.slots.voice, voice);
    }

    /// The variables of the providers (the agent service reads `resolve` when it starts a provider).
    pub fn provider_environment(&self) -> &Arc<ProviderEnvironment> {
        &self.provider_environment
    }

    /// `providerEnvironment.resolve(provider)`: the saved variables for the provider's process, as name and value
    /// (blocking; none when the file cannot be read).
    pub fn resolve_provider_environment(&self, provider: &str) -> Vec<(String, String)> {
        let resolved = self.provider_environment.resolve(provider, &self.secrets()).unwrap_or_default();
        resolved.into_iter().filter_map(|(name, value)| value.as_str().map(|value| (name, value.to_owned()))).collect()
    }

    /// The setups of the provider instances (the agent service reads `resolve` and calls `remove`).
    pub fn provider_instances(&self) -> &ProviderInstances {
        &self.provider_instances
    }

    /// `providerInstances.resolve(provider, accountId)`: the setup of an added account for its process (blocking; none
    /// when the file cannot be read).
    pub fn resolve_provider_instance(&self, provider: &str, account_id: &str) -> Option<serde_json::Value> {
        self.provider_instances.resolve(provider, account_id, &self.secrets()).ok().flatten()
    }

    /// `providerInstances.remove(provider, accountId)`: the setup of a removed account and its sensitive values go.
    pub async fn remove_provider_instance(&self, provider: &str, account_id: &str) {
        self.provider_instances.remove(provider, account_id, &self.secrets()).await;
    }

    /// The hidden models and the model names (`agent:list-models` and the team API use the same objects).
    pub fn models(&self) -> &Arc<ModelVisibility> {
        &self.models
    }

    /// Who may use which agent (the team API of the host uses the same store).
    pub fn access(&self) -> &Arc<AgentAccessStore> {
        &self.access
    }

    /// The project shares (`codebot-project-shares-v1.json`; the team API of the host uses the same store).
    pub fn project_shares(&self) -> &Arc<project_shares::ProjectShareStore> {
        &self.project_shares
    }

    /// The audit log of the servers (the team API of the host records member changes in it).
    pub fn audit(&self) -> &Arc<ServerAuditStore> {
        &self.audit
    }

    /// The provider credential store (owner PROV-ADMIN): the sensitive values of the provider variables.
    pub fn set_secrets(&self, secrets: Arc<dyn ProviderSecrets>) {
        write(&self.slots.secrets, secrets);
    }

    pub fn set_browser(&self, browser: Arc<dyn BrowserControl>) {
        write(&self.slots.browser, browser);
    }

    pub fn set_user_browsing(&self, log: Arc<dyn UserBrowsing>) {
        write(&self.slots.user_browsing, log);
    }

    pub fn set_host_memory(&self, memory: Arc<dyn HostMemory>) {
        write(&self.slots.host_memory, memory);
    }

    /// The saved custom providers of PROV-ADMIN's store (the picker shows their models by default).
    pub fn set_custom_endpoints(&self, endpoints: Arc<dyn CustomEndpoints>) {
        write(&self.slots.custom_endpoints, endpoints);
    }

    /// The machine alert monitor of the host (`MachineAlertMonitor`): the team API subscribes to its alerts and reads
    /// the pending ones; the app starts it with the machine readings (`start`).
    pub fn machine_alerts(&self) -> &Arc<MachineAlertMonitor> {
        &self.machine_alerts
    }

    /// The release catalog of the model pickers.
    pub fn release_catalog(&self) -> &Arc<ReleaseCatalog> {
        &self.catalog
    }

    fn custom_endpoints(&self) -> Arc<dyn CustomEndpoints> {
        read(&self.slots.custom_endpoints)
    }

    fn secrets(&self) -> Arc<dyn ProviderSecrets> {
        read(&self.slots.secrets)
    }

    fn voice(&self) -> Arc<dyn VoiceModels> {
        read(&self.slots.voice)
    }

    fn browser(&self) -> Arc<dyn BrowserControl> {
        read(&self.slots.browser)
    }

    fn user_browsing(&self) -> Arc<dyn UserBrowsing> {
        read(&self.slots.user_browsing)
    }

    fn host_memory(&self) -> Arc<dyn HostMemory> {
        read(&self.slots.host_memory)
    }
}

/// Registers the channels of [`METHODS`].
pub fn register(registry: &mut Registry, admin: &Arc<HostAdmin>) {
    for method in METHODS {
        let admin = Arc::clone(admin);
        registry.register(method, move |call: Call| {
            let admin = Arc::clone(&admin);
            async move { admin.call(&call.method, &call.params).await.map(values::js_order).map_err(Failure::into_rpc) }
        });
    }
}
