//! `remote-server-connections.ts`: the connection status of each joined server.
//!
//! The callbacks of the TypeScript class (`onChanged`, `onReconnectSuspended`) are returned to the caller instead:
//! the methods that report errors answer what happened ([`Applied`]), and the manager emits `changed` and suspends the
//! reconnects after it releases its lock.
use crate::error::Failure;
use crate::status::{self, Compatibility, Issue, Outcome, State};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// `hostRestart` of a summary: `{ state, version }`.
#[derive(Debug, Clone, PartialEq)]
pub struct HostRestart {
    pub state: String,
    pub version: Option<String>,
}

impl HostRestart {
    pub fn to_value(&self) -> Value {
        json!({ "state": self.state, "version": self.version })
    }
}

#[derive(Debug, Clone)]
struct Mutable {
    state: State,
    compatibility: Option<Compatibility>,
    issue: Option<Arc<Issue>>,
    connection_sequence: u64,
    capabilities_pending: bool,
    host_restart: Option<HostRestart>,
}

impl Default for Mutable {
    fn default() -> Self {
        Self {
            state: "offline",
            compatibility: None,
            issue: None,
            connection_sequence: 0,
            capabilities_pending: false,
            host_restart: None,
        }
    }
}

/// `RemoteServerConnectionStatus`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionStatus {
    pub state: State,
    pub compatibility: Compatibility,
    pub issue: Option<Arc<Issue>>,
    pub connection_sequence: u64,
    pub capabilities_pending: bool,
    pub host_restart: Option<HostRestart>,
}

/// The result of applying an outcome: `changed` (emit `changed`), `suspended` (suspend the reconnects).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Applied {
    pub changed: bool,
    pub suspended: bool,
}

pub struct Connections {
    app_version: Option<String>,
    statuses: HashMap<String, Mutable>,
}

impl Connections {
    pub fn new(app_version: Option<String>) -> Self {
        Self { app_version, statuses: HashMap::new() }
    }

    pub fn app_version(&self) -> Option<&str> {
        self.app_version.as_deref()
    }

    /// `statusFor(serverId)`.
    pub fn status_for(&self, server_id: &str) -> ConnectionStatus {
        let status = self.statuses.get(server_id);
        ConnectionStatus {
            state: status.map_or("offline", |status| status.state),
            compatibility: status
                .and_then(|status| status.compatibility.clone())
                .unwrap_or_else(|| status::checking(self.app_version.as_deref())),
            issue: status.and_then(|status| status.issue.clone()),
            connection_sequence: status.map_or(0, |status| status.connection_sequence),
            capabilities_pending: status.is_some_and(|status| status.capabilities_pending),
            host_restart: status.and_then(|status| status.host_restart.clone()),
        }
    }

    pub fn compatibility_for(&self, server_id: &str) -> Option<&Compatibility> {
        self.statuses.get(server_id).and_then(|status| status.compatibility.as_ref())
    }

    pub fn state_for(&self, server_id: &str) -> Option<State> {
        self.statuses.get(server_id).map(|status| status.state)
    }

    pub fn issue_for(&self, server_id: &str) -> Option<Arc<Issue>> {
        self.statuses.get(server_id).and_then(|status| status.issue.clone())
    }

    pub fn has_issue(&self, server_id: &str) -> bool {
        self.issue_for(server_id).is_some()
    }

    pub fn host_restart_for(&self, server_id: &str) -> Option<HostRestart> {
        self.statuses.get(server_id).and_then(|status| status.host_restart.clone())
    }

    /// `setHostRestart`: `true` when it changed.
    pub fn set_host_restart(&mut self, server_id: &str, host_restart: Option<HostRestart>) -> bool {
        let status = self.mutable(server_id);
        if status.host_restart.as_ref().map(|restart| &restart.state) == host_restart.as_ref().map(|restart| &restart.state)
            && status.host_restart.as_ref().and_then(|restart| restart.version.clone())
                == host_restart.as_ref().and_then(|restart| restart.version.clone())
        {
            return false;
        }
        status.host_restart = host_restart;
        true
    }

    pub fn set_state(&mut self, server_id: &str, state: State) {
        self.mutable(server_id).state = state;
    }

    pub fn set_compatibility(&mut self, server_id: &str, compatibility: Compatibility) {
        self.mutable(server_id).compatibility = Some(compatibility);
    }

    pub fn start_checking_compatibility(&mut self, server_id: &str) {
        let checking = status::checking(self.app_version.as_deref());
        self.set_compatibility(server_id, checking);
    }

    pub fn clear_issue(&mut self, server_id: &str) {
        self.mutable(server_id).issue = None;
    }

