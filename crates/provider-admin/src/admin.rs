//! The provider administration of the app: one instance for the `providerAdmin`, `providerRuntimes` and
//! `customProviders` groups and for the other crates that need it (from `context.shared` in the core).
//!
//! It is the composition of `src/main/application-services.ts` for these parts:
//! - the provider runtimes (`ProviderRuntimeManager`, with the Hermes installer, the blocklist and the hooks of the
//!   agent service);
//! - the provider keys (`ProviderCredentialStore`, `codebot-provider-credentials-v1.json`);
//! - the custom endpoints (`CustomProviderStore`, `ModelReasoningSupport`, `createCustomProviderChanges`);
//! - the sign-in pages in the browser (`LocalSignInPages`);
//! - the system CLI tracker (`createSystemCliTracker`) and the start of the update checks.
use crate::changes::CustomProviderChanges;
use crate::credentials::{PROVIDER_CREDENTIAL_FILE, ProviderCredentialStore};
use crate::custom::{CUSTOM_PROVIDERS_FILE, CustomProviderStore};
use crate::failure::Result;
use crate::hermes::{HermesInstaller, HermesOptions};
use crate::http::HttpClient;
use crate::manager::{BoxFuture, Install, ManagerOptions, ProviderRuntimeManager, RuntimeHooks};
use crate::providers::{AGENT_PROVIDERS, MANAGED_RUNTIME_PROVIDERS, is_key_only_provider, is_managed_runtime_provider, is_managed_tool_runtime};
use crate::reasoning::{ModelReasoningSupport, RETRY_WAITS};
use crate::releases::Blocklist;
use crate::relay::{RelayDependencies, SignInRelayClient};
use crate::remote::Relays;
use crate::sign_in::LocalSignInPages;
use codebot_app_services::{AppServices, Subscription};
use codebot_services::Cipher;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use tokio_util::sync::CancellationToken;

/// `PROVIDER_BLOCKLIST_FILE` (`src/main/app-update/update-feed.ts`).
pub const PROVIDER_BLOCKLIST_FILE: &str = "provider-runtime-blocklist.json";
/// The provider use file of `ProviderUseSettingsStore` (`application-services.ts`).
pub const PROVIDER_USE_FILE: &str = "codebot-provider-use-v1.json";
/// The first agent status at the start: read again every 250 ms, for up to 60 s, until the agent service answers.
const START_STATUS_TRIES: u32 = 240;
const START_STATUS_RETRY: std::time::Duration = std::time::Duration::from_millis(250);

