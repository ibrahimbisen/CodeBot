//! What the host gateway and host peer ask of the app (`TeamWebRtcHostGatewayOptions` and
//! `TeamWebRtcHostPeerOptions` without the bridge and the store). Every method has the TS default for an option that
//! is not set; `has_*` says whether an optional function is set where the TS checks that.
use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::error::{RtcError, RtcResult};
use crate::messages::Role;

/// `VerifiedRemoteSessionTicket` (`central-auth-manager.ts`).
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedTicket {
    pub session_id: String,
    pub host_id: String,
    pub user_id: String,
    pub membership_id: String,
    pub role: Role,
    /// Seconds since the epoch (an integer).
    pub session_expires_at: f64,
    pub client_public_key: String,
}

impl VerifiedTicket {
    /// The claims as `verifyRemoteSessionTicket` returns them (`codebot_account`'s `verify_remote_session_ticket`).
    pub fn from_value(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        Some(Self {
            session_id: text("sessionId")?,
            host_id: text("hostId")?,
            user_id: text("userId")?,
            membership_id: text("membershipId")?,
            role: Role::parse(value.get("role")?.as_str()?)?,
            session_expires_at: value.get("sessionExpiresAt")?.as_f64()?,
            client_public_key: text("clientPublicKey")?,
        })
    }
}

/// `{ signalUrl, ticket }` of `renewSignal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalBootstrap {
    pub signal_url: String,
    pub ticket: String,
}

/// The app side of the host's WebRTC transport.
pub trait HostHooks: Send + Sync {
    /// Whether a signed-in client may send files to this host (default: yes).
    fn accepts_files(&self) -> bool {
        true
    }

    /// `closeSession(sessionId)`: the remote session ended (default: nothing).
    fn close_session(&self, _session_id: String) -> BoxFuture<'static, RtcResult<()>> {
        Box::pin(async { Ok(()) })
    }

    /// `pathChanged(sessionId, lost)`.
    fn path_changed(&self, _session_id: &str, _lost: bool) {}

    /// `memberConnected(membershipId, role)`.
    fn member_connected(&self, _membership_id: &str, _role: Role) {}

    /// `peerMemberChanged(peerId, membershipId)`.
    fn peer_member_changed(&self, _peer_id: &str, _membership_id: Option<&str>) {}

    /// Whether `verifyClientTicket` is set (without it, remote sign-in is "not ready").
    fn has_verify_client_ticket(&self) -> bool {
        false
    }

    /// `verifyClientTicket(ticket)`.
    fn verify_client_ticket(&self, _ticket: String) -> BoxFuture<'static, RtcResult<VerifiedTicket>> {
        Box::pin(async { Err(RtcError::plain("Remote authentication is not ready.")) })
    }

    /// Whether `renewSignal` is set.
    fn has_renew_signal(&self) -> bool {
        false
    }

    /// `renewSignal(hostId, failedSignalUrl)`.
    fn renew_signal(
        &self,
        _host_id: String,
        _failed_signal_url: Option<String>,
    ) -> BoxFuture<'static, RtcResult<SignalBootstrap>> {
        Box::pin(async { Err(RtcError::text("error.host.webRtcNotConfigured")) })
    }

    /// `renewalRefused(cause)`: the account service refused for good (`isFinalClientError`).
    fn renewal_refused(&self, _error: &RtcError) -> bool {
        false
    }

    /// `onSignalRecoveryFailure(error, reason)`.
    fn on_signal_recovery_failure(&self, _message: &str, _reason: &str) {}

    /// `onSignalLost(lost)`.
    fn on_signal_lost(&self, _lost: bool) {}
    fn on_link_lost(&self) {}

    fn link_failed(&self, _failed: bool) {}

    /// `privateNetwork()` (default `false`).
    fn private_network(&self) -> bool {
        false
    }

    /// Whether `preferredSignalHome` is set (it starts the home return check).
    fn has_preferred_signal_home(&self) -> bool {
        false
    }

    /// `preferredSignalHome()`.
    fn preferred_signal_home(&self) -> Option<String> {
        None
    }

    /// `signalHomeAnswers(home)` (default: it answers).
    fn signal_home_answers(&self, _home: String) -> BoxFuture<'static, bool> {
        Box::pin(async { true })
    }

    /// `recordRestartActivity()`: a file transfer starts.
    fn activity(&self) {}
}

/// Hooks with every default (tests, and a host without the account service).
pub struct NoHooks;

impl HostHooks for NoHooks {}
