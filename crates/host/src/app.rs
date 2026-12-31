//! The host of the app (an app without a TypeScript main process): the one `TeamStore` of the data folder, the host
//! service with the ports the Tauri app has today, the shared service slot (`AppServices::install_host`), and the
//! account hooks of Electron main (`application-services.ts` at the start, `forwardCentralAuth` of `index.ts` on each
//! account change).
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use codebot_app_services::{AppServices, ServiceError};
use codebot_team::store::{LEGACY_TEAM_STORE_FILE, SharedTeamStore, TEAM_STORE_FILE, TeamStore};
use serde_json::Value;

use crate::error::HostError;
use crate::events::EventsApp;
use crate::guest_chats::{GuestChats, GuestChatsConfig};
use crate::api_server::LoopbackTeamApi;
use crate::ports::{AppLockedAccess, NoMemberStores, app_platform};
use crate::service::{HostConfig, HostOptions, HostPorts, HostService, StatusListener, central_user};

/// A host error as the shared services give it: the text and the reference the renderer reads.
pub fn service_error(error: HostError) -> ServiceError {
    match error.ipc_reference() {
        Some(reference) => ServiceError::with_reference(error.message, reference),
        None => ServiceError::new(error.message),
    }
}

/// What the app tells the host at the start.
#[derive(Clone, Default)]
pub struct HostAppOptions {
    /// `options.appVersion` (`app.getVersion()`): the Team API checks the protocol headers of its peers.
    pub app_version: Option<String>,
    /// The process is a local server child (`localServerChild !== null`): `passwordOwner`.
    pub local_server_child: bool,
    /// The app database: the direct messages of the team (`TeamChatStore`). Without it they are unavailable.
    pub db: Option<Arc<codebot_db::endpoints::MainDb>>,
    /// `privateNetwork`: the remote network route preference is `private` (the WebRTC gateway uses only private
    /// network routes). Without it the gateway uses every route.
    pub private_network: Option<PrivateNetwork>,
    /// The host admin's Signal home choice (`hostSignalHome`): the gateway returns to the chosen home, and every
    /// ticket request names it. Without it the account picks the home.
    pub signal_home: Option<crate::webrtc::SignalHomeChoice>,
    pub guest_gateway: Option<crate::guest_chats::GatewayFactory>,
    pub members: Option<Arc<dyn crate::ports::MemberStores>>,
}

/// `() => remoteNetworkRoute.get().route === "private"`.
pub type PrivateNetwork = Arc<dyn Fn() -> bool + Send + Sync>;

/// The host and its account hooks.
pub struct HostApp {
    pub service: Arc<HostService>,
    services: AppServices,
    /// `remoteAccountGate`: one account change at a time.
    gate: tokio::sync::Mutex<()>,
    /// `centralAuthGeneration`.
    generation: AtomicU64,
    /// `activeRemotePrincipalId`: the account that the connections to the joined servers belong to.
    remote_principal: std::sync::Mutex<Option<String>>,
    /// The host events of the app, once the `events` group made them (the local server child's hooks).
    events: Arc<OnceLock<Arc<EventsApp>>>,
    /// The Team API server of the host (the app installs the route groups' services on it).
    api: Arc<LoopbackTeamApi>,
    access_levels: Arc<OnceLock<AgentAccessLevels>>,
    guests: Arc<GuestChats>,
}

pub type AgentAccessLevels = Arc<dyn Fn(&str) -> Value + Send + Sync>;

/// `new TeamStore(join(userData, TEAM_STORE_FILE), join(userData, LEGACY_TEAM_STORE_FILE))` and `initialize()`.
/// Electron does not start when the file cannot be read; here the host stays without a team (logged).
pub fn open_team_store(user_data: &Path) -> SharedTeamStore {
    let mut store =
        TeamStore::open_app(user_data.join(TEAM_STORE_FILE), Some(user_data.join(LEGACY_TEAM_STORE_FILE)));
    if let Err(error) = store.initialize() {
        tracing::error!(error = %error, "The team file of this computer did not load");
    }
    SharedTeamStore::new(store)
}

