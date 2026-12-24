//! The shared services of the app: the services that many channel groups call and that one worker each ports.
//!
//! | Service | Trait | TypeScript | Owner | Not ready (the default) |
//! | --- | --- | --- | --- | --- |
//! | agent service | [`AgentService`] | `src/backend/agent-service.ts` | RT-WIRE3 + REV-THREADS | [`NotReadyAgents`] |
//! | account | [`CentralAuth`] | `src/main/central-auth-manager.ts` | AUTH | [`SignedOutAccount`] |
//! | host | [`HostService`] | `src/main/host-service.ts` | SRV2 | [`NotReadyHost`] |
//! | remote servers | [`RemoteServers`] | `src/main/remote-server-manager.ts` | SRV1 | [`NoRemoteServers`] |
//! | skills | [`SkillService`] | `src/main/skill-marketplace-service.ts` | CATALOG | [`NotReadySkills`] |
//! | shell effects | [`ShellEffects`] | `shell`, `clipboard`, `dialog` of Electron's main process | CORE3 | [`NoShell`] |
//!
//! Rules (also in `crates/tauri-shell/tools/tauri-ipc.md`, "Cross-service dependencies"):
//! - A dependent never keeps its own copy of these services. It reads the service from [`AppServices`] at the time of
//!   each call (`services.agents()`), because the owner installs the real service later than the dependents register.
//! - Every trait method has a default body: the answer of a not-ready (or signed-out) Electron app. Reads of lists give
//!   an empty list, other calls fail with [`ServiceError::not_ready`] ("CodeBot is not ready."); the account is
//!   signed out ([`ServiceError::sign_in_first`]); the remote servers know no server ([`ServiceError::server_not_found`]).
//!   The doc of each method says which.
//! - The owner implements the trait on its service and installs it with `install_*`, in its group's `register`
//!   (`crates/core/src/channels/`). It overrides the methods it has ported; the others keep the default.
//! - A dependent that needs a method that is not here adds it, with the TypeScript signature in its doc and a
//!   not-ready default, and tells the owner in `69bec9a41:docs/rust-migration/status/integration-health.md`.
//! - Values are JSON in the shape of the TypeScript type named in the doc (`packages/contracts`), as on the IPC
//!   channels. Ids and flags are plain Rust values.
//! - Events: [`Events`]. The owner publishes on the service's event hub ([`AppServices::agent_events`], ...); the hub
//!   stays the same when the service is installed, so a dependent can subscribe at its `register`.
pub mod account;
pub mod agents;
pub mod browser;
pub mod chat_invitations;
pub mod error;
pub mod events;
pub mod host;
pub mod native_tools;
pub mod parent;
pub mod path_grants;
pub mod servers;
pub mod shell;
pub mod skills;

pub use account::{AuthRequest, CentralAuth, FormField, FormValue, HostSiteCredential, SignedOutAccount};
pub use browser::{AgentBrowser, AgentBrowserCall, AgentCard, AgentCards, AgentSecretPrepared, NoAgentBrowser, SiteMemories, StepParser};
pub use agents::{AgentChat, AgentService, RoutineTimerControl, AvatarImage, Cancelled, NotReadyAgents, OpenExternal, Persist, ProviderCliInstall};
pub use error::ServiceError;
pub use events::{Events, Subscription};
pub use host::{HostService, NotReadyHost};
pub use parent::{AccountSession, LocalServerChild, MarketplaceAccount, ParentApp, ParentSession, marketplace_account};
pub use servers::{Decoder, NoRemoteServers, RemoteDesktopFailure, RemoteRequestInit, RemoteServers};
pub use shell::{APP_FOCUS, CHAT_WINDOWS, MAIN_WINDOW_FOCUS, NoShell, ShellEffects};
pub use skills::{NotReadySkills, SkillService};

use std::sync::{Arc, PoisonError, RwLock};

/// The handles of the shared services. Cheap to clone; every clone sees the same services. Starts with the not-ready
/// services ([`AppServices::not_ready`]).
#[derive(Clone)]
pub struct AppServices(Arc<Slots>);

struct Slots {
    agents: RwLock<Arc<dyn AgentService>>,
    account: RwLock<Arc<dyn CentralAuth>>,
    host: RwLock<Arc<dyn HostService>>,
    servers: RwLock<Arc<dyn RemoteServers>>,
    skills: RwLock<Arc<dyn SkillService>>,
    shell: RwLock<Arc<dyn ShellEffects>>,
    /// The agents' browser (the app shell's; [`NoAgentBrowser`] until it is installed).
    browser: RwLock<Arc<dyn AgentBrowser>>,
    /// The desktop app that started this process as a local server child (HEADLESS); `None` in the app itself.
    parent: RwLock<Option<Arc<dyn ParentApp>>>,
    agent_events: Arc<Events>,
    account_events: Arc<Events>,
    host_events: Arc<Events>,
    server_events: Arc<Events>,
    shell_events: Arc<Events>,
}

