//! The host that serves the screen of a computer before anybody signs in. It is the app's own host reduced to what that
//! needs: the Signal connection and the peer connections (`codebot_team_webrtc::host_gateway`), the sign-in of a client,
//! the remote screen (`codebot_host::remote_screen`) and a Team API that answers nothing else.
//!
//! The caller gives it the screen and the input of the computer ([`ScreenPort`]) and the peer connections
//! ([`PageHost`]; `codebot-team-webrtc-native` in a process without a web view). Nothing here depends on a platform.
//!
//! Only the owner gets in: the account service signs a ticket for each client, [`Owner::check`] takes only the owner's,
//! and the team file that the sessions open in holds no other member.

mod provision;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use codebot_account::cipher::SessionCipher;
use codebot_account::http::{HttpTransport, Transport};
use codebot_account::{AuthError, CentralAuth, Options as AccountOptions};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{NoBrowser, RemoteScreen, TeamApi, app_platform};
use codebot_host::remote_screen::{RemoteScreenGateway, ScreenPort};
use codebot_team::store::{SharedTeamStore, TeamStore, write_file_atomically};
use codebot_team_webrtc::bridge::Bridge;
use codebot_team_webrtc::error::{ErrorKind, RtcError, RtcResult};
use codebot_team_webrtc::hooks::{HostHooks, SignalBootstrap, VerifiedTicket};
use codebot_team_webrtc::host_gateway::{HostGateway, StartInput};
use codebot_team_webrtc::host_peer::HostPeerConfig;
use codebot_team_webrtc::messages::{IcePolicy, Role};
use codebot_team_webrtc::page::PageHost;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

pub use provision::{Provision, VERSION as PROVISION_VERSION};

/// The only requests of the Team API that the host answers before sign-in.
pub fn allowed_route(method: &str, path: &str) -> bool {
    const SESSIONS: &str = "/v1/remote-screen/sessions";
    match (method, path) {
        ("GET", "/v1/compatibility" | "/v1/me" | "/v1/events" | "/v1/remote-screen/capabilities") => true,
        ("PUT", "/v1/remote-screen/display") => true,
        _ => path == SESSIONS || path.strip_prefix(SESSIONS).is_some_and(|rest| rest.starts_with('/')),
    }
}

/// The one person who may connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub host_id: String,
    pub membership_id: String,
    pub user_id: String,
}

impl Owner {
    pub fn check(&self, ticket: &VerifiedTicket) -> Result<(), &'static str> {
        if ticket.role != Role::Owner {
            return Err("Only the owner can use this computer before sign-in.");
        }
        if ticket.host_id != self.host_id || ticket.membership_id != self.membership_id || ticket.user_id != self.user_id {
            return Err("The client ticket is not of the owner of this computer.");
        }
        Ok(())
    }
}

/// The account service stores nothing for this host: it has no session.
struct NoCipher;

impl SessionCipher for NoCipher {
    fn can_persist(&self) -> bool {
        false
    }

    fn encrypt(&self, _plain: &str) -> Result<Vec<u8>, AuthError> {
        Err(AuthError::message("This host stores no sign-in."))
    }

    fn decrypt(&self, _sealed: &[u8]) -> Result<String, AuthError> {
        Err(AuthError::message("This host stores no sign-in."))
    }

    fn keyring_changed(&self) -> bool {
        false
    }
}

fn account_error(error: AuthError) -> RtcError {
    match &error {
        AuthError::Api(api) => RtcError::request(api.status, String::new(), error.text()),
        AuthError::Fetch(Some(cause)) => RtcError::plain(format!("The account service was not reached ({cause}).")),
        _ => RtcError::plain(error.text()),
    }
}

/// A 4xx answer other than 408 and 429: the account service does not know the computer (any more).
fn refused(error: &RtcError) -> bool {
    matches!(&error.kind, ErrorKind::Request { status, .. } if (400..500).contains(status) && *status != 408 && *status != 429)
}

async fn signal_ticket(account: &CentralAuth, host_id: &str, failed: Option<String>) -> RtcResult<SignalBootstrap> {
    let home = match failed {
        Some(url) => json!({ "failedSignalUrl": url }),
        None => json!({}),
    };
    let ticket = account.issue_remote_host_ticket(host_id, Some(&home)).await.map_err(account_error)?;
    let text = |key: &str| ticket.get(key).and_then(Value::as_str).map(str::to_string);
    match (text("signalUrl"), text("ticket")) {
        (Some(signal_url), Some(ticket)) => Ok(SignalBootstrap { signal_url, ticket }),
        _ => Err(RtcError::plain("The account service gave no ticket.")),
    }
}