impl HostApp {
    /// The host of the data folder with the ports of the Tauri app: no remote desktop runtime, the Team API without a
    /// socket, no WebRTC gateway, no browser control holder, no locked screen runtime, no per member stores.
    pub fn new(user_data: &Path, services: AppServices, on_status: Option<StatusListener>) -> Arc<Self> {
        Self::with_options(user_data, services, on_status, HostAppOptions::default())
    }

    /// [`HostApp::new`] with the app's version (the Team API's protocol check) and the local server child switch.
    pub fn with_options(
        user_data: &Path,
        services: AppServices,
        on_status: Option<StatusListener>,
        options: HostAppOptions,
    ) -> Arc<Self> {
        let platform = app_platform();
        let locked: Arc<dyn crate::ports::LockedScreenAccess> = Arc::new(AppLockedAccess::new(platform));
        // The remote screen serves when the app gives it the screen and the input (`install_team_screen`).
        let remote_screen = crate::remote_screen::RemoteScreenGateway::new(platform, Some(Arc::clone(&locked)));
        let screen: Arc<dyn crate::ports::RemoteScreen> = Arc::clone(&remote_screen) as Arc<dyn crate::ports::RemoteScreen>;
        let browser = Arc::new(crate::browser_view::TeamBrowserControl::default());
        let store = open_team_store(user_data);
        // `onPresence: (snapshot) => this.emit("presence", snapshot)`: the core sends it as `servers:presence` of
        // the local server.
        let events = services.clone();
        let on_presence: crate::api_server::PresenceListener =
            Arc::new(move |snapshot| events.host_events().publish("presence", &serde_json::json!([snapshot])));
        let api = Arc::new(LoopbackTeamApi::new(
            store.clone(),
            Arc::clone(&screen),
            Arc::clone(&browser) as Arc<dyn crate::ports::BrowserControl>,
            options.app_version.clone(),
            Some(on_presence),
        ));
        browser.attach(&api);
        // The WebRTC gateway of the phones and desktop clients, over the bridge of the process (none without a bridge).
        // A local server child has one too: its page comes from the app (`codebot_team_webrtc::relay`).
        let gateway = crate::webrtc::AppGateway::of_app(
            user_data,
            &services,
            &store,
            options.app_version.as_deref(),
            options.private_network.clone(),
            options.signal_home.clone(),
        );
        let guests = GuestChats::new(GuestChatsConfig {
            user_data: user_data.to_path_buf(),
            services: services.clone(),
            app_version: options.app_version.clone(),
            main_store: store.clone(),
            gateway: if options.local_server_child {
                None
            } else {
                options.guest_gateway.clone().or_else(|| gateway.as_ref().map(|_| crate::webrtc::guest_gateways(&services, &options)))
            },
            signal_home: options.signal_home.clone(),
        });
        let ports = HostPorts {
            screen,
            api: Arc::clone(&api) as Arc<dyn crate::ports::TeamApi>,
            webrtc: gateway.clone().map(|gateway| gateway as Arc<dyn crate::ports::WebRtcGateway>),
            browser,
            locked: Some(locked),
            members: options.members.clone().unwrap_or_else(|| Arc::new(NoMemberStores)),
        };
        let service = HostService::new(HostConfig {
            store,
            services: services.clone(),
            policy: Some(crate::remote_control::policy_store(user_data)),
            ports,
            options: HostOptions { password_owner: options.local_server_child, ..HostOptions::default() },
            on_status,
        });
        api.attach(&service);
        if let Some(choice) = options.signal_home.clone() {
            service.set_signal_home_choice(choice);
        }
        remote_screen.attach(&service);
        api.install_routes(|routes| routes.set_remote_screen(Arc::clone(&remote_screen)));
        if let Some(gateway) = &gateway {
            gateway.attach(&service);
        }
        // `redeemCentralTicket: (ticket, serverId) => centralAuth.redeemTeamAuthTicket(ticket, serverId)`.
        let account = services.clone();
        api.set_redeem_central_ticket(Arc::new(move |ticket, server_id| {
            let account = account.account();
            Box::pin(async move {
                let user = account
                    .redeem_team_auth_ticket(&ticket, &server_id)
                    .await
                    .map_err(|error| crate::error::HostError::plain(error.message))?;
                match user {
                    None => Ok(None),
                    Some(value) => crate::service::central_user(&value)
                        .map(Some)
                        .ok_or_else(|| crate::error::HostError::plain("Invalid account user.")),
                }
            })
        }));
        // `agents.on("event", ...)`: the events of the agent service go to the Team API's event sockets.
        let listening = Arc::downgrade(&api);
        let guest_events = Arc::downgrade(&guests);
        services
            .agent_events()
            .subscribe(move |name, args| {
                let (Some(api), Some(event)) = (listening.upgrade(), args.get(0)) else { return };
                let member_id = args.get(1).and_then(Value::as_str);
                match name {
                    "event" => {
                        if let Some(guests) = guest_events.upgrade() {
                            guests.agent_event(event);
                        }
                        api.agent_event(event, member_id);
                    }
                    "liveVoice" => api.live_voice_event(event, member_id),
                    _ => {}
                }
            })
            .keep();
        if let Some(db) = options.db {
            // `onDirectMessage` / `onDirectTyping`: the core sends them as `servers:*` of the local server.
            let events = services.clone();
            let on_direct: crate::api_server::DirectListener =
                Arc::new(move |name, event| events.host_events().publish(name, &serde_json::json!([event])));
            let chat = crate::chat::TeamChatStore::new(Arc::new(crate::chat::MainChatDb(db)));
            api.set_chat(Arc::new(chat), Some(on_direct));
        }
        Arc::new(Self {
            service,
            services,
            gate: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(0),
            remote_principal: std::sync::Mutex::new(None),
            events: Arc::new(OnceLock::new()),
            api,
            access_levels: Arc::new(OnceLock::new()),
            guests,
        })
    }

