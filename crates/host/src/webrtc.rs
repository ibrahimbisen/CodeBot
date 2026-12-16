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

/// The callbacks of the gateway.
pub struct AppHooks {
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

    fn has_verify_client_ticket(&self) -> bool {
        true
    }

    fn verify_client_ticket(&self, ticket: String) -> RtcFuture<'static, RtcResult<VerifiedTicket>> {
        let account = self.services.account();
        Box::pin(async move {
            let claims = account.verify_remote_session_ticket(&ticket).await.map_err(account_error)?;
            VerifiedTicket::from_value(&claims).ok_or_else(|| RtcError::plain("Invalid remote session ticket."))
        })
    }

    fn has_renew_signal(&self) -> bool {
        true
    }

    fn renew_signal(
        &self,
        host_id: String,
        failed_signal_url: Option<String>,
    ) -> RtcFuture<'static, RtcResult<SignalBootstrap>> {
        let account = self.services.account();
        Box::pin(async move {
            let home = match failed_signal_url {
                Some(url) => json!({ "failedSignalUrl": url }),
                None => json!({}),
            };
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
    ) -> Option<Arc<Self>> {
        let bridge = codebot_team_webrtc::app_bridge()?;
        let hooks = Arc::new(AppHooks { services: services.clone(), host: OnceLock::new(), private_network });
        let gateway = HostGateway::new(HostPeerConfig {
            bridge,
            store: store.clone(),
            app_version: app_version.unwrap_or_default().to_string(),
            transfer_directory: user_data.join("logs").join("transfers"),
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
}