/// What the screen of the helper reports about its connection.
pub type Report = Arc<dyn Fn(Link) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Connected,
    Lost,
    /// The account service does not accept the computer's credential. The host must be set up again.
    Refused,
}

struct Hooks {
    account: CentralAuth,
    owner: Owner,
    private_network: bool,
    report: Report,
}

impl HostHooks for Hooks {
    fn private_network(&self) -> bool {
        self.private_network
    }

    fn accepts_files(&self) -> bool {
        false
    }

    fn has_verify_client_ticket(&self) -> bool {
        true
    }

    fn verify_client_ticket(&self, ticket: String) -> BoxFuture<'static, RtcResult<VerifiedTicket>> {
        let account = self.account.clone();
        let owner = self.owner.clone();
        Box::pin(async move {
            let claims = account.verify_remote_session_ticket(&ticket).await.map_err(account_error)?;
            let claims = VerifiedTicket::from_value(&claims).ok_or_else(|| RtcError::plain("Invalid remote session ticket."))?;
            owner.check(&claims).map_err(|reason| {
                tracing::warn!("preboot: a client was refused: {reason}");
                RtcError::plain(reason)
            })?;
            tracing::info!("preboot: the owner signs in, session {}", claims.session_id);
            Ok(claims)
        })
    }

    fn has_renew_signal(&self) -> bool {
        true
    }

    fn renew_signal(&self, host_id: String, failed_signal_url: Option<String>) -> BoxFuture<'static, RtcResult<SignalBootstrap>> {
        let account = self.account.clone();
        Box::pin(async move { signal_ticket(&account, &host_id, failed_signal_url).await })
    }

    fn renewal_refused(&self, error: &RtcError) -> bool {
        let is = refused(error);
        if is {
            (self.report)(Link::Refused);
        }
        is
    }

    fn on_signal_lost(&self, lost: bool) {
        (self.report)(if lost { Link::Lost } else { Link::Connected });
    }
}

pub struct HostOptions {
    pub provision: Provision,
    /// A folder that only the helper's user can read and write.
    pub folder: PathBuf,
    pub app_version: String,
    pub screen: Arc<dyn ScreenPort>,
    pub page: Arc<dyn PageHost>,
    /// `None`: HTTPS with the system's trust store.
    pub transport: Option<Arc<dyn Transport>>,
    pub report: Report,
}

/// The parts that stay for the life of the process; the connection to the Signal service comes and goes.
pub struct PrebootHost {
    account: CentralAuth,
    gateway: HostGateway,
    api: Arc<LoopbackTeamApi>,
    screen: Arc<RemoteScreenGateway>,
    host_id: String,
    port: u16,
    report: Report,
    refused: Arc<AtomicBool>,
}

fn open_store(folder: &Path, provision: &Provision) -> Result<SharedTeamStore, String> {
    let file = folder.join("team.json");
    let text = serde_json::to_vec(&provision.team).map_err(|error| error.to_string())?;
    write_file_atomically(&file, &text).map_err(|error| format!("The team file was not written: {error}"))?;
    let mut store = TeamStore::open(file);
    store.initialize().map_err(|error| error.0)?;
    if !store.configured() {
        return Err("The team file has no computer.".to_string());
    }
    Ok(SharedTeamStore::new(store))
}

impl PrebootHost {
    pub async fn open(options: HostOptions) -> Result<Self, String> {
        let provision = options.provision;
        provision.check()?;
        let owner = provision
            .owner()
            .and_then(|member| Some(Owner { host_id: provision.host_id.clone(), membership_id: member.id.clone(), user_id: member.account_id.clone()? }))
            .ok_or("The setup file has no owner.")?;
        let store = open_store(&options.folder, &provision)?;

        let transport = options.transport.unwrap_or_else(|| Arc::new(HttpTransport::new()));
        let mut account_options = AccountOptions::new(options.folder.join("account.json"), Arc::new(NoCipher), transport);
        account_options.api_url = Some(provision.account_url.clone());
        let account = CentralAuth::new(account_options);
        account.use_host_credential(&provision.host_id, Some(&provision.machine_token));

        let refused = Arc::new(AtomicBool::new(false));
        let report: Report = {
            let (refused, report) = (Arc::clone(&refused), options.report);
            Arc::new(move |link| {
                if link == Link::Refused {
                    refused.store(true, Ordering::SeqCst);
                }
                report(link);
            })
        };
        let gateway = HostGateway::new(HostPeerConfig {
            bridge: Bridge::new(options.page, IcePolicy::All),
            store: store.clone(),
            app_version: options.app_version.clone(),
            transfer_directory: options.folder.join("transfers"),
            hooks: Arc::new(Hooks {
                account: account.clone(),
                owner,
                private_network: provision.private_network,
                report: Arc::clone(&report),
            }),
        });

        // The remote control policy stays the default: the owner only.
        let screen = RemoteScreenGateway::new(app_platform(), None);
        screen.set_port(options.screen);
        let api = Arc::new(LoopbackTeamApi::new(
            store,
            Arc::clone(&screen) as Arc<dyn RemoteScreen>,
            Arc::new(NoBrowser),
            Some(options.app_version),
            None,
        ));
        api.restrict(allowed_route);
        let stopping = Arc::clone(&screen);
        api.install_routes(|routes| routes.set_remote_screen(screen));
        let port = api.start().await.map_err(|error| error.message)?.ok_or("The Team API has no port.")?;
        Ok(Self { account, gateway, api, screen: stopping, host_id: provision.host_id, port, report, refused })
    }