    pub fn guest_chats(&self) -> &Arc<GuestChats> {
        &self.guests
    }

    /// The Team API server of the host: the app installs the services of the route groups with
    /// [`LoopbackTeamApi::install_routes`].
    pub fn team_api(&self) -> &Arc<LoopbackTeamApi> {
        &self.api
    }

    pub fn set_agent_access_levels(&self, levels: AgentAccessLevels) {
        let _ = self.access_levels.set(levels);
    }

    /// The host events of the app, for the hooks of the shared host (`refresh_webhook_principal`, ...).
    pub fn attach_events(&self, events: Arc<EventsApp>) {
        let _ = self.events.set(events);
    }

    /// Installs the host in the shared services and hangs it on the account: the start (`applySignedInAccount` with
    /// the account state, then the automatic start of a host enabled on launch) and every account change.
    pub fn bind(self: &Arc<Self>) {
        self.services.install_host(Arc::new(SharedHost {
            service: Arc::clone(&self.service),
            events: Arc::clone(&self.events),
            api: Arc::clone(&self.api),
            access_levels: Arc::clone(&self.access_levels),
            guests: Arc::clone(&self.guests),
            api_started_for_test: std::sync::atomic::AtomicBool::new(false),
        }));
        if self.service.password_owner() {
            return;
        }
        let this = Arc::clone(self);
        self.services
            .account_events()
            .subscribe(move |name, args| {
                if name != "changed" {
                    return;
                }
                let state = args.get(0).cloned().unwrap_or(Value::Null);
                this.account_changed(state);
            })
            .keep();
        let this = Arc::clone(self);
        tokio::spawn(async move { this.startup().await });
    }

    /// `application-services.ts`: `applySignedInAccount` with the state at the start, then the automatic publish
    /// ([`HostService::publish_for_account`]: "Publish this server" is on by default for a signed-in account).
    async fn startup(self: Arc<Self>) {
        let _gate = self.gate.lock().await;
        let state = self.services.account().get_state().await.unwrap_or(Value::Null);
        self.end_connections_of_another_account(&state).await;
        let applied = match state.get("status").and_then(Value::as_str) {
            Some("signed_in") => {
                let user = state.get("user").and_then(central_user);
                let guests = Arc::clone(&self.guests);
                let guest_user = user.clone();
                tokio::spawn(async move { guests.apply_account(guest_user).await });
                self.service.apply_signed_in_account(user).await
            }
            Some("signed_out") => self.service.apply_signed_in_account(None).await,
            _ => Ok(()),
        };
        if let Err(error) = applied {
            tracing::error!(error = %error.message, "Unable to apply the account to the host");
        }
        drop(_gate);
        if let Err(error) = self.service.publish_for_account().await {
            if error.status == Some(401) || error.message == "Sign in to CodeBot first." {
                // The account state is not loaded yet. The account event publishes it after the sign-in.
                tracing::info!("Publishing this CodeBot waits for the sign-in");
            } else {
                tracing::error!(error = %error.message, "Unable to republish this CodeBot");
            }
        }
    }