impl Default for AppServices {
    fn default() -> Self {
        Self::not_ready()
    }
}

fn read<T: ?Sized>(slot: &RwLock<Arc<T>>) -> Arc<T> {
    Arc::clone(&slot.read().unwrap_or_else(PoisonError::into_inner))
}

fn write<T: ?Sized>(slot: &RwLock<Arc<T>>, service: Arc<T>) {
    *slot.write().unwrap_or_else(PoisonError::into_inner) = service;
}

impl AppServices {
    /// No service is ready: the agent service is not ready, the account is signed out, the host is not ready and no
    /// remote server is known.
    pub fn not_ready() -> Self {
        Self(Arc::new(Slots {
            agents: RwLock::new(Arc::new(NotReadyAgents)),
            account: RwLock::new(Arc::new(SignedOutAccount)),
            host: RwLock::new(Arc::new(NotReadyHost)),
            servers: RwLock::new(Arc::new(NoRemoteServers)),
            skills: RwLock::new(Arc::new(NotReadySkills)),
            shell: RwLock::new(Arc::new(NoShell)),
            browser: RwLock::new(Arc::new(NoAgentBrowser)),
            parent: RwLock::new(None),
            agent_events: Arc::default(),
            account_events: Arc::default(),
            host_events: Arc::default(),
            server_events: Arc::default(),
            shell_events: Arc::default(),
        }))
    }

    /// The agent service now (`AgentService` of `src/backend/agent-service.ts`).
    pub fn agents(&self) -> Arc<dyn AgentService> {
        read(&self.0.agents)
    }

    /// The account now (`CentralAuthManager`).
    pub fn account(&self) -> Arc<dyn CentralAuth> {
        read(&self.0.account)
    }

    /// The host now (`HostService`).
    pub fn host(&self) -> Arc<dyn HostService> {
        read(&self.0.host)
    }

    /// The remote servers now (`RemoteServerManager`).
    pub fn servers(&self) -> Arc<dyn RemoteServers> {
        read(&self.0.servers)
    }

    /// The skills now (`SkillMarketplaceService` and its local library).
    pub fn skills(&self) -> Arc<dyn SkillService> {
        read(&self.0.skills)
    }

    /// The shell's effects now (links, clipboard, dialogs; [`ShellEffects`]).
    pub fn shell(&self) -> Arc<dyn ShellEffects> {
        read(&self.0.shell)
    }

    /// The agents' browser now (`BrowserHost.handleDynamicTool`; [`AgentBrowser`]).
    pub fn browser(&self) -> Arc<dyn AgentBrowser> {
        read(&self.0.browser)
    }

    /// Installs the agents' browser (the app shell, once its browser service exists).
    pub fn install_browser(&self, browser: Arc<dyn AgentBrowser>) {
        write(&self.0.browser, browser);
    }

    /// Installs the shell's effects (the Tauri shell, once, after the core starts).
    pub fn install_shell(&self, effects: Arc<dyn ShellEffects>) {
        write(&self.0.shell, effects);
    }

    /// Installs the skills (their owner, once).
    pub fn install_skills(&self, service: Arc<dyn SkillService>) {
        write(&self.0.skills, service);
    }

    /// Installs the agent service (its owner, once).
    pub fn install_agents(&self, service: Arc<dyn AgentService>) {
        write(&self.0.agents, service);
    }

    /// Installs the account (its owner, once).
    pub fn install_account(&self, service: Arc<dyn CentralAuth>) {
        write(&self.0.account, service);
    }

    /// Installs the host (its owner, once).
    pub fn install_host(&self, service: Arc<dyn HostService>) {
        write(&self.0.host, service);
    }

    /// Installs the remote servers (its owner, once).
    pub fn install_servers(&self, service: Arc<dyn RemoteServers>) {
        write(&self.0.servers, service);
    }