/// `resolvePiCli` / `resolveOpencodeCli({ bundledExecutable })` / `resolveHermesCli()`: true when a working CLI of
/// the provider is found (`bundled`: the copy of the app, if any).
pub type CliResolver = Arc<dyn Fn(&'static str, Option<PathBuf>) -> BoxFuture<bool> + Send + Sync>;

/// What the app gives to [`ProviderAdmin::new`].
pub struct ProviderAdminOptions {
    /// The app data folder (`app.getPath("userData")`).
    pub user_data: PathBuf,
    /// The app's resource folder (`process.resourcesPath` packaged, `<repository>/.codebot-build` in development).
    pub resources: Option<PathBuf>,
    /// `app.isPackaged`.
    pub packaged: bool,
    pub services: AppServices,
    /// `runsAsServer` (`serverModeEnvironment || localServerChild`): the server also replaces an incomplete system CLI.
    pub server: bool,
    /// The root of the provider runtimes. `None`: `<user data>/provider-runtimes` (see [`runtime_root`]).
    pub runtime_root: Option<PathBuf>,
    /// The HTTP client of the downloads, release checks, probes and sign-in replays (tests send it to a local server).
    pub http: HttpClient,
}

/// The root of the provider runtimes for the app data folder: `providerRuntimeRoot({ appData, userDataOverride })`.
/// Electron's root is `<appData>/CodeBot/provider-runtimes`, the Electron app's data folder, or
/// `<--user-data-dir>/provider-runtimes`. The Tauri app chooses its data folder first (`CODEBOT_USER_DATA`, the
/// switch, or the Electron folder with `CODEBOT_TAURI_MIGRATE=1`), so the same root is `<user data>/provider-runtimes`;
/// a development run with its own folder keeps its own copies.
pub fn runtime_root(user_data: &Path) -> PathBuf {
    user_data.join("provider-runtimes")
}

/// The file of the bundled blocklist: packaged, `<resources>/provider-runtime-blocklist.json`; in development,
/// `resolve("provider-runtime-blocklist.json")` from the repository (the parent of `.codebot-build`).
pub fn blocklist_path(resources: Option<&Path>, packaged: bool) -> Option<PathBuf> {
    let resources = resources?;
    if packaged { Some(resources.join(PROVIDER_BLOCKLIST_FILE)) } else { resources.parent().map(|root| root.join(PROVIDER_BLOCKLIST_FILE)) }
}

/// `ProviderUseSettingsStore.load()` as a read: `(off, installed)`. A missing or invalid file gives empty lists.
pub fn read_provider_use(path: &Path) -> (Vec<String>, Vec<String>) {
    let Ok(text) = std::fs::read_to_string(path) else { return Default::default() };
    let Ok(Value::Object(file)) = serde_json::from_str::<Value>(&text) else { return Default::default() };
    if file.get("version").and_then(Value::as_f64) != Some(1.0) {
        return Default::default();
    }
    let Some(off) = file.get("off").and_then(Value::as_array) else { return Default::default() };
    let off: Option<Vec<String>> = off
        .iter()
        .map(|id| id.as_str().filter(|id| *id != "acp" && AGENT_PROVIDERS.contains(id)).map(str::to_owned))
        .collect();
    let Some(off) = off else { return Default::default() };
    let installed = match file.get("installed") {
        None => Vec::new(),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|id| is_managed_runtime_provider(id))
            .map(str::to_owned)
            .collect(),
        Some(_) => return Default::default(),
    };
    (off, installed)
}

static PROVIDER_USE_WRITES: Mutex<()> = Mutex::new(());

fn provider_use_readable(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else { return true };
    let Ok(value) = serde_json::from_str::<Value>(&text) else { return false };
    value.get("version").and_then(Value::as_f64) == Some(1.0)
        && value.get("off").is_some_and(Value::is_array)
        && value.get("installed").is_none_or(Value::is_array)
}

fn update_provider_use(path: &Path, change: impl FnOnce(&mut Vec<String>, &mut Vec<String>)) -> Result<(), String> {
    let _write = PROVIDER_USE_WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    if !provider_use_readable(path) {
        return Err(crate::texts::text("error.provider.useSettingsReadOnly"));
    }
    let (mut off, mut installed) = read_provider_use(path);
    change(&mut off, &mut installed);
    let file = if installed.is_empty() {
        serde_json::json!({ "version": 1, "off": off })
    } else {
        serde_json::json!({ "version": 1, "off": off, "installed": installed })
    };
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temporary, format!("{}\n", serde_json::to_string_pretty(&file).unwrap_or_default()))
        .and_then(|()| std::fs::rename(&temporary, path))
        .map_err(|error| {
            let _ = std::fs::remove_file(&temporary);
            error.to_string()
        })
}

pub fn save_provider_use(path: &Path, provider: &str, on: bool) -> Result<(), String> {
    update_provider_use(path, |off, _| {
        off.retain(|id| id != provider);
        if !on && provider != "acp" && AGENT_PROVIDERS.contains(&provider) {
            off.push(provider.to_owned());
        }
    })
}

pub fn save_installed_cli_choice(path: &Path, provider: &str, chosen: bool) -> Result<(), String> {
    if !is_managed_runtime_provider(provider) {
        return Ok(());
    }
    update_provider_use(path, |_, installed| {
        installed.retain(|id| id != provider);
        if chosen {
            installed.push(provider.to_owned());
        }
    })
}

#[derive(Default, PartialEq)]
struct ProviderUse {
    off: Vec<String>,
    installed: Vec<String>,
    in_projects: Vec<String>,
}

/// The options of the runtime manager that come from the rest of the app.
struct AppHooks {
    services: AppServices,
    use_file: PathBuf,
    current: Mutex<ProviderUse>,
    resolver: RwLock<Option<CliResolver>>,
}