    /// The host part of `forwardCentralAuth(state)`.
    fn account_changed(self: &Arc<Self>, state: Value) {
        let status = state.get("status").and_then(Value::as_str).map(str::to_string);
        let user = if status.as_deref() == Some("signed_in") { state.get("user").and_then(central_user) } else { None };
        self.service.unbind_changed_account(user.as_ref().map(|user| user.id.as_str()));
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let _gate = this.gate.lock().await;
            if generation != this.generation.load(Ordering::SeqCst) {
                return;
            }
            let service = &this.service;
            this.end_connections_of_another_account(&state).await;
            if status.as_deref() != Some("signed_in") {
                if status.as_deref() == Some("signed_out") {
                    this.guests.apply_account(None).await;
                    if let Err(error) = service.stop(false).await {
                        tracing::error!(error = %error.message, "Unable to stop the host while signing out");
                    }
                    if let Err(error) = service.apply_signed_in_account(None).await {
                        tracing::error!(error = %error.message, "Unable to synchronize the signed-in account");
                    }
                }
                return;
            }
            let guests = Arc::clone(&this.guests);
            let guest_user = user.clone();
            tokio::spawn(async move { guests.apply_account(guest_user).await });
            if let Err(error) = service.apply_signed_in_account(user).await {
                tracing::error!(error = %error.message, "Unable to synchronize the signed-in account");
                return;
            }
            if generation != this.generation.load(Ordering::SeqCst) {
                service.unbind_changed_account(None);
                return;
            }
            // `services.remoteServers.syncRemoteHosts()` after `applySignedInAccount`, before the host start.
            if let Err(error) = this.services.servers().sync_remote_hosts().await {
                tracing::error!(error = %error.message, "Unable to synchronize the joined servers");
            }
            drop(_gate);
            if let Err(error) = service.publish_for_account().await {
                tracing::error!(error = %error.message, "Unable to publish this computer for the signed-in account");
            }
        });
    }

    /// `disconnectRemoteSessionsOnAccountChange` and `forgetSavedPictures`. While the account state is loaded again, or
    /// the account service does not answer, the account of the connections stays.
    async fn end_connections_of_another_account(&self, state: &Value) {
        let status = state.get("status").and_then(Value::as_str);
        let next = match status {
            Some("signed_in") => state.pointer("/user/id").and_then(Value::as_str).map(str::to_string),
            Some("signed_out") => None,
            _ => return,
        };
        let previous = {
            let mut principal = self.remote_principal.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut *principal, next.clone())
        };
        let servers = self.services.servers();
        if previous.is_some() && previous != next {
            servers.disconnect_remote_sessions().await;
        }
        if status == Some("signed_out") {
            servers.forget_saved_pictures().await;
        }
    }

    /// `host.shutdown()` (`TEARDOWN_ORDER.host`).
    pub async fn shutdown(&self) {
        self.guests.shutdown().await;
        if let Err(error) = self.service.shutdown().await {
            tracing::warn!(error = %error.message, "The host did not stop cleanly");
        }
    }
}

/// The host as the other groups use it (`codebot_app_services::HostService`).
pub struct SharedHost {
    pub service: Arc<HostService>,
    events: Arc<OnceLock<Arc<EventsApp>>>,
    api: Arc<LoopbackTeamApi>,
    access_levels: Arc<OnceLock<AgentAccessLevels>>,
    guests: Arc<GuestChats>,
    /// The Team API was started for a live test of this computer (the host was not running).
    api_started_for_test: std::sync::atomic::AtomicBool,
}