    /// The desktop app that started this process as a local server child (`localServerChild` of
    /// `src/main/index.ts`), or `None` in the app itself.
    pub fn parent(&self) -> Option<Arc<dyn ParentApp>> {
        self.0.parent.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Installs the desktop app of a local server child (HEADLESS, once, before the child serves).
    pub fn install_parent(&self, parent: Arc<dyn ParentApp>) {
        *self.0.parent.write().unwrap_or_else(PoisonError::into_inner) = Some(parent);
    }

    /// The account of the marketplace reads now (`localServerChild ? localServerMarketplace : centralAuth`;
    /// [`marketplace_account`]): read at each call, so a parent or an account installed later counts.
    pub fn marketplace_account(&self) -> Arc<dyn MarketplaceAccount> {
        marketplace_account(self.parent(), self.account())
    }

    /// The events of the agent service (`AgentServiceEvents` of agent-service.ts: `on`/`off`).
    pub fn agent_events(&self) -> &Arc<Events> {
        &self.0.agent_events
    }

    /// The events of the account (`CentralAuthEvents`: `changed` with the new `CentralAuthState`).
    pub fn account_events(&self) -> &Arc<Events> {
        &self.0.account_events
    }

    /// The events of the host (`HostEvents` of host-service.ts, such as `changed` with the new `HostStatus`).
    pub fn host_events(&self) -> &Arc<Events> {
        &self.0.host_events
    }

    /// The events of the remote servers (`RemoteServerEvents` of remote-server-manager.ts).
    pub fn server_events(&self) -> &Arc<Events> {
        &self.0.server_events
    }

    /// The events that the shell publishes (owner CORE3): `mainWindowFocus` with `[focused]` (Electron's
    /// `mainWindow.on("focus")` / `on("blur")`, and once at the start when the main window has the focus).
    pub fn shell_events(&self) -> &Arc<Events> {
        &self.0.shell_events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::{Value, json};

    struct TwoAgents;

    #[async_trait]
    impl AgentService for TwoAgents {
        async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
            Ok(vec![json!({ "id": "a" }), json!({ "id": "b" })])
        }
    }

    #[tokio::test]
    async fn the_services_start_not_ready_and_an_installed_service_is_seen_by_every_clone() {
        let services = AppServices::not_ready();
        let dependent = services.clone();
        assert_eq!(dependent.agents().list_agents().await, Ok(Vec::new()));
        assert_eq!(dependent.agents().get_status().await, Err(ServiceError::not_ready()));
        services.install_agents(Arc::new(TwoAgents));
        assert_eq!(dependent.agents().list_agents().await.map(|agents| agents.len()), Ok(2));
        // A method the owner has not ported keeps the not-ready answer.
        assert_eq!(dependent.agents().get_status().await, Err(ServiceError::not_ready()));
    }

    #[tokio::test]
    async fn the_account_is_signed_out_the_host_not_ready_and_no_server_is_known() {
        let services = AppServices::default();
        let account = services.account();
        assert_eq!(account.get_state().await, Ok(json!({ "status": "signed_out" })));
        assert!(!account.has_session().await);
        assert_eq!(account.host_site_credential("h").await, None);
        let refused = account.get_signed_in_user().await.unwrap_err();
        assert_eq!(refused, ServiceError::sign_in_first());
        assert_eq!(refused.reference.as_deref(), Some("http/401/unauthorized"));
        assert_eq!(
            account.request_authorized("/v2/skills", AuthRequest::get(), None).await,
            Err(ServiceError::sign_in_first())
        );
        assert_eq!(services.host().get_status().await, Err(ServiceError::not_ready()));
        assert_eq!(services.host().get_mobile_connect_host().await, None);
        let servers = services.servers();
        assert_eq!(servers.list().await, Vec::<Value>::new());
        assert_eq!(servers.active_server_id().await, "local");
        assert!(!servers.supports_capability("s1", "workflows").await);
        assert_eq!(
            servers.request("s1", "/api/team/v1/agents", RemoteRequestInit::default()).await,
            Err(ServiceError::server_not_found())
        );
    }

    #[test]
    fn the_events_hub_stays_when_a_service_is_installed() {
        let services = AppServices::not_ready();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let subscription = services.account_events().subscribe(move |name, args| {
            record.lock().unwrap().push((name.to_owned(), args.clone()));
        });
        services.install_account(Arc::new(SignedOutAccount));
        services.account_events().publish("changed", &json!([{ "status": "signed_out" }]));
        drop(subscription);
        services.account_events().publish("changed", &json!([{ "status": "loading" }]));
        assert_eq!(*seen.lock().unwrap(), vec![("changed".to_owned(), json!([{ "status": "signed_out" }]))]);
    }

    struct Desktop;

    #[async_trait]
    impl ParentApp for Desktop {
        async fn request_authorized(&self, path: &str, _init: AuthRequest) -> Result<Value, ServiceError> {
            Ok(json!({ "from": "desktop", "path": path }))
        }
    }

    #[tokio::test]
    async fn the_marketplace_account_is_the_desktop_app_once_a_parent_is_installed() {
        let services = AppServices::not_ready();
        let dependent = services.clone();
        assert!(dependent.parent().is_none(), "the app itself has no parent");
        // The account: signed out.
        let read = |services: &AppServices| {
            let account = services.marketplace_account();
            async move { account.request_authorized("/v2/skills", AuthRequest::get(), None).await }
        };
        assert_eq!(read(&dependent).await, Err(ServiceError::sign_in_first()));
        services.install_parent(Arc::new(Desktop));
        assert!(dependent.parent().is_some(), "every clone sees the parent");
        // Read at each call: the child's reads now go to the desktop app.
        assert_eq!(read(&dependent).await, Ok(json!({ "from": "desktop", "path": "/v2/skills" })));
    }
}
