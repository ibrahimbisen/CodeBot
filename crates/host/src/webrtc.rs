//! The WebRTC host gateway of the Tauri app (`new TeamWebRtcHostGateway({...})` of `host-service.ts`): phones and
//! desktop clients reach this host through the account's Signal service, and their requests go to the loopback Team
//! API. [`AppGateway`] is the host's [`WebRtcGateway`] port over `codebot_team_webrtc::host_gateway::HostGateway`;
//! [`AppHooks`] are the gateway's callbacks: the account checks each client ticket and renews the Signal ticket, and
//! the host service shows a lost or failed Signal connection.
//!
//! The bridge (the hidden page that owns the peer connections) is the one the shell made
//! (`codebot_team_webrtc::app_bridge`); a process without it has no gateway (`error.host.webRtcNotConfigured`).
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};

use codebot_app_services::{AppServices, ServiceError};
use codebot_team::store::SharedTeamStore;
use codebot_team_webrtc::error::{ErrorKind, RtcError, RtcResult};
use codebot_team_webrtc::hooks::{HostHooks, SignalBootstrap, VerifiedTicket};
use codebot_team_webrtc::host_gateway::{HostGateway, StartInput};
use codebot_team_webrtc::host_peer::HostPeerConfig;
use codebot_team_webrtc::messages::Role;
use futures_util::future::BoxFuture as RtcFuture;
use serde_json::{Value, json};

use crate::error::HostError;
use crate::ports::{BoxFuture, HostResult, WebRtcGateway};
use crate::service::HostService;

fn host_error(error: RtcError) -> HostError {
    HostError::plain(error.message)
}

/// An account error as the gateway reads it: an HTTP refusal keeps its status (`isFinalClientError`).
fn account_error(error: ServiceError) -> RtcError {
    let status = error
        .reference
        .as_deref()
        .and_then(|reference| reference.strip_prefix("http/"))
        .and_then(|rest| rest.split('/').next())
        .and_then(|status| status.parse::<u16>().ok());
    match status {
        Some(status) => {
            let code = error.reference.as_deref().and_then(|r| r.splitn(3, '/').nth(2)).unwrap_or_default().to_string();
            RtcError::request(status, code, error.message)
        }
        None => RtcError::plain(error.message),
    }
}

/// The host admin's Signal home choice, as the host reads it (`hostSignalHome.preferred()` and `.answers(home)` of
/// `application-services.ts`).
#[derive(Clone)]
pub struct SignalHomeChoice {
    /// `preferred()`: the id of the chosen Signal home, none for "automatic".
    pub preferred: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// `answers(home)`: the home is listed and its health check answers.
    pub answers: Arc<dyn Fn(String) -> RtcFuture<'static, bool> + Send + Sync>,
}

/// `{ ...home, preferredSignalHome: hostSignalHome.preferred() }`: the home of a ticket request with the choice.
pub fn with_preferred_home(choice: Option<&SignalHomeChoice>, mut home: Value) -> Value {
    if let (Some(choice), Some(fields)) = (choice, home.as_object_mut()) {
        fields.insert("preferredSignalHome".into(), (choice.preferred)().map_or(Value::Null, Value::String));
    }
    home
}

/// The callbacks of the gateway.
pub struct AppHooks {
    signal_home: Option<SignalHomeChoice>,
    services: AppServices,
    host: OnceLock<Weak<HostService>>,
    /// `privateNetwork: () => remoteNetworkRoute.get().route === "private"`.
    private_network: Option<crate::app::PrivateNetwork>,
}

impl AppHooks {
    fn host(&self) -> Option<Arc<HostService>> {
        self.host.get().and_then(Weak::upgrade)
    }
}

impl HostHooks for AppHooks {
    fn private_network(&self) -> bool {
        self.private_network.as_ref().is_some_and(|private_network| private_network())
    }

    fn member_connected(&self, membership_id: &str, _role: Role) {
        let Some(host) = self.host() else { return };
        let membership_id = membership_id.to_string();
        tokio::spawn(async move { host.learn_connected_member(&membership_id).await });
    }

    fn path_changed(&self, session_id: &str, lost: bool) {
        if let Some(host) = self.host() {
            host.session_path_changed(session_id, lost);
        }
    }