impl SharedHost {
    /// Stops the Team API that a live test started, unless the host runs now.
    async fn stop_test_api(&self) {
        if self.api_started_for_test.swap(false, Ordering::SeqCst) && !self.service.api_online() {
            let _ = crate::ports::TeamApi::stop(&*self.api).await;
        }
    }

    fn events(&self) -> Option<&Arc<EventsApp>> {
        self.events.get()
    }
}

#[async_trait]
impl codebot_app_services::HostService for SharedHost {
    async fn get_status(&self) -> Result<Value, ServiceError> {
        Ok(self.service.get_status().to_value())
    }

    async fn configure(&self, input: Value, background: bool) -> Result<Value, ServiceError> {
        let input = crate::rpc::parse_host_config(&input).map_err(service_error)?;
        self.service.configure(&input.server_name, input.logo, background).await.map_err(service_error)
    }

    async fn start(&self, automatic: bool) -> Result<Value, ServiceError> {
        self.service.start(automatic).await.map_err(service_error)
    }

    async fn get_mobile_connect_host(&self) -> Option<Value> {
        self.service.get_mobile_connect_host()
    }

    async fn peer_account_host_id(&self) -> Option<String> {
        self.service.peer_account_host_id().await
    }

    /// `checkRemoteDesktopSetup()`: the setup state of this computer, from the remote screen of its host.
    async fn check_remote_desktop_setup(&self) -> Result<Value, ServiceError> {
        let Some(screen) = self.api.routes().remote_screen() else {
            return Err(ServiceError::new(crate::texts::text("error.remote.desktopSetupUnavailable")));
        };
        screen.check_setup().await.map_err(|error| ServiceError::new(error.message))
    }

    /// `openRemoteDesktopSetup(action)`: System Settings at the screen recording or accessibility list, or this app
    /// in the Finder (`reveal`). The remote screen of this app runs in the app itself, so the app gets the access.
    async fn open_remote_desktop_setup(&self, action: &str) -> Result<(), ServiceError> {
        open_remote_desktop_setup(action).map_err(ServiceError::new)
    }

    /// `testLocalRemoteDesktop(sessionId, action)`: the live test of this computer's own session.
    async fn test_local_remote_desktop(&self, session_id: &str, action: &str) -> Result<Value, ServiceError> {
        let Some(screen) = self.api.routes().remote_screen() else {
            return Err(ServiceError::new(crate::texts::text("error.remote.desktopTestUnavailable")));
        };
        screen.test_local_session(session_id, action).await.map_err(|error| ServiceError::new(error.message))
    }

    /// `createLocalRemoteDesktopTestSession()`: a session of this computer's screen, shown by the Team API's loopback
    /// address. The Team API starts for the test when the host is not running, and stops after it.
    async fn create_local_remote_desktop_test_session(&self) -> Result<Value, ServiceError> {
        let unavailable = || ServiceError::new(crate::texts::text("error.remote.localTestListenerUnavailable"));
        let Some(screen) = self.api.routes().remote_screen().filter(|screen| screen.served()) else {
            return Err(ServiceError::new(crate::texts::text("error.remote.desktopTestUnavailable")));
        };
        let was_running = crate::ports::TeamApi::port(&*self.api).is_some();
        let port = crate::ports::TeamApi::start(&*self.api)
            .await
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        let session = screen
            .create_local_test_session(&uuid::Uuid::new_v4().to_string(), &format!("http://127.0.0.1:{port}"))
            .await
            .map_err(|error| ServiceError::new(error.message));
        if !was_running {
            if session.is_ok() {
                self.api_started_for_test.store(true, Ordering::SeqCst);
            } else {
                self.stop_test_api().await;
            }
        }
        session
    }

    /// `closeLocalRemoteDesktopTestSession(sessionId)`.
    async fn close_local_remote_desktop_test_session(&self, session_id: &str) -> Result<(), ServiceError> {
        let Some(screen) = self.api.routes().remote_screen() else { return Ok(()) };
        screen.close_local_test_session(session_id);
        if !screen.has_local_tests() {
            self.stop_test_api().await;
        }
        Ok(())
    }

    fn agent_visible_to_members(&self, agent_id: &str) -> bool {
        self.service.agent_visible_to_members(agent_id)
    }