impl AppHooks {
    fn read(&self) -> std::sync::MutexGuard<'_, ProviderUse> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads the provider use again; true when it changed.
    async fn refresh(&self) -> bool {
        let (off, installed) = read_provider_use(&self.use_file);
        let in_projects = self.services.agents().project_providers_on().await.unwrap_or_default();
        let next = ProviderUse { off, installed, in_projects };
        let mut current = self.read();
        let changed = *current != next;
        *current = next;
        changed
    }

    fn resolver(&self) -> Option<CliResolver> {
        self.resolver.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl RuntimeHooks for AppHooks {
    fn is_provider_on(&self, provider: &str) -> bool {
        let current = self.read();
        !current.off.iter().any(|off| off == provider) || current.in_projects.iter().any(|on| on == provider)
    }

    fn update_runtime(
        &self,
        runtime: &'static str,
        install: Install,
        cancel: CancellationToken,
        on_wait: Box<dyn Fn() + Send + Sync>,
    ) -> BoxFuture<Result<()>> {
        if is_managed_tool_runtime(runtime) {
            return Box::pin(async move {
                install();
                Ok(())
            });
        }
        let agents = self.services.agents();
        Box::pin(async move {
            let cancelled: codebot_app_services::Cancelled = Box::pin(async move { cancel.cancelled().await });
            agents.update_provider_cli(runtime, install, cancelled, on_wait).await.map_err(Into::into)
        })
    }

    fn executables_in_use(&self) -> Vec<PathBuf> {
        self.services.agents().running_provider_clis()
    }

    fn cli_found(&self, provider: &'static str, bundled: Option<PathBuf>) -> BoxFuture<bool> {
        match self.resolver() {
            Some(resolver) => resolver(provider, bundled),
            None => Box::pin(async { false }),
        }
    }
}

/// `createSystemCliTracker` and the Hermes part of `trackSystemCliVersions`.
#[derive(Default)]
struct SystemCliTracker {
    incomplete_started: Mutex<HashSet<String>>,
}

/// The provider administration (see the module documentation).
pub struct ProviderAdmin {
    services: AppServices,
    server: bool,
    http: HttpClient,
    runtimes: ProviderRuntimeManager,
    hermes: Arc<HermesInstaller>,
    credentials: Arc<ProviderCredentialStore>,
    custom: Arc<CustomProviderStore>,
    reasoning: ModelReasoningSupport,
    changes: Arc<CustomProviderChanges>,
    sign_in_pages: Arc<LocalSignInPages>,
    relays: Relays,
    hooks: Arc<AppHooks>,
    tracker: SystemCliTracker,
    ready: tokio::sync::OnceCell<()>,
    started: OnceLock<()>,
    background: CancellationToken,
    subscription: Mutex<Option<Subscription>>,
    wired: OnceLock<()>,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default()
}

impl ProviderAdmin {
    /// Makes the parts and reads the key and endpoint files (`providerCredentials.load()`, `customProviders.load()`).
    /// The runtimes are read by [`ProviderAdmin::ready`]; [`ProviderAdmin::start`] starts the background work.
    pub fn new<C: Cipher + Clone + 'static>(options: ProviderAdminOptions, cipher: C) -> Self {
        let ProviderAdminOptions { user_data, resources, packaged, services, server, runtime_root: root, http } = options;
        let downloads = user_data.join("provider-runtimes").join(".downloads");
        let hooks = Arc::new(AppHooks {
            services: services.clone(),
            use_file: user_data.join(PROVIDER_USE_FILE),
            current: Mutex::default(),
            resolver: RwLock::default(),
        });
        let platform = crate::providers::node_platform().to_owned();
        let hermes_hooks = Arc::clone(&hooks);
        let hermes_services = services.clone();
        let hermes = HermesInstaller::new(HermesOptions {
            download_root: downloads.clone(),
            refresh_provider: Arc::new(move || {
                let agents = hermes_services.agents();
                Box::pin(async move { agents.refresh_provider("hermes").await.map(|_| ()).map_err(Into::into) })
            }),
            hermes_found: Arc::new(move || match hermes_hooks.resolver() {
                Some(resolver) => resolver("hermes", None),
                None => Box::pin(async { false }),
            }),
            configured: Arc::new(|| crate::manager::configured_cli_path("hermes").is_some()),
            platform: platform.clone(),
            http: http.clone(),
            home: home(),
        });
        let bundled = blocklist_path(resources.as_deref(), packaged).and_then(|path| std::fs::read_to_string(path).ok());
        let feed = services.clone();
        let blocklist = Blocklist::new(bundled.as_deref(), Box::new(move || feed.shell().update_feed_file_url(PROVIDER_BLOCKLIST_FILE)));
        let root = root.unwrap_or_else(|| runtime_root(&user_data));
        let runtime_hooks: Arc<dyn RuntimeHooks> = hooks.clone();
        let mut manager = ManagerOptions::new(root, Some(downloads), runtime_hooks);
        manager.http = http.clone();
        manager.hermes = Some(Arc::clone(&hermes));
        manager.blocklist = blocklist;
        let runtimes = ProviderRuntimeManager::new(manager);
        let credentials = Arc::new(ProviderCredentialStore::new(user_data.join(PROVIDER_CREDENTIAL_FILE), Box::new(cipher.clone())));
        if let Some(failure) = credentials.load() {
            tracing::warn!(
                target: "application-services",
                "CodeBot could not read the provider key file ({}). It was left unchanged.",
                failure.name()
            );
        }
        let custom = Arc::new(CustomProviderStore::new(user_data.join(CUSTOM_PROVIDERS_FILE), Box::new(cipher)));
        if let Err(failure) = custom.load() {
            tracing::warn!(target: "application-services", "CodeBot could not read the custom endpoints: {}", failure.message);
        }
        let source = Arc::clone(&custom);
        let reasoning = ModelReasoningSupport::new(Arc::new(move || source.configs()), http.clone());
        let changes =
            Arc::new(CustomProviderChanges::new(Arc::clone(&custom), services.clone(), runtimes.clone(), Some(reasoning.clone())));
        let sign_in_pages = Arc::new(LocalSignInPages::new(services.clone(), platform, http.clone()));
        let shell = services.clone();
        let relays = Relays::new(SignInRelayClient::new(RelayDependencies::new(Arc::new(move |url: String| {
            let shell = shell.shell();
            Box::pin(async move { Ok(shell.open_link(&url).await?) })
        }))));
        Self {
            services,
            server,
            http,
            runtimes,
            hermes,
            credentials,
            custom,
            reasoning,
            changes,
            sign_in_pages,
            relays,
            hooks,
            tracker: SystemCliTracker::default(),
            ready: tokio::sync::OnceCell::new(),
            started: OnceLock::new(),
            background: CancellationToken::new(),
            subscription: Mutex::default(),
            wired: OnceLock::new(),
        }
    }

    /// True for the first caller only: the app wires the instance once (its stop step, the ports of other crates).
    pub fn first_wiring(&self) -> bool {
        self.wired.set(()).is_ok()
    }

    /// The relayed sign-ins of other servers' providers.
    pub fn relays(&self) -> &Relays {
        &self.relays
    }

    /// `signInRelayClient`: the one relay client of the app (the MCP sign-ins use it too).
    pub fn relay_client(&self) -> &SignInRelayClient {
        self.relays.client()
    }

    pub fn runtimes(&self) -> &ProviderRuntimeManager {
        &self.runtimes
    }

    pub fn credentials(&self) -> &Arc<ProviderCredentialStore> {
        &self.credentials
    }

    pub fn custom_providers(&self) -> &Arc<CustomProviderStore> {
        &self.custom
    }

    /// `modelReasoning.configs()`: the custom endpoint configs for the agent service (`customProviders` of its
    /// options), with the models that cannot think.
    pub fn custom_provider_configs(&self) -> Vec<Value> {
        self.reasoning.configs()
    }

    pub fn custom_provider_changes(&self) -> &Arc<CustomProviderChanges> {
        &self.changes
    }

    pub fn sign_in_pages(&self) -> &Arc<LocalSignInPages> {
        &self.sign_in_pages
    }

    pub fn hermes(&self) -> &Arc<HermesInstaller> {
        &self.hermes
    }

    pub fn services(&self) -> &AppServices {
        &self.services
    }

    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    /// Gives the CLI resolver of the agent host (`resolvePiCli`, `resolveOpencodeCli`, `resolveHermesCli`). Until it is
    /// set, no CLI counts as found.
    pub fn set_cli_resolver(&self, resolver: CliResolver) {
        *self.hooks.resolver.write().unwrap_or_else(PoisonError::into_inner) = Some(resolver);
    }

    /// `providerRuntimes.initialize()` with the provider use read first. Every channel waits for it, as Electron
    /// registers its handlers after it.
    pub async fn ready(&self) {
        self.ready
            .get_or_init(|| async {
                self.hooks.refresh().await;
                if let Err(failure) = self.runtimes.initialize().await {
                    tracing::warn!(target: "provider-runtimes", "The provider runtimes were not read: {}", failure.message);
                }
            })
            .await;
    }

    /// The provider use changed (`saveProviderUse`, `projectProvidersChanged`): reads it again, then
    /// `providerRuntimes.providerUseChanged()`.
    pub async fn provider_use_changed(&self) {
        self.hooks.refresh().await;
        self.runtimes.provider_use_changed().await;
    }

    /// The background work of the app start (once): the runtime status for the renderer (`on("status",
    /// forwardProviderRuntimeStatus)`), the tool runtime downloads when the setup is not complete or an MCP server is
    /// on (`setup_completed` reads `setupState.completed`), the system CLI tracker on the agent events, the update
    /// checks, the agent runtimes after a tool runtime is ready, and the reasoning probe of the custom endpoints with its
    /// retries.
    ///
    /// The status listener is in place before the first renderer call can start a download (in Electron the handlers
    /// come after it), so it also sees the first status of the start-up downloads.
    pub fn start(
        self: &Arc<Self>,
        setup_completed: impl FnOnce() -> bool + Send + 'static,
        forward: impl Fn(&Value) + Send + Sync + 'static,
    ) {
        if self.started.set(()).is_err() {
            return;
        }
        self.runtimes.on_status(forward);
        let admin = Arc::clone(self);
        tokio::spawn(async move {
            admin.ready().await;
            let completed = tokio::task::spawn_blocking(setup_completed).await.unwrap_or(false);
            let mcp_servers_on = || async { admin.services.agents().enabled_mcp_servers().await.is_ok_and(|servers| !servers.is_empty()) };
            if !completed || mcp_servers_on().await {
                let runtimes = admin.runtimes.clone();
                tokio::spawn(async move { runtimes.ensure_tool_runtimes().await });
            }
            // `trackSystemCliVersions(service.getStatus())`. In Electron the agent service exists before this line; here
            // its owner may install it after the provider admin starts (the not-ready default fails), so the first
            // status is read again until the service answers (QA-E2E-B `qb3`: no `hermes` row until a later event).
            let first = Arc::downgrade(&admin);
            let stop = admin.background.clone();
            tokio::spawn(async move {
                for _ in 0..START_STATUS_TRIES {
                    let Some(admin) = first.upgrade() else { return };
                    if let Ok(status) = admin.services.agents().get_status().await {
                        admin.track(&status);
                        return;
                    }
                    drop(admin);
                    tokio::select! {
                        () = stop.cancelled() => return,
                        () = tokio::time::sleep(START_STATUS_RETRY) => {}
                    }
                }
            });
            let handle = tokio::runtime::Handle::current();
            let listener = Arc::downgrade(&admin);
            let subscription = admin.services.agent_events().subscribe(move |name, args| {
                let Some(admin) = listener.upgrade() else { return };
                if name != "event" {
                    return;
                }
                let Some(event) = args.get(0) else { return };
                match event.get("type").and_then(Value::as_str) {
                    Some("status") => {
                        if let Some(status) = event.get("status") {
                            let _guard = handle.enter();
                            admin.track(status);
                            let changed = Arc::clone(&admin);
                            handle.spawn(async move {
                                if changed.hooks.refresh().await {
                                    changed.runtimes.provider_use_changed().await;
                                }
                            });
                        }
                    }
                    Some("agents-changed") if admin.server => {
                        let current = Arc::clone(&admin);
                        handle.spawn(async move {
                            if let Ok(status) = current.services.agents().get_status().await {
                                current.track_cli_versions(&status);
                            }
                        });
                    }
                    _ => {}
                }
            });
            *admin.subscription.lock().unwrap_or_else(PoisonError::into_inner) = Some(subscription);
            admin.runtimes.start_update_checks(None);
            let services = admin.services.clone();
            admin.runtimes.on_ready(move |runtime| {
                if is_managed_tool_runtime(runtime) {
                    let agents = services.agents();
                    tokio::spawn(async move {
                        let _ = agents.refresh_all_agent_runtimes("after-background-work").await;
                    });
                }
            });
            let probe = Arc::clone(&admin);
            let stop = admin.background.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = probe.retry_model_reasoning() => {}
                    () = stop.cancelled() => {}
                }
            });
        });
    }

    async fn retry_model_reasoning(&self) {
        for wait in RETRY_WAITS {
            tokio::time::sleep(wait).await;
            let (changed, unreachable) = self.reasoning.refresh().await;
            if changed {
                let _ = self.services.agents().reload_custom_provider_config("opencode").await;
            }
            if !unreachable {
                return;
            }
        }
    }

    /// `trackSystemCliVersions(status)`: the system CLI versions, then the Hermes row for the installer.
    fn track(self: &Arc<Self>, status: &Value) {
        self.track_cli_versions(status);
        let hermes = status
            .get("providers")
            .and_then(Value::as_array)
            .and_then(|rows| rows.iter().find(|row| row.get("id").and_then(Value::as_str) == Some("hermes")))
            .cloned();
        self.hermes.set_provider(hermes);
    }

    /// `trackSystemCliVersionsOnly(status)` (`createSystemCliTracker`).
    fn track_cli_versions(self: &Arc<Self>, status: &Value) {
        let mut copy_in_use = false;
        let mut incomplete = Vec::new();
        for row in status.get("providers").and_then(Value::as_array).into_iter().flatten() {
            let Some(id) = row.get("id").and_then(Value::as_str).filter(|id| is_managed_runtime_provider(id)) else { continue };
            let system = row.get("cliSource").and_then(Value::as_str) == Some("system");
            let version = if system { row.get("version").and_then(Value::as_str) } else { None };
            let cli_incomplete = row.get("cliIncomplete") == Some(&Value::Bool(true));
            if self.runtimes.set_system_version(id, version, cli_incomplete) {
                copy_in_use = true;
            }
            if !self.server || self.hooks.read().off.iter().any(|off| off == id) {
                continue;
            }
            if cli_incomplete {
                incomplete.push(id.to_owned());
            }
        }
        if !incomplete.is_empty() {
            let admin = Arc::clone(self);
            tokio::spawn(async move { admin.replace_incomplete_clis(incomplete).await });
        }
        if copy_in_use {
            let admin = Arc::clone(self);
            tokio::spawn(async move { admin.runtimes.provider_use_changed().await });
        }
    }

    /// `replacesIncompleteCli(...)` and `startDownload(runtime)` for the server.
    async fn replace_incomplete_clis(&self, runtimes: Vec<String>) {
        let mut used: Option<HashSet<String>> = None;
        for runtime in runtimes {
            if self.tracker.incomplete_started.lock().unwrap_or_else(PoisonError::into_inner).contains(&runtime)
                || self.hooks.read().installed.contains(&runtime)
            {
                continue;
            }
            let phase = self.runtimes.get_status()["providers"][&runtime]["phase"].as_str().map(str::to_owned);
            if phase.as_deref() != Some("not-downloaded") {
                continue;
            }
            if used.is_none() {
                let agents = self.services.agents().list_agents().await.unwrap_or_default();
                used = Some(
                    agents
                        .iter()
                        .filter_map(|agent| agent.get("provider").and_then(Value::as_str))
                        .map(|provider| if is_key_only_provider(provider) { "pi".to_owned() } else { provider.to_owned() })
                        .collect(),
                );
            }
            if !used.as_ref().is_some_and(|used| used.contains(&runtime)) {
                continue;
            }
            if !self.tracker.incomplete_started.lock().unwrap_or_else(PoisonError::into_inner).insert(runtime.clone()) {
                continue;
            }
            let runtimes = self.runtimes.clone();
            tokio::spawn(async move {
                let _ = runtimes.download(&runtime).await;
            });
        }
    }

    /// The stop step of `TEARDOWN_ORDER.providerRuntimes`: the update checks and the reasoning retries end, then
    /// `providerRuntimes.stop()`.
    pub async fn stop(&self) {
        self.background.cancel();
        self.subscription.lock().unwrap_or_else(PoisonError::into_inner).take();
        self.runtimes.stop().await;
    }
}