    fn close_session(&self, session_id: String) -> RtcFuture<'static, RtcResult<()>> {
        let host = self.host();
        Box::pin(async move {
            match host {
                Some(host) => host.session_closed(&session_id).await.map_err(|error| RtcError::plain(error.message)),
                None => Ok(()),
            }
        })
    }

    fn has_verify_client_ticket(&self) -> bool {
        true
    }

    fn verify_client_ticket(&self, ticket: String) -> RtcFuture<'static, RtcResult<VerifiedTicket>> {
        let account = self.services.account();
        let host = self.host();
        Box::pin(async move {
            let claims = account.verify_remote_session_ticket(&ticket).await.map_err(account_error)?;
            if let (Some(host), Some(auth_epoch)) = (host, claims.get("authEpoch").and_then(serde_json::Value::as_f64)) {
                host.sync_members_after_access_change(auth_epoch).await;
            }
            VerifiedTicket::from_value(&claims).ok_or_else(|| RtcError::plain("Invalid remote session ticket."))
        })
    }

    fn has_renew_signal(&self) -> bool {
        true
    }

    fn has_preferred_signal_home(&self) -> bool {
        self.signal_home.is_some()
    }

    fn preferred_signal_home(&self) -> Option<String> {
        self.signal_home.as_ref().and_then(|choice| (choice.preferred)())
    }

    fn signal_home_answers(&self, home: String) -> RtcFuture<'static, bool> {
        match &self.signal_home {
            Some(choice) => (choice.answers)(home),
            None => Box::pin(async { true }),
        }
    }

    fn renew_signal(
        &self,
        host_id: String,
        failed_signal_url: Option<String>,
    ) -> RtcFuture<'static, RtcResult<SignalBootstrap>> {
        let account = self.services.account();
        let choice = self.signal_home.clone();
        Box::pin(async move {
            let home = match failed_signal_url {
                Some(url) => json!({ "failedSignalUrl": url }),
                None => json!({}),
            };
            let home = with_preferred_home(choice.as_ref(), home);
            let bootstrap = account.issue_remote_host_ticket(&host_id, Some(home)).await.map_err(account_error)?;
            let text = |key: &str| bootstrap.get(key).and_then(Value::as_str).map(str::to_string);
            match (text("signalUrl"), text("ticket")) {
                (Some(signal_url), Some(ticket)) => Ok(SignalBootstrap { signal_url, ticket }),
                _ => Err(RtcError::text("error.host.webRtcNotConfigured")),
            }
        })
    }

    /// `isFinalClientError`: a 4xx answer other than 408 and 429.
    fn renewal_refused(&self, error: &RtcError) -> bool {
        match &error.kind {
            ErrorKind::Request { status, .. } => (400..500).contains(status) && *status != 408 && *status != 429,
            _ => false,
        }
    }

    fn on_signal_recovery_failure(&self, message: &str, reason: &str) {
        if let Some(host) = self.host() {
            host.signal_recovery_failed(message, reason);
        }
    }

    fn on_link_lost(&self) {
        if let Some(host) = self.host() {
            host.publish_until_the_link_works();
        }
    }

    fn link_failed(&self, failed: bool) {
        if let Some(host) = self.host() {
            host.link_failed(failed);
        }
    }

    fn on_signal_lost(&self, lost: bool) {
        if let Some(host) = self.host() {
            host.signal_lost(lost);
        }
    }
}

/// The host's [`WebRtcGateway`].
pub struct AppGateway {
    gateway: HostGateway,
    hooks: Arc<AppHooks>,
}

impl AppGateway {
    /// The gateway of the app process, when the shell made the bridge.
    pub fn of_app(
        user_data: &Path,
        services: &AppServices,
        store: &SharedTeamStore,
        app_version: Option<&str>,
        private_network: Option<crate::app::PrivateNetwork>,
        signal_home: Option<SignalHomeChoice>,
    ) -> Option<Arc<Self>> {
        let bridge = codebot_team_webrtc::app_bridge()?;
        let transfer_directory = user_data.join("logs").join("transfers");
        codebot_team_webrtc::files::remove_left_files(&transfer_directory);
        let hooks = Arc::new(AppHooks { services: services.clone(), host: OnceLock::new(), private_network, signal_home });
        let gateway = HostGateway::new(HostPeerConfig {
            bridge,
            store: store.clone(),
            app_version: app_version.unwrap_or_default().to_string(),
            transfer_directory,
            hooks: Arc::clone(&hooks) as Arc<dyn HostHooks>,
        });
        Some(Arc::new(Self { gateway, hooks }))
    }