    /// `describeRestartBlockers()`: a connected remote desktop, an open browser view, a member's file transfer, a
    /// command in a terminal of another device.
    async fn describe_restart_blockers(&self) -> Vec<String> {
        let routes = self.api.routes();
        let mut reasons = Vec::new();
        if routes.remote_screen().is_some_and(|screen| {
            crate::ports::RemoteScreen::capabilities(screen.as_ref()).active_sessions > 0
        }) {
            reasons.push("remote-desktop".to_owned());
        }
        if routes.browser_view().is_some_and(|views| views.active_view_count() > 0) {
            reasons.push("browser-view".to_owned());
        }
        if self.service.has_active_transfers() {
            reasons.push("file-transfer".to_owned());
        }
        if routes.remote_tools().is_some_and(|tools| tools.command_running()) {
            reasons.push("terminal".to_owned());
        }
        reasons
    }

    /// `resolveLogo()`: `{ path, mimeType, version }` of the logo file of this server.
    async fn resolve_logo(&self) -> Option<Value> {
        let logo = self.service.store().lock().resolve_logo()?;
        Some(serde_json::json!({
            "path": logo.path.to_string_lossy(),
            "mimeType": logo.mime_type,
            "version": logo.version,
        }))
    }

    async fn member_agent_level(&self, member_id: &str, agent_id: &str) -> String {
        self.service.member_agent_level(member_id, agent_id)
    }

    /// `pushLeftover(memberId, event)`: the member's phones get the leftover reminder.
    async fn push_leftover(&self, member_id: &str, event: Value) {
        if let Some(push) = self.api.routes().push() {
            push.leftover(member_id, &event);
        }
    }

    fn channel_person_is_remote(&self, person_id: &str) -> bool {
        self.service.channel_person_is_remote(person_id)
    }

    fn channel_person_agent_level(&self, person_id: &str, agent_id: &str) -> String {
        self.service.channel_person_agent_level(person_id, agent_id)
    }

    fn sharing_readers_of(&self, agent_id: &str, chat: codebot_app_services::host::SharedChat<'_>) -> Vec<String> {
        self.service.sharing_readers_of(agent_id, chat)
    }

    fn sharing_can_read(&self, member_id: &str, agent_id: &str, chat: codebot_app_services::host::SharedChat<'_>) -> bool {
        self.service.sharing_can_read(member_id, agent_id, chat)
    }

    fn sharing_can_write(&self, member_id: &str, agent_id: &str, chat: codebot_app_services::host::SharedChat<'_>) -> bool {
        self.service.sharing_can_write(member_id, agent_id, chat)
    }

    fn sharing_ready(&self) -> bool {
        self.service.sharing_ready()
    }

    fn sharing_limited_members(&self, agent_id: &str) -> Vec<String> {
        self.service.sharing_limited_members(agent_id)
    }

    fn sharing_limited_person(&self, person_id: &str, agent_id: &str) -> bool {
        !self.guests.has_guest(person_id) && self.service.sharing_limited_person(person_id, agent_id)
    }

    fn sharing_add_started(&self, agent_id: &str, member_ids: &[String], task_id: &str) {
        self.service.sharing_add_started(agent_id, member_ids, task_id);
    }

    fn person_can_administer(&self, person_id: &str) -> bool {
        self.service.person_can_administer(person_id)
    }

    async fn conversation_sender(&self) -> Option<Value> {
        self.service.conversation_sender().await
    }

    async fn refresh_registration(&self) -> Result<(), ServiceError> {
        self.service.refresh_registration().await.map_err(service_error)
    }

    async fn update_identity(&self, input: Value) -> Result<Value, ServiceError> {
        let input = crate::rpc::parse_host_identity(&input).map_err(service_error)?;
        self.service.update_identity(input.server_name, input.logo, input.appearance).await.map_err(service_error)
    }

    async fn rotate_identity_key(&self) -> Result<Value, ServiceError> {
        self.service.rotate_identity_key().await.map_err(service_error)
    }

    async fn apply_account_directory(&self, members: Vec<Value>) -> Result<(), ServiceError> {
        self.service.apply_account_directory(&members).await.map_err(service_error)
    }