    /// `clearStaleIssue`: clears the issue only when it is still the one seen at the start.
    pub fn clear_stale_issue(&mut self, server_id: &str, issue: Option<&Arc<Issue>>) {
        let status = self.mutable(server_id);
        let same = match (&status.issue, issue) {
            (None, None) => true,
            (Some(current), Some(seen)) => Arc::ptr_eq(current, seen),
            _ => false,
        };
        if same {
            status.issue = None;
        }
    }

    /// `markConnected`.
    pub fn mark_connected(&mut self, server_id: &str) {
        let status = self.mutable(server_id);
        status.state = "online";
        status.compatibility = None;
        status.issue = None;
        status.host_restart = None;
        status.connection_sequence += 1;
        status.capabilities_pending = false;
    }

    pub fn start_capability_read(&mut self, server_id: &str) -> u64 {
        let status = self.mutable(server_id);
        status.capabilities_pending = true;
        status.connection_sequence
    }

    pub fn end_capability_read(&mut self, server_id: &str, connection_sequence: u64) {
        let status = self.mutable(server_id);
        if status.connection_sequence == connection_sequence {
            status.capabilities_pending = false;
        }
    }

    /// `reportError(serverId, error, fallbackState)`.
    pub fn report_error(&mut self, server_id: &str, error: &Failure, fallback: Option<State>) -> Applied {
        self.apply(server_id, status::classify_error(error), fallback)
    }

    /// `reportTransportError(serverId, code, message)`.
    pub fn report_transport_error(&mut self, server_id: &str, code: &str, message: &str) -> Applied {
        self.apply(server_id, status::classify_transport_error(code, message), None)
    }

    /// `reportConnectFailure(serverId, failure)` (`classifyConnectFailure`): a WebRTC connect that failed.
    pub fn report_connect_failure(&mut self, server_id: &str, failure: &Failure) -> Applied {
        let outcome = if *failure == Failure::Timeout {
            status::host_unreachable(Some("auth/timeout"), Some(crate::texts::text("error.remote.directoryTimeout")))
        } else {
            let reference = failure.reference();
            let message = failure.message();
            let message = if codebot_team::client::remote_recovery::is_safe_connection_error(&message) {
                Some(message)
            } else if reference.is_none() {
                Some(crate::texts::text("error.remote.connectionNotStarted"))
            } else {
                None
            };
            status::host_unreachable(Some(reference.as_deref().unwrap_or("transport/connect_failed")), message)
        };
        self.apply(server_id, outcome, None)
    }

    pub fn report_service_away(&mut self, server_id: &str, failure: &Failure) -> Applied {
        let blocked = self.issue_for(server_id).is_some_and(|issue| issue.code != "network_unavailable");
        if blocked {
            return Applied::default();
        }
        self.apply(server_id, status::host_unreachable(failure.reference().as_deref(), Some(failure.message())), None)
    }

    pub fn waits_for_service(&self, server_id: &str) -> bool {
        self.issue_for(server_id).is_some_and(|issue| crate::webrtc::is_service_reference(issue.reference.as_deref()))
    }

    /// `reportUnreachable(serverId, reference)` (no `changed`).
    pub fn report_unreachable(&mut self, server_id: &str, reference: Option<&str>) -> Applied {
        self.apply(server_id, status::host_unreachable(reference, None), None)
    }

    pub fn forget(&mut self, server_id: &str) {
        self.statuses.remove(server_id);
    }

    pub fn clear(&mut self) {
        self.statuses.clear();
    }

    fn apply(&mut self, server_id: &str, outcome: Outcome, fallback: Option<State>) -> Applied {
        let checking = status::checking(self.app_version.as_deref());
        let status = self.mutable(server_id);
        let mut changed = false;
        if let Some(support) = &outcome.host_support {
            let compatibility = Compatibility {
                host_app_version: Some(support.app_version.clone()),
                host_protocol: Some((support.minimum, support.maximum)),
                capabilities: support.capabilities.clone(),
                ..checking
            };
            changed |= !same_compatibility(status.compatibility.as_ref(), &compatibility);
            status.compatibility = Some(compatibility);
        }
        if let Some(issue) = outcome.issue {
            changed |= status.issue.as_deref() != Some(&*issue);
            status.issue = Some(issue);
        }
        if let Some(state) = outcome.state.or(fallback) {
            changed |= status.state != state;
            status.state = state;
        }
        Applied { changed, suspended: outcome.suspend_reconnect }
    }

    fn mutable(&mut self, server_id: &str) -> &mut Mutable {
        self.statuses.entry(server_id.to_string()).or_default()
    }
}

/// `sameCompatibility`.
fn same_compatibility(left: Option<&Compatibility>, right: &Compatibility) -> bool {
    left.is_some_and(|left| left == right)
}