    /// Hangs the host service on the callbacks (status of the Signal connection, connected members).
    pub fn attach(&self, host: &Arc<HostService>) {
        let _ = self.hooks.host.set(Arc::downgrade(host));
    }
}

impl WebRtcGateway for AppGateway {
    fn prepare(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async move { self.gateway.prepare().await.map_err(host_error) })
    }

    fn start(
        &self,
        host_id: String,
        signal_url: String,
        ticket: String,
        local_api_port: Option<u16>,
    ) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async move {
            let Some(local_api_port) = local_api_port else {
                return Err(HostError::text("error.host.webRtcNotConfigured"));
            };
            self.gateway
                .start(StartInput { host_id, signal_url, ticket, local_api_port })
                .await
                .map_err(host_error)
        })
    }

    fn stop(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async move { self.gateway.stop().await.map_err(host_error) })
    }

    fn revoke_session(&self, session_id: String) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async move {
            self.gateway.revoke_session(&session_id).await;
            Ok(())
        })
    }

    fn apply_network_route(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async move { self.gateway.apply_network_route().await.map_err(host_error) })
    }

    fn has_active_transfers(&self) -> bool {
        self.gateway.has_active_transfers()
    }

    fn signal_home(&self) -> Option<String> {
        self.gateway.signal_home()
    }

    fn schedule_signal_home_follow(&self) {
        self.gateway.schedule_signal_home_follow();
    }
}

pub(crate) fn guest_gateways(services: &AppServices, options: &crate::app::HostAppOptions) -> crate::guest_chats::GatewayFactory {
    let services = services.clone();
    let version = options.app_version.clone();
    let private_network = options.private_network.clone();
    let signal_home = options.signal_home.clone();
    Arc::new(move |folder, store| {
        let gateway = AppGateway::of_app(folder, &services, store, version.as_deref(), private_network.clone(), signal_home.clone())?;
        let port = Arc::clone(&gateway) as Arc<dyn WebRtcGateway>;
        Some((port, Box::new(move |host: &Arc<HostService>| gateway.attach(host)) as crate::guest_chats::GatewayAttach))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::api_routes::push::{PushViewer, TeamPush};
    use crate::app::HostApp;

    #[derive(Default)]
    struct Phones(Mutex<Vec<String>>);

    impl Phones {
        fn note(&self, what: &str, session_id: &str) {
            self.0.lock().unwrap().push(format!("{what} {session_id}"));
        }
    }

    impl TeamPush for Phones {
        fn register(&self, _: &str, _: PushViewer, _: bool, _: &Value) -> bool {
            true
        }
        fn remove(&self, session_id: &str) {
            self.note("removed", session_id);
        }
        fn set_thread_replies(&self, _: &str, _: bool) {}
        fn disconnected(&self, session_id: &str) {
            self.note("pushes for", session_id);
        }
        fn reconnected(&self, session_id: &str) {
            self.note("no pushes for", session_id);
        }
        fn computer_input(&self, _: &str, _: &str, _: f64) -> bool {
            false
        }
        fn leftover(&self, _: &str, _: &Value) {}
    }

    #[tokio::test]
    async fn a_phone_gets_pushes_while_its_link_is_broken() {
        let folder = tempfile::tempdir().unwrap();
        let services = AppServices::not_ready();
        let app = HostApp::new(folder.path(), services.clone(), None);
        let phones = Arc::new(Phones::default());
        app.team_api().install_routes(|routes| routes.set_push(phones.clone()));
        let hooks = AppHooks { signal_home: None, services, host: OnceLock::new(), private_network: None };
        let _ = hooks.host.set(Arc::downgrade(&app.service));

        hooks.path_changed("phone", true);
        hooks.path_changed("phone", false);
        hooks.close_session("phone".into()).await.unwrap();
        assert_eq!(*phones.0.lock().unwrap(), ["pushes for phone", "no pushes for phone", "removed phone"]);
    }
}