    async fn team_server_id(&self) -> Option<String> {
        self.service.store().lock().identity().map(|identity| identity.server_id)
    }

    async fn team_members(&self) -> Vec<Value> {
        self.service.team_members()
    }

    async fn refresh_members(&self) {
        self.service.refresh_members().await;
    }

    async fn list_invites(&self) -> Result<Value, ServiceError> {
        self.service.list_invites().await.map_err(service_error)
    }

    async fn create_invite(&self, role: &str, email: Option<&str>) -> Result<Value, ServiceError> {
        let input = crate::rpc::parse_create_team_invite(&serde_json::json!({ "role": role, "email": email.unwrap_or_default() }))
            .map_err(service_error)?;
        self.service.create_invite(input.role, input.email, input.permanent).await.map_err(service_error)
    }

    async fn revoke_invite(&self, invite_id: &str) -> Result<(), ServiceError> {
        self.service.revoke_invite(invite_id).await.map_err(service_error)
    }

    fn chat_guests_available(&self) -> bool {
        self.guests.available()
    }

    async fn chat_guest_invite(&self, channel_id: &str, chat_name: &str, email: &str) -> Result<Value, ServiceError> {
        self.guests.invite(channel_id, chat_name, email).await.map_err(service_error)
    }

    async fn chat_guest_invitation(&self, channel_id: &str, chat_name: &str, person: Value) -> Result<Value, ServiceError> {
        self.guests.invitation(channel_id, chat_name, &person).await.map_err(service_error)
    }

    async fn chat_guest_invites(&self, channel_id: &str) -> Result<Value, ServiceError> {
        self.guests.invites(channel_id).await.map_err(service_error)
    }

    async fn chat_guest_revoke_invite(&self, channel_id: &str, invite_id: &str) -> Result<(), ServiceError> {
        self.guests.revoke_invite(channel_id, invite_id).await.map_err(service_error)
    }

    async fn chat_guests(&self, channel_id: Option<&str>, refresh: bool) -> Vec<Value> {
        self.guests.guests(channel_id, refresh).await
    }

    async fn chat_guests_end(&self, channel_id: &str, member_ids: Vec<String>) -> Result<(), ServiceError> {
        self.guests.end(channel_id, &member_ids).await.map_err(service_error)
    }

    async fn chat_guests_close(&self, channel_id: &str, only_empty: bool) -> Result<(), ServiceError> {
        let closed = if only_empty { self.guests.close_empty(channel_id).await } else { self.guests.close(channel_id).await };
        closed.map_err(service_error)
    }

    fn chat_guests_may_ask_agents(&self, channel_id: &str) -> bool {
        self.guests.may_ask_agents(channel_id)
    }

    fn set_chat_guests_may_ask_agents(&self, channel_id: &str, may_ask: bool) -> Result<(), ServiceError> {
        self.guests.set_may_ask_agents(channel_id, may_ask).map_err(service_error)
    }

    async fn signal_home(&self) -> Option<String> {
        self.service.signal_home()
    }

    async fn follow_signal_home(&self) {
        self.service.follow_signal_home();
    }

    async fn agent_access_levels(&self, server_id: &str) -> Value {
        match self.access_levels.get() {
            Some(levels) => levels(server_id),
            None => serde_json::json!({ "revision": 0, "everyone": {}, "roles": [] }),
        }
    }

    async fn api_online(&self) -> bool {
        self.service.api_online()
    }

    async fn get_presence(&self) -> Result<Value, ServiceError> {
        Ok(self.service.get_presence())
    }

    async fn set_typing(&self, input: Value) -> Result<(), ServiceError> {
        let agent_id = input.get("agentId").and_then(Value::as_str).map(str::to_string);
        let typing = input.get("typing").and_then(Value::as_bool).unwrap_or(false);
        self.service.set_typing(agent_id, typing);
        Ok(())
    }

    async fn list_direct_threads(&self) -> Result<Value, ServiceError> {
        self.service.list_direct_threads().await.map_err(service_error)
    }

    async fn read_direct_conversation(&self, member_id: &str) -> Result<Value, ServiceError> {
        self.service.read_direct_conversation(member_id).await.map_err(service_error)
    }