/// The managed providers, for the callers that list the runtimes.
pub fn managed_providers() -> &'static [&'static str] {
    &MANAGED_RUNTIME_PROVIDERS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::mock::{Answer, Seen, Server};
    use codebot_app_services::{AgentService, ServiceError};
    use std::time::Duration;

    #[derive(Clone)]
    struct NoCipher;

    impl Cipher for NoCipher {
        fn can_persist(&self) -> bool {
            false
        }
        fn encrypt(&self, _plain: &str) -> std::result::Result<Vec<u8>, codebot_services::ServiceError> {
            Err(codebot_services::ServiceError::failed("No cipher."))
        }
        fn decrypt(&self, _sealed: &[u8]) -> std::result::Result<String, codebot_services::ServiceError> {
            Err(codebot_services::ServiceError::failed("No cipher."))
        }
    }

    /// An agent service with one MCP server on.
    struct McpServerOn;

    #[async_trait::async_trait]
    impl AgentService for McpServerOn {
        async fn enabled_mcp_servers(&self) -> std::result::Result<Vec<Value>, ServiceError> {
            Ok(vec![serde_json::json!({ "id": "files", "name": "files" })])
        }
    }

    /// A started app whose downloads and release checks all get `503` from a local server, with the phases of Bun that
    /// the renderer is sent.
    async fn started(setup_completed: bool, mcp_server_on: bool) -> (Arc<ProviderAdmin>, Arc<Mutex<Vec<String>>>, Server, tempfile::TempDir) {
        let folder = tempfile::tempdir().unwrap();
        let server = Server::start(Arc::new(|_: &Seen| Answer::new(503, "busy"))).await;
        let services = AppServices::not_ready();
        if mcp_server_on {
            services.install_agents(Arc::new(McpServerOn));
        }
        let options = ProviderAdminOptions {
            user_data: folder.path().to_path_buf(),
            resources: None,
            packaged: false,
            services,
            server: false,
            runtime_root: None,
            http: HttpClient::new(Some(server.rewrite())),
        };
        let admin = Arc::new(ProviderAdmin::new(options, NoCipher));
        let phases = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&phases);
        admin.start(
            move || setup_completed,
            move |snapshot| {
                let phase = snapshot["toolRuntimes"]["bun"]["phase"].as_str().unwrap_or_default().to_owned();
                seen.lock().unwrap().push(phase);
            },
        );
        (admin, phases, server, folder)
    }

    async fn bun_phase_becomes(admin: &ProviderAdmin, phase: &str) {
        for _ in 0..500 {
            if admin.runtimes().get_status()["toolRuntimes"]["bun"]["phase"] == phase {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("Bun did not become {phase}: {}", admin.runtimes().get_status()["toolRuntimes"]["bun"]);
    }

    #[tokio::test]
    async fn a_new_setup_downloads_the_tool_runtimes_at_the_start() {
        let (admin, phases, server, _folder) = started(false, false).await;
        bun_phase_becomes(&admin, "download-error").await;
        let bun = &admin.runtimes().get_status()["toolRuntimes"]["bun"];
        assert_eq!(bun["message"], crate::texts::text_with("error.provider.downloadHttp", &[("status", "503".to_owned())]));
        let phases = phases.lock().unwrap().clone();
        assert!(phases.iter().any(|phase| phase == "downloading"), "{phases:?}");
        assert!(phases.iter().any(|phase| phase == "download-error"), "{phases:?}");
        assert!(server.requests().iter().any(|seen| seen.path.contains("bun")));
        admin.stop().await;
    }

    #[tokio::test]
    async fn an_mcp_server_downloads_the_tool_runtimes_after_the_setup() {
        let (admin, _phases, _server, _folder) = started(true, true).await;
        bun_phase_becomes(&admin, "download-error").await;
        admin.stop().await;
    }

    #[tokio::test]
    async fn a_finished_setup_without_mcp_servers_downloads_nothing() {
        let (admin, phases, server, _folder) = started(true, false).await;
        for _ in 0..500 {
            if !phases.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!phases.lock().unwrap().is_empty(), "the update check sends the status");
        assert!(phases.lock().unwrap().iter().all(|phase| phase == "not-downloaded"));
        assert!(!server.requests().iter().any(|seen| seen.path.contains("bun-")));
        admin.stop().await;
    }

    /// An agent service whose status has Hermes as not installed.
    struct HermesNotInstalled;

    #[async_trait::async_trait]
    impl AgentService for HermesNotInstalled {
        async fn get_status(&self) -> std::result::Result<Value, ServiceError> {
            Ok(serde_json::json!({ "providers": [{ "id": "hermes", "state": "not-installed", "version": null }] }))
        }
    }

    /// QA-E2E-B `qb3`: the agent service is installed after the start; the first status still reaches the Hermes row
    /// (Electron: `trackSystemCliVersions(service.getStatus())` at the start gives `not-downloaded`).
    #[tokio::test]
    async fn an_agent_service_installed_after_the_start_gives_the_hermes_row() {
        let folder = tempfile::tempdir().unwrap();
        let server = Server::start(Arc::new(|_: &Seen| Answer::new(503, "busy"))).await;
        let services = AppServices::not_ready();
        let options = ProviderAdminOptions {
            user_data: folder.path().to_path_buf(),
            resources: None,
            packaged: false,
            services: services.clone(),
            server: false,
            runtime_root: None,
            http: HttpClient::new(Some(server.rewrite())),
        };
        let admin = Arc::new(ProviderAdmin::new(options, NoCipher));
        admin.start(|| true, |_| {});
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(admin.runtimes().get_status()["providers"].get("hermes").is_none());
        services.install_agents(Arc::new(HermesNotInstalled));
        let expected = if cfg!(any(target_os = "macos", target_os = "linux")) { Some("not-downloaded") } else { None };
        let mut phase = None;
        for _ in 0..200 {
            phase = admin.runtimes().get_status()["providers"].get("hermes").map(|row| row["phase"].clone());
            if phase.is_some() || expected.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(phase.as_ref().and_then(Value::as_str), expected);
        admin.stop().await;
    }

    #[test]
    fn the_provider_use_is_saved_and_read_back() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(PROVIDER_USE_FILE);
        save_provider_use(&path, "grok", false).unwrap();
        save_provider_use(&path, "kimi", false).unwrap();
        save_provider_use(&path, "grok", true).unwrap();
        save_installed_cli_choice(&path, "codex", true).unwrap();
        assert_eq!(read_provider_use(&path), (vec!["kimi".to_owned()], vec!["codex".to_owned()]));
        save_installed_cli_choice(&path, "codex", false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), serde_json::json!({ "version": 1, "off": ["kimi"] }));
        std::fs::write(&path, "{ not json").unwrap();
        assert!(save_provider_use(&path, "grok", false).unwrap_err().contains("cannot be read"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn provider_use_reads_like_the_store() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(PROVIDER_USE_FILE);
        assert_eq!(read_provider_use(&path), (Vec::new(), Vec::new()));
        std::fs::write(&path, r#"{"version":1,"off":["grok","kimi"],"installed":["codex","nope"]}"#).unwrap();
        assert_eq!(read_provider_use(&path), (vec!["grok".to_owned(), "kimi".to_owned()], vec!["codex".to_owned()]));
        std::fs::write(&path, r#"{"version":1,"off":["acp"]}"#).unwrap();
        assert_eq!(read_provider_use(&path), (Vec::new(), Vec::new()));
        std::fs::write(&path, r#"{"version":2,"off":[]}"#).unwrap();
        assert_eq!(read_provider_use(&path), (Vec::new(), Vec::new()));
    }

    #[test]
    fn the_blocklist_file_follows_the_build() {
        let resources = Path::new("/repo/.codebot-build");
        assert_eq!(blocklist_path(Some(resources), false), Some(PathBuf::from("/repo/provider-runtime-blocklist.json")));
        assert_eq!(
            blocklist_path(Some(Path::new("/App/Resources")), true),
            Some(PathBuf::from("/App/Resources/provider-runtime-blocklist.json"))
        );
        assert_eq!(blocklist_path(None, true), None);
    }
}