    /// The port of the Team API on 127.0.0.1.
    pub fn api_port(&self) -> u16 {
        self.port
    }

    /// A person at this computer ends the remote control. As in the app, the same person gets no new session for a
    /// short time; the host stays reachable after that.
    pub async fn stop_control(&self) {
        if let Err(error) = RemoteScreen::stop_all(self.screen.as_ref()).await {
            tracing::warn!("preboot: the remote control did not stop: {}", error.message);
        }
    }

    /// The account service refused the computer's credential.
    pub fn refused(&self) -> bool {
        self.refused.load(Ordering::SeqCst)
    }

    /// Connects to the Signal service; from then on clients of the owner reach this computer.
    pub async fn connect(&self) -> Result<(), String> {
        let attempt = async {
            let ticket = signal_ticket(&self.account, &self.host_id, None).await?;
            self.gateway.prepare().await?;
            self.gateway
                .start(StartInput {
                    host_id: self.host_id.clone(),
                    signal_url: ticket.signal_url,
                    ticket: ticket.ticket,
                    local_api_port: self.port,
                })
                .await
        };
        match attempt.await {
            Ok(()) => {
                (self.report)(Link::Connected);
                Ok(())
            }
            Err(error) => {
                (self.report)(if refused(&error) { Link::Refused } else { Link::Lost });
                Err(error.message)
            }
        }
    }

    /// Ends the Signal connection and every client.
    pub async fn disconnect(&self) {
        if let Err(error) = self.gateway.stop().await {
            tracing::warn!("preboot: the connection did not stop cleanly: {}", error.message);
        }
    }

    pub async fn close(self) {
        self.disconnect().await;
        let _ = self.api.stop().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(role: Role) -> VerifiedTicket {
        VerifiedTicket {
            session_id: "s".into(),
            host_id: "host".into(),
            user_id: "user".into(),
            membership_id: "member".into(),
            role,
            session_expires_at: 1.0,
            client_public_key: "key".into(),
        }
    }

    #[test]
    fn only_the_owners_ticket_passes() {
        let owner = Owner { host_id: "host".into(), membership_id: "member".into(), user_id: "user".into() };
        assert!(owner.check(&ticket(Role::Owner)).is_ok());
        assert!(owner.check(&ticket(Role::Admin)).is_err());
        assert!(owner.check(&ticket(Role::Member)).is_err());
        for change in [|t: &mut VerifiedTicket| t.host_id = "other".into(), |t: &mut VerifiedTicket| t.user_id = "other".into(), |t: &mut VerifiedTicket| {
            t.membership_id = "other".into();
        }] {
            let mut other = ticket(Role::Owner);
            change(&mut other);
            assert!(owner.check(&other).is_err());
        }
    }

    #[test]
    fn only_the_remote_screen_is_served() {
        for (method, path) in [
            ("GET", "/v1/compatibility"),
            ("GET", "/v1/me"),
            ("GET", "/v1/events"),
            ("GET", "/v1/remote-screen/capabilities"),
            ("POST", "/v1/remote-screen/sessions"),
            ("GET", "/v1/remote-screen/sessions/a/viewer"),
            ("DELETE", "/v1/remote-screen/sessions/a"),
        ] {
            assert!(allowed_route(method, path), "{method} {path}");
        }
        for (method, path) in [
            ("GET", "/v1/agents"),
            ("POST", "/v1/agents"),
            ("POST", "/v1/auth/login"),
            ("POST", "/v1/join/account"),
            ("GET", "/v1/team/members"),
            ("GET", "/v1/workspace-files"),
            ("POST", "/v1/attachments"),
            ("POST", "/v1/remote-screen/locked-access"),
            ("POST", "/v1/remote-screen/setup"),
            ("POST", "/v1/remote-screen/test"),
            ("GET", "/v1/remote-screen/sessionsx"),
            ("POST", "/v1/compatibility"),
        ] {
            assert!(!allowed_route(method, path), "{method} {path}");
        }
    }
}