    async fn read_direct_conversation_page(
        &self,
        member_id: &str,
        anchor: Value,
        limit: u32,
    ) -> Result<Value, ServiceError> {
        self.service.read_direct_conversation_page(member_id, &anchor, f64::from(limit)).await.map_err(service_error)
    }

    async fn send_direct_message(&self, input: Value) -> Result<Value, ServiceError> {
        self.service.send_direct_message(&input).await.map_err(service_error)
    }

    async fn mark_direct_read(&self, input: Value) -> Result<Value, ServiceError> {
        let member_id = input.get("memberId").and_then(Value::as_str).unwrap_or_default();
        let through = input.get("throughSequence").and_then(Value::as_f64).unwrap_or(0.0);
        self.service.mark_direct_read(member_id, through).await.map_err(service_error)
    }

    async fn set_direct_typing(&self, input: Value) -> Result<(), ServiceError> {
        let member_id = input.get("memberId").and_then(Value::as_str).unwrap_or_default();
        let typing = input.get("typing").and_then(Value::as_bool).unwrap_or(false);
        self.service.set_direct_typing(member_id, typing).await.map_err(service_error)
    }

    async fn start_loopback_only(&self) -> Result<Value, ServiceError> {
        self.service.start_loopback_only().await.map_err(service_error)
    }

    async fn team_configured(&self) -> bool {
        self.service.store().lock().configured()
    }

    async fn team_owner_member_id(&self) -> Option<String> {
        self.service.store().lock().owner_member_id()
    }

    async fn team_identity(&self) -> Option<Value> {
        let identity = self.service.store().lock().identity()?;
        serde_json::to_value(identity).ok()
    }

    async fn configure_team(&self, server_name: &str, username: &str, password: &str) -> Result<Value, ServiceError> {
        let identity = self
            .service
            .store()
            .lock()
            .configure(server_name, username, password)
            .map_err(|error| service_error(HostError::from(error)))?;
        serde_json::to_value(identity).map_err(|error| ServiceError::new(error.to_string()))
    }

    async fn publish_local_server(&self) -> Result<(), ServiceError> {
        self.service.publish_local_server().await.map_err(service_error)
    }

    async fn unpublish_local_server(&self) -> Result<(), ServiceError> {
        self.service.unpublish_local_server().await.map_err(service_error)
    }

    async fn refresh_webhook_principal(&self, sync_all: bool) {
        if let Some(events) = self.events() {
            events.refresh_webhook_principal(sync_all).await;
        }
    }

    async fn reconnect_signal_ingress(&self) {
        if let Some(events) = self.events() {
            events.reconnect_signal_ingress();
        }
    }

    async fn channel_actor(&self) -> Result<Value, ServiceError> {
        Ok(self.service.channel_actor().await)
    }

    async fn apply_network_route(&self) -> Result<(), ServiceError> {
        self.guests.apply_network_route().await;
        self.service.apply_network_route().await.map_err(service_error)
    }

    async fn rotate_workflow_secret(&self, workflow_id: &str, node_id: &str) -> Result<Value, ServiceError> {
        let Some(events) = self.events() else { return Err(ServiceError::not_ready()) };
        let input = serde_json::json!({ "workflowId": workflow_id, "nodeId": node_id });
        events.service.rotate_workflow_secret(&input).await.map_err(service_error)
    }
}

/// The macOS `open` of `openRemoteDesktopSetup`.
fn open_remote_desktop_setup(action: &str) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err(crate::texts::text("status.remote.setupMacOnly"));
    }
    let mut command = std::process::Command::new("/usr/bin/open");
    match action {
        "screen-recording" => {
            command.arg("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_ScreenCapture")
        }
        "accessibility" => {
            command.arg("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Accessibility")
        }
        "reveal" => {
            let executable = std::env::current_exe().map_err(|_| crate::texts::text("error.host.setupUnavailable"))?;
            let bundle = executable.ancestors().find(|path| path.extension().is_some_and(|ext| ext == "app"));
            command.arg("-R").arg(bundle.unwrap_or(&executable))
        }
        _ => return Err(crate::texts::text("error.host.setupUnavailable")),
    };
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        _ => Err(crate::texts::text("error.host.setupUnavailable")),
    }
}
